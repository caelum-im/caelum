// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Cameras and screens through PipeWire. Its library is loaded while Caelum runs, so that
//! building Caelum does not need it, nor running Caelum where there is none.
//! What is declared here is the library's stable interface
//! (`libpipewire-0.3.so.0`), as in its headers.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::os::fd::{IntoRawFd as _, OwnedFd};
use std::ptr;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow};
use libloading::Library;

use crate::slot::Slot;
use crate::{Picture, Problem, convert};

/// What the computer plays.
#[path = "pipewire_sound.rs"]
pub mod sound;

/// How long the server may take to list what it has.
const PATIENCE: Duration = Duration::from_millis(500);

/// Declares the library's functions, and how to load them.
macro_rules! library {
    ($($name:ident($($arg:ty),*) $(-> $out:ty)?;)*) => {
        struct Functions {
            $($name: unsafe extern "C" fn($($arg),*) $(-> $out)?,)*
        }

        impl Functions {
            fn load() -> Result<Self, libloading::Error> {
                // SAFETY: the library may run code of its own when loaded,
                // as when linked, and has the functions as declared here.
                unsafe {
                    let library = Library::new("libpipewire-0.3.so.0")?;
                    let this = Self {
                        $($name: *library.get(concat!(stringify!($name), "\0").as_bytes())?,)*
                    };
                    // Its functions are used until the process ends.
                    std::mem::forget(library);
                    Ok(this)
                }
            }
        }
    };
}

type Object = *mut c_void;

library! {
    pw_init(*mut c_int, *mut *mut *mut c_char);
    pw_thread_loop_new(*const c_char, *const Dict) -> Object;
    pw_thread_loop_get_loop(Object) -> Object;
    pw_thread_loop_start(Object) -> c_int;
    pw_thread_loop_stop(Object);
    pw_thread_loop_destroy(Object);
    pw_context_new(Object, Object, usize) -> Object;
    pw_context_connect(Object, Object, usize) -> Object;
    pw_context_connect_fd(Object, c_int, Object, usize) -> Object;
    pw_context_destroy(Object);
    pw_core_disconnect(Object) -> c_int;
    pw_proxy_destroy(Object);
    pw_properties_new_string(*const c_char) -> Object;
    pw_stream_new(Object, *const c_char, Object) -> Object;
    pw_stream_add_listener(Object, *mut Hook, *const StreamEvents, *mut c_void);
    pw_stream_connect(Object, c_int, u32, c_int, *mut *const u32, u32) -> c_int;
    pw_stream_update_params(Object, *mut *const u32, u32) -> c_int;
    pw_stream_dequeue_buffer(Object) -> *mut Buffer;
    pw_stream_queue_buffer(Object, *mut Buffer) -> c_int;
    pw_stream_destroy(Object);
    pw_stream_get_node_id(Object) -> u32;
}

fn functions() -> Option<&'static Functions> {
    static FUNCTIONS: OnceLock<Option<Functions>> = OnceLock::new();
    FUNCTIONS
        .get_or_init(|| {
            let functions = Functions::load()
                .inspect_err(|e| log::debug!("no PipeWire: {e}"))
                .ok()?;
            // SAFETY: it takes no arguments when both are null.
            unsafe { (functions.pw_init)(ptr::null_mut(), ptr::null_mut()) };
            Some(functions)
        })
        .as_ref()
}

#[repr(C)]
struct DictItem {
    key: *const c_char,
    value: *const c_char,
}

#[repr(C)]
struct Dict {
    flags: u32,
    n_items: u32,
    items: *const DictItem,
}

impl Dict {
    /// # Safety
    /// The dictionary must be one that PipeWire passed, and still there.
    unsafe fn get(&self, key: &CStr) -> Option<&CStr> {
        if self.items.is_null() {
            return None;
        }
        // SAFETY: as the caller promises.
        unsafe { std::slice::from_raw_parts(self.items, self.n_items as usize) }
            .iter()
            .filter(|item| !item.key.is_null() && !item.value.is_null())
            // SAFETY: the strings end with a zero.
            .find(|item| unsafe { CStr::from_ptr(item.key) } == key)
            // SAFETY: as above.
            .map(|item| unsafe { CStr::from_ptr(item.value) })
    }
}

/// Room for what the library notes about a listener (`struct spa_hook`).
/// Zeroes before it is one.
#[repr(C)]
struct Hook([usize; 6]);

impl Hook {
    fn new() -> Self {
        Self([0; 6])
    }
}

/// The start of an object whose methods are in a table.
#[repr(C)]
struct Interface {
    kind: *const c_char,
    version: u32,
    methods: *const c_void,
    data: *mut c_void,
}

/// The first methods of a core, and of a registry below; the library's table goes on.
#[repr(C)]
struct CoreMethods {
    version: u32,
    add_listener: Option<
        unsafe extern "C" fn(*mut c_void, *mut Hook, *const CoreEvents, *mut c_void) -> c_int,
    >,
    hello: Option<unsafe extern "C" fn(*mut c_void, u32) -> c_int>,
    sync: Option<unsafe extern "C" fn(*mut c_void, u32, c_int) -> c_int>,
    pong: Option<unsafe extern "C" fn(*mut c_void, u32, c_int) -> c_int>,
    error: Option<unsafe extern "C" fn(*mut c_void, u32, c_int, c_int, *const c_char) -> c_int>,
    get_registry: Option<unsafe extern "C" fn(*mut c_void, u32, usize) -> Object>,
    create_object: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            *const c_char,
            u32,
            *const Dict,
            usize,
        ) -> Object,
    >,
}

/// Up to version 0 of `struct pw_core_events`.
#[repr(C)]
struct CoreEvents {
    version: u32,
    info: Option<unsafe extern "C" fn(*mut c_void, *const c_void)>,
    done: Option<unsafe extern "C" fn(*mut c_void, u32, c_int)>,
    ping: Option<unsafe extern "C" fn(*mut c_void, u32, c_int)>,
    error: Option<unsafe extern "C" fn(*mut c_void, u32, c_int, c_int, *const c_char)>,
    remove_id: Option<unsafe extern "C" fn(*mut c_void, u32)>,
    bound_id: Option<unsafe extern "C" fn(*mut c_void, u32, u32)>,
    add_mem: Option<unsafe extern "C" fn(*mut c_void, u32, u32, c_int, u32)>,
    remove_mem: Option<unsafe extern "C" fn(*mut c_void, u32)>,
}

#[repr(C)]
struct RegistryMethods {
    version: u32,
    add_listener: Option<
        unsafe extern "C" fn(*mut c_void, *mut Hook, *const RegistryEvents, *mut c_void) -> c_int,
    >,
    bind: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_char, u32, usize) -> Object>,
}

#[repr(C)]
struct RegistryEvents {
    version: u32,
    global: Option<unsafe extern "C" fn(*mut c_void, u32, u32, *const c_char, u32, *const Dict)>,
    global_remove: Option<unsafe extern "C" fn(*mut c_void, u32)>,
}

/// Up to version 0 of `struct pw_stream_events`.
#[repr(C)]
struct StreamEvents {
    version: u32,
    destroy: Option<unsafe extern "C" fn(*mut c_void)>,
    state_changed: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int, *const c_char)>,
    control_info: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_void)>,
    io_changed: Option<unsafe extern "C" fn(*mut c_void, u32, *mut c_void, u32)>,
    param_changed: Option<unsafe extern "C" fn(*mut c_void, u32, *const u32)>,
    add_buffer: Option<unsafe extern "C" fn(*mut c_void, *mut Buffer)>,
    remove_buffer: Option<unsafe extern "C" fn(*mut c_void, *mut Buffer)>,
    process: Option<unsafe extern "C" fn(*mut c_void)>,
    drained: Option<unsafe extern "C" fn(*mut c_void)>,
}

/// The start of `struct pw_buffer`, which grows with newer versions.
#[repr(C)]
struct Buffer {
    buffer: *const SpaBuffer,
}

#[repr(C)]
struct SpaBuffer {
    n_metas: u32,
    n_datas: u32,
    metas: *const Meta,
    datas: *const Data,
}

/// Something about a picture besides its pixels.
#[repr(C)]
struct Meta {
    kind: u32,
    size: u32,
    data: *const c_void,
}

#[repr(C)]
struct Data {
    kind: u32,
    flags: u32,
    fd: i64,
    mapoffset: u32,
    maxsize: u32,
    data: *const u8,
    chunk: *const Chunk,
}

#[repr(C)]
struct Chunk {
    offset: u32,
    size: u32,
    stride: i32,
    flags: i32,
}

const CORRUPTED: i32 = 1;

// Parameters go as "pods": 32-bit words, each value with its size in bytes
// and its type before it, and filled up to 8 bytes.
const ID: u32 = 3;
const INT: u32 = 4;
const RECTANGLE: u32 = 10;
const FRACTION: u32 = 11;
const OBJECT: u32 = 15;
const CHOICE: u32 = 19;
const CHOICE_RANGE: u32 = 1;
const CHOICE_ENUM: u32 = 3;
const CHOICE_FLAGS: u32 = 4;

const FORMAT_OBJECT: u32 = 0x4_0003;
const BUFFERS_OBJECT: u32 = 0x4_0004;
const META_OBJECT: u32 = 0x4_0005;
const PARAM_ENUM_FORMAT: u32 = 3;
const PARAM_FORMAT: u32 = 4;
const PARAM_BUFFERS: u32 = 5;
const PARAM_META: u32 = 6;

const MEDIA_TYPE: u32 = 1;
const MEDIA_SUBTYPE: u32 = 2;
const VIDEO_FORMAT: u32 = 0x2_0001;
const VIDEO_SIZE: u32 = 0x2_0003;
const VIDEO_MOST_FRAMES: u32 = 0x2_0005;
const BUFFERS_DATA_TYPE: u32 = 6;
const META_KIND: u32 = 1;
const META_SIZE: u32 = 2;

/// Which part of the picture counts: a window's may have room around it.
const CROP: u32 = 2;

const VIDEO: u32 = 2;
const RAW: u32 = 1;
const MJPG: u32 = 0x2_0002;

const YUY2: u32 = 4;
const RGBX: u32 = 7;
const BGRX: u32 = 8;
const RGBA: u32 = 11;
const BGRA: u32 = 12;
const NV12: u32 = 23;

/// An object with its properties: each a key, and its value as a pod.
fn object(kind: u32, id: u32, properties: &[(u32, Vec<u32>)]) -> Vec<u32> {
    let mut body = vec![kind, id];
    for (key, value) in properties {
        body.extend([*key, 0]);
        body.extend(value);
        if body.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut pod = vec![body.len() as u32 * 4, OBJECT];
    pod.extend(body);
    pod
}

fn id(value: u32) -> Vec<u32> {
    vec![4, ID, value]
}

/// A choice of values, the first of which is the default.
fn choice(choice: u32, kind: u32, words: u32, values: &[u32]) -> Vec<u32> {
    let mut pod = vec![
        16 + values.len() as u32 * 4,
        CHOICE,
        choice,
        0,
        words * 4,
        kind,
    ];
    pod.extend(values);
    pod
}

/// The formats Caelum reads of a camera, the best first.
fn formats() -> [Vec<u32>; 2] {
    let (width, height) = crate::WANTED;
    let size = || {
        choice(
            CHOICE_RANGE,
            RECTANGLE,
            2,
            &[width, height, 160, 120, 4096, 4096],
        )
    };
    [
        object(
            FORMAT_OBJECT,
            PARAM_ENUM_FORMAT,
            &[
                (MEDIA_TYPE, id(VIDEO)),
                (MEDIA_SUBTYPE, id(RAW)),
                (
                    VIDEO_FORMAT,
                    choice(CHOICE_ENUM, ID, 1, &[YUY2, YUY2, NV12, BGRX, BGRA]),
                ),
                (VIDEO_SIZE, size()),
            ],
        ),
        object(
            FORMAT_OBJECT,
            PARAM_ENUM_FORMAT,
            &[
                (MEDIA_TYPE, id(VIDEO)),
                (MEDIA_SUBTYPE, id(MJPG)),
                (VIDEO_SIZE, size()),
            ],
        ),
    ]
}

/// The formats Caelum reads of a screen. It takes them in whatever size they
/// have, and only when something changed.
fn screen_format() -> Vec<u32> {
    let kinds = [BGRX, BGRX, BGRA, RGBX, RGBA];
    let sizes = [1920, 1080, 1, 1, 16_384, 16_384];
    let rate = crate::SCREEN_RATE;
    object(
        FORMAT_OBJECT,
        PARAM_ENUM_FORMAT,
        &[
            (MEDIA_TYPE, id(VIDEO)),
            (MEDIA_SUBTYPE, id(RAW)),
            (VIDEO_FORMAT, choice(CHOICE_ENUM, ID, 1, &kinds)),
            (VIDEO_SIZE, choice(CHOICE_RANGE, RECTANGLE, 2, &sizes)),
            (
                VIDEO_MOST_FRAMES,
                choice(CHOICE_RANGE, FRACTION, 2, &[rate, 1, 1, 1, rate, 1]),
            ),
        ],
    )
}

/// Asks to be told which part of each picture counts.
fn crops() -> Vec<u32> {
    object(
        META_OBJECT,
        PARAM_META,
        &[(META_KIND, id(CROP)), (META_SIZE, vec![4, INT, 16])],
    )
}

/// Asks for pictures in memory that this process can read: PipeWire then
/// copies those of a camera that has them elsewhere, and a desktop does so
/// with a screen's.
fn buffers() -> Vec<u32> {
    let kinds = (1 << 1) | (1 << 2);
    object(
        BUFFERS_OBJECT,
        PARAM_BUFFERS,
        &[(BUFFERS_DATA_TYPE, choice(CHOICE_FLAGS, INT, 1, &[kinds]))],
    )
}

/// What arrives.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Format {
    subtype: u32,
    video: u32,
    width: u32,
    height: u32,
}

/// Reads the format that the other side and Caelum agreed on.
fn agreed(pod: &[u32]) -> Option<Format> {
    let [_, OBJECT, FORMAT_OBJECT, _, rest @ ..] = pod else {
        return None;
    };
    let mut format = Format {
        subtype: 0,
        video: 0,
        width: 0,
        height: 0,
    };
    let mut rest = rest;
    while let [key, _, size, kind, value @ ..] = rest {
        let words = (*size as usize).div_ceil(8) * 2;
        let mut value_of = value;
        // A choice of one stands for its value.
        if *kind == CHOICE {
            value_of = value.get(4..)?;
        }
        match (*key, value_of) {
            (MEDIA_SUBTYPE, [subtype, ..]) => format.subtype = *subtype,
            (VIDEO_FORMAT, [video, ..]) => format.video = *video,
            (VIDEO_SIZE, [width, height, ..]) => (format.width, format.height) = (*width, *height),
            _ => {}
        }
        rest = value.get(words..)?;
    }
    (format.width > 0 && format.height > 0).then_some(format)
}

/// A connection to the server, with a thread of the library's that calls the
/// listeners.
struct Connection {
    functions: &'static Functions,
    thread: Object,
    context: Object,
    core: Object,
}

impl Connection {
    /// Connects to the user's server, or to the one a portal gave, without
    /// anything happening until [`Self::start`].
    fn new(portal: Option<OwnedFd>) -> Option<Self> {
        let functions = functions()?;
        // SAFETY: each object is made from the one before, and `drop` takes
        // them down in turn.
        unsafe {
            let thread = (functions.pw_thread_loop_new)(c"caelum-camera".as_ptr(), ptr::null());
            if thread.is_null() {
                return None;
            }
            let mut this = Self {
                functions,
                thread,
                context: ptr::null_mut(),
                core: ptr::null_mut(),
            };
            let the_loop = (functions.pw_thread_loop_get_loop)(thread);
            this.context = (functions.pw_context_new)(the_loop, ptr::null_mut(), 0);
            if this.context.is_null() {
                return None;
            }
            this.core = match portal {
                None => (functions.pw_context_connect)(this.context, ptr::null_mut(), 0),
                // It closes the descriptor when done, or failed.
                Some(fd) => (functions.pw_context_connect_fd)(
                    this.context,
                    fd.into_raw_fd(),
                    ptr::null_mut(),
                    0,
                ),
            };
            (!this.core.is_null()).then_some(this)
        }
    }

    fn start(&self) -> bool {
        // SAFETY: the thread loop is there.
        unsafe { (self.functions.pw_thread_loop_start)(self.thread) == 0 }
    }

    /// Ends the thread: no listener is called after this.
    fn stop(&self) {
        // SAFETY: as above; it may be stopped already.
        unsafe { (self.functions.pw_thread_loop_stop)(self.thread) }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.stop();
        // SAFETY: nothing else has these.
        unsafe {
            if !self.core.is_null() {
                (self.functions.pw_core_disconnect)(self.core);
            }
            if !self.context.is_null() {
                (self.functions.pw_context_destroy)(self.context);
            }
            (self.functions.pw_thread_loop_destroy)(self.thread);
        }
    }
}

/// What a listener for the server's objects tells.
enum Listed {
    Camera,
    /// That was all, or the server is gone.
    End,
}

/// Whether this computer has PipeWire at all.
pub fn is_installed() -> bool {
    functions().is_some()
}

/// Whether the server has a camera. It is not turned on for that.
pub fn is_there() -> bool {
    // One at a time: each connects anew.
    static ASKING: Mutex<()> = Mutex::new(());
    let _asking = ASKING.lock().unwrap_or_else(|e| e.into_inner());
    list().unwrap_or(false)
}

fn list() -> Option<bool> {
    unsafe extern "C" fn global(
        data: *mut c_void,
        _: u32,
        _: u32,
        _: *const c_char,
        _: u32,
        properties: *const Dict,
    ) {
        // SAFETY: `data` is the sender, there until the thread stopped, and
        // the properties are PipeWire's, for this call.
        unsafe {
            let class = properties.as_ref().and_then(|p| p.get(c"media.class"));
            if class == Some(c"Video/Source") {
                let _ = (*data.cast::<SyncSender<Listed>>()).try_send(Listed::Camera);
            }
        }
    }
    unsafe extern "C" fn done(data: *mut c_void, _: u32, _: c_int) {
        // SAFETY: as above.
        let _ = unsafe { &*data.cast::<SyncSender<Listed>>() }.try_send(Listed::End);
    }
    unsafe extern "C" fn error(data: *mut c_void, id: u32, _: c_int, _: c_int, _: *const c_char) {
        if id == 0 {
            // SAFETY: as above.
            unsafe { done(data, 0, 0) }
        }
    }
    static CORE_EVENTS: CoreEvents = CoreEvents {
        version: 0,
        info: None,
        done: Some(done),
        ping: None,
        error: Some(error),
        remove_id: None,
        bound_id: None,
        add_mem: None,
        remove_mem: None,
    };
    static REGISTRY_EVENTS: RegistryEvents = RegistryEvents {
        version: 0,
        global: Some(global),
        global_remove: None,
    };

    // These outlive the connection, which is dropped before them.
    let (listed_tx, listed) = sync_channel::<Listed>(64);
    let mut core_hook = Hook::new();
    let mut registry_hook = Hook::new();
    let connection = Connection::new(None)?;
    let data = (&raw const listed_tx).cast_mut().cast::<c_void>();
    // SAFETY: a core begins as `Interface`, with a table as declared above.
    // The thread does not run yet.
    let registry = unsafe {
        let core = &*connection.core.cast::<Interface>();
        let methods = &*core.methods.cast::<CoreMethods>();
        (methods.add_listener?)(core.data, &raw mut core_hook, &CORE_EVENTS, data);
        let registry = registry(&connection, &REGISTRY_EVENTS, &raw mut registry_hook, data)?;
        // Answered after everything there is was listed.
        (methods.sync?)(core.data, 0, 0);
        registry
    };
    let mut found = false;
    if connection.start() {
        let until = Instant::now() + PATIENCE;
        while !found {
            match listed.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(Listed::Camera) => found = true,
                Ok(Listed::End) | Err(_) => break,
            }
        }
    }
    connection.stop();
    // SAFETY: it is ours, and the thread no longer runs.
    unsafe { (connection.functions.pw_proxy_destroy)(registry) };
    drop(connection);
    Some(found)
}

/// What the listeners of a stream share. Only the library's thread uses it
/// once that runs.
struct Shared {
    functions: &'static Functions,
    stream: Object,
    format: Option<Format>,
    screen: bool,
    connected: bool,
    pictures: Arc<Slot>,
}

/// Hears of the server's objects from now on.
///
/// # Safety
/// The connection's thread must not run yet, and `hook` and `data` have to
/// outlive the connection.
unsafe fn registry(
    connection: &Connection,
    events: &'static RegistryEvents,
    hook: *mut Hook,
    data: *mut c_void,
) -> Option<Object> {
    // SAFETY: a core and a registry begin as `Interface`, with tables as
    // declared above.
    unsafe {
        let core = &*connection.core.cast::<Interface>();
        let methods = &*core.methods.cast::<CoreMethods>();
        let registry = (methods.get_registry?)(core.data, 3, 0);
        if registry.is_null() {
            return None;
        }
        let interface = &*registry.cast::<Interface>();
        let methods = &*interface.methods.cast::<RegistryMethods>();
        (methods.add_listener?)(interface.data, hook, events, data);
        Some(registry)
    }
}

/// Pictures of a camera or of a screen, until this is dropped.
pub struct Capture {
    pictures: Arc<Slot>,
    stream: Object,
    shared: *mut Shared,
    hook: *mut Hook,
    /// `None` only while this is dropped.
    connection: Option<Connection>,
}

unsafe extern "C" fn state_changed(
    data: *mut c_void,
    _: c_int,
    state: c_int,
    error: *const c_char,
) {
    // An error is below, and only an open stream above.
    const NOT_CONNECTED: c_int = 0;
    const PAUSED: c_int = 2;
    // SAFETY: `data` is the `Shared`, there until the thread stopped; an
    // error comes with text or none.
    unsafe {
        let shared = &mut *data.cast::<Shared>();
        shared.connected |= state >= PAUSED;
        // So does a window that is closed end, or a screen that the user
        // no longer shares.
        if state <= NOT_CONNECTED && shared.screen && shared.connected {
            shared.pictures.end(None);
            return;
        }
        if state >= NOT_CONNECTED {
            return;
        }
        let why = match error.is_null() {
            true => "it stopped".to_owned(),
            false => CStr::from_ptr(error).to_string_lossy().into_owned(),
        };
        shared.pictures.end(Some(why));
    }
}

unsafe extern "C" fn param_changed(data: *mut c_void, id: u32, param: *const u32) {
    if id != PARAM_FORMAT || param.is_null() {
        return;
    }
    // SAFETY: `data` as above; a pod says its size, without its first two
    // words.
    unsafe {
        let shared = &mut *data.cast::<Shared>();
        let words = 2 + (*param as usize).div_ceil(4);
        shared.format = agreed(std::slice::from_raw_parts(param, words));
        let buffers = buffers();
        let crops = crops();
        let mut params = [buffers.as_ptr(), crops.as_ptr()];
        let count = if shared.screen { 2 } else { 1 };
        (shared.functions.pw_stream_update_params)(shared.stream, params.as_mut_ptr(), count);
    }
}

unsafe extern "C" fn process(data: *mut c_void) {
    // SAFETY: `data` as above. A buffer taken from the stream is there until
    // it is given back.
    unsafe {
        let shared = &*data.cast::<Shared>();
        // The latest one: earlier ones are out of date. Of a screen, some
        // only tell that the pointer moved, and have no picture.
        let mut latest: *mut Buffer = ptr::null_mut();
        loop {
            let next = (shared.functions.pw_stream_dequeue_buffer)(shared.stream);
            if next.is_null() {
                break;
            }
            let unused = match latest.is_null() || plane(&*(*next).buffer, 0).is_some() {
                true => std::mem::replace(&mut latest, next),
                false => next,
            };
            if !unused.is_null() {
                (shared.functions.pw_stream_queue_buffer)(shared.stream, unused);
            }
        }
        if latest.is_null() {
            return;
        }
        let picture = shared
            .format
            .and_then(|format| picture(&*(*latest).buffer, format));
        (shared.functions.pw_stream_queue_buffer)(shared.stream, latest);
        if let Some(picture) = picture {
            shared.pictures.put(picture);
        }
    }
}

/// The bytes of a plane, if it arrived whole, and how many from one row to
/// the next.
///
/// # Safety
/// The buffer must be one PipeWire passed, and still there.
unsafe fn plane(buffer: &SpaBuffer, ix: u32) -> Option<(&[u8], u32)> {
    if ix >= buffer.n_datas {
        return None;
    }
    // SAFETY: there are `n_datas` of them.
    let data = unsafe { &*buffer.datas.add(ix as usize) };
    if data.data.is_null() || data.chunk.is_null() {
        return None;
    }
    // SAFETY: it is there with its data.
    let chunk = unsafe { &*data.chunk };
    let from = chunk.offset.min(data.maxsize);
    let size = chunk.size.min(data.maxsize - from);
    if chunk.flags & CORRUPTED != 0 || size == 0 {
        return None;
    }
    // SAFETY: `maxsize` bytes are mapped.
    let bytes = unsafe { std::slice::from_raw_parts(data.data.add(from as usize), size as usize) };
    Some((bytes, u32::try_from(chunk.stride).unwrap_or(0)))
}

/// Which part of the picture counts, as its corner and its size, if the
/// other side says so.
///
/// # Safety
/// As for [`plane`].
unsafe fn crop(buffer: &SpaBuffer) -> Option<[u32; 4]> {
    if buffer.metas.is_null() {
        return None;
    }
    // SAFETY: there are `n_metas` of them, each with `size` bytes.
    unsafe {
        let crop = std::slice::from_raw_parts(buffer.metas, buffer.n_metas as usize)
            .iter()
            .find(|meta| meta.kind == CROP && meta.size >= 16 && !meta.data.is_null())?;
        let crop = crop.data.cast::<[u32; 4]>().read_unaligned();
        (crop[2] > 0 && crop[3] > 0).then_some(crop)
    }
}

/// The picture in a buffer, or `None` if it arrived broken.
///
/// # Safety
/// As for [`plane`].
unsafe fn picture(buffer: &SpaBuffer, format: Format) -> Option<Picture> {
    // SAFETY: as the caller promises.
    let plane = |ix| unsafe { plane(buffer, ix) };
    let (bytes, stride) = plane(0)?;
    let (width, height) = (format.width, format.height);
    let read = match (format.subtype, format.video) {
        (MJPG, _) => convert::jpeg(bytes),
        (RAW, YUY2) => convert::yuyv(bytes, width, height, stride),
        (RAW, BGRX | BGRA | RGBX | RGBA) => {
            // SAFETY: as the caller promises.
            let part = unsafe { crop(buffer) }.unwrap_or([0, 0, width, height]);
            let swapped = matches!(format.video, RGBX | RGBA);
            convert::part_of_bgra(bytes, [width, height], part, stride, swapped)
        }
        (RAW, NV12) => {
            let stride = stride.max(width);
            let (light, colors) = match plane(1) {
                Some((colors, of_colors)) if of_colors == 0 || of_colors == stride => {
                    (bytes, colors)
                }
                Some((_, of_colors)) => {
                    log::debug!("rows of {stride} and {of_colors} bytes");
                    return None;
                }
                // Both one after the other.
                None => bytes.split_at_checked(stride as usize * height as usize)?,
            };
            convert::nv12(light, colors, width, height, stride)
        }
        other => Err(anyhow!("pictures in {other:?}")),
    };
    read.inspect_err(|e| log::debug!("a broken picture: {e:#}"))
        .ok()
}

static STREAM_EVENTS: StreamEvents = StreamEvents {
    version: 0,
    destroy: None,
    state_changed: Some(state_changed),
    control_info: None,
    io_changed: None,
    param_changed: Some(param_changed),
    add_buffer: None,
    remove_buffer: None,
    process: Some(process),
    drained: None,
};

impl Capture {
    pub fn of_camera() -> Result<Self, Problem> {
        let connection = Connection::new(None).ok_or(Problem::NotThere)?;
        Ok(Self::of(connection, None)?)
    }

    /// The screen or window that is `node` at the server a portal gave.
    pub fn of_screen(portal: OwnedFd, node: u32) -> Result<Self> {
        let connection = Connection::new(Some(portal)).context("PipeWire does not connect")?;
        Self::of(connection, Some(node))
    }

    fn of(connection: Connection, screen: Option<u32>) -> Result<Self> {
        let functions = connection.functions;
        let pictures = Arc::new(Slot::default());
        // SAFETY: the stream takes the properties. The thread does not run
        // yet, so nothing is called before it is all in place.
        unsafe {
            let properties = match screen {
                None => c"media.type=Video media.category=Capture media.role=Camera",
                // Once it is gone, nothing else is to take its place, such as
                // the camera.
                Some(_) => {
                    c"media.type=Video media.category=Capture media.role=Screen \
                      node.dont-reconnect=true node.dont-fallback=true"
                }
            };
            let properties = (functions.pw_properties_new_string)(properties.as_ptr());
            let stream = (functions.pw_stream_new)(connection.core, c"Caelum".as_ptr(), properties);
            if stream.is_null() {
                return Err(anyhow!("PipeWire makes no stream"));
            }
            let shared = Box::into_raw(Box::new(Shared {
                functions,
                stream,
                format: None,
                screen: screen.is_some(),
                connected: false,
                pictures: pictures.clone(),
            }));
            let this = Self {
                pictures,
                stream,
                shared,
                hook: Box::into_raw(Box::new(Hook::new())),
                connection: Some(connection),
            };
            (functions.pw_stream_add_listener)(stream, this.hook, &STREAM_EVENTS, shared.cast());
            let formats = match screen {
                None => formats().to_vec(),
                Some(_) => vec![screen_format()],
            };
            let mut params: Vec<_> = formats.iter().map(|format| format.as_ptr()).collect();
            // Connect by itself, and map the pictures' memory.
            let flags = (1 << 0) | (1 << 2);
            let any = u32::MAX;
            let connected = (functions.pw_stream_connect)(
                stream,
                0,
                screen.unwrap_or(any),
                flags,
                params.as_mut_ptr(),
                params.len() as u32,
            );
            if connected < 0 || !this.connection.as_ref().is_some_and(Connection::start) {
                return Err(anyhow!("PipeWire does not connect"));
            }
            Ok(this)
        }
    }

    pub fn next(&mut self, wait: Duration) -> Result<Option<Picture>> {
        let next = self.pictures.take(wait);
        next.map_err(|why| anyhow!("PipeWire: {why}"))
    }

    /// Whether what it showed ended, as a closed window does.
    pub fn is_over(&self) -> bool {
        self.pictures.is_over()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let connection = self.connection.take().expect("taken only here");
        connection.stop();
        // SAFETY: the thread that used them stopped, and the stream goes
        // before its connection.
        unsafe {
            (connection.functions.pw_stream_destroy)(self.stream);
            drop(Box::from_raw(self.hook));
            drop(Box::from_raw(self.shared));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As PipeWire's own `spa_pod_builder_add_object` writes them.
    #[test]
    fn parameters_are_written_as_pipewire_does() {
        assert_eq!(
            formats()[1],
            [
                112, 15, 262147, 3, 1, 0, 4, 3, 2, 0, 2, 0, 4, 3, 131074, 0, 131075, 0, 40, 19, 1,
                0, 8, 10, 1280, 720, 160, 120, 4096, 4096
            ]
        );
        assert_eq!(
            choice(CHOICE_ENUM, ID, 1, &[4, 4, 23]),
            [28, 19, 3, 0, 4, 3, 4, 4, 23]
        );
        assert_eq!(
            buffers(),
            [48, 15, 262148, 5, 6, 0, 20, 19, 4, 0, 4, 4, 6, 0]
        );
    }

    #[test]
    fn a_window_is_cut_out_of_its_picture() {
        let chunk = Chunk {
            offset: 0,
            size: 24,
            stride: 12,
            flags: 0,
        };
        let pixels: Vec<u8> = (1..=6).flat_map(|n| [n, 0, 9, 0]).collect();
        let data = Data {
            kind: 1,
            flags: 0,
            fd: -1,
            mapoffset: 0,
            maxsize: 24,
            data: pixels.as_ptr(),
            chunk: &chunk,
        };
        let mut part = [1u32, 0, 2, 2];
        let picture_with = |part: &[u32; 4], video| {
            let meta = Meta {
                kind: CROP,
                size: 16,
                data: part.as_ptr().cast(),
            };
            let buffer = SpaBuffer {
                n_metas: 1,
                n_datas: 1,
                metas: &meta,
                datas: &data,
            };
            let format = Format {
                subtype: RAW,
                video,
                width: 3,
                height: 2,
            };
            // SAFETY: everything the buffer names is there.
            unsafe { picture(&buffer, format) }
        };
        let cut = picture_with(&part, BGRX).unwrap();
        assert_eq!((cut.width, cut.height), (2, 2));
        let expected = [2, 3, 5, 6].map(|n| [n, 0, 9, 255]).concat();
        assert_eq!(cut.bgra, expected);
        assert_eq!(picture_with(&part, RGBA).unwrap().bgra[..4], [9, 0, 2, 255]);
        // None of it, as before the window has a size, stands for all.
        part = [0; 4];
        assert_eq!(picture_with(&part, BGRX).unwrap().width, 3);
        part = [2, 0, 2, 2];
        assert_eq!(picture_with(&part, BGRX), None);
    }

    #[test]
    fn the_agreed_format_is_read() {
        let format = object(
            FORMAT_OBJECT,
            PARAM_FORMAT,
            &[
                (MEDIA_TYPE, id(VIDEO)),
                (MEDIA_SUBTYPE, id(RAW)),
                (VIDEO_FORMAT, choice(0, ID, 1, &[NV12])),
                (0x2_0002, vec![8, 7, 5, 6]),
                (VIDEO_SIZE, vec![8, RECTANGLE, 640, 480]),
            ],
        );
        let read = Format {
            subtype: RAW,
            video: NV12,
            width: 640,
            height: 480,
        };
        assert_eq!(agreed(&format), Some(read));
        // Cut short, it is no format.
        for words in 0..format.len() - 2 {
            assert_eq!(agreed(&format[..words]), None, "{words}");
        }
    }

    /// Needs a PipeWire server with a camera: see the README.
    #[test]
    #[ignore]
    fn a_camera_sends_pictures() {
        assert!(is_there());
        for _ in 0..2 {
            let mut camera = Capture::of_camera().unwrap();
            let until = Instant::now() + Duration::from_secs(5);
            let picture = loop {
                assert!(Instant::now() < until, "no picture came");
                if let Some(picture) = camera.next(Duration::from_millis(200)).unwrap() {
                    break picture;
                }
            };
            assert_eq!(
                picture.bgra.len(),
                (picture.width * picture.height * 4) as usize
            );
            let luma = picture.luma();
            let (dark, light) = (luma.iter().min().unwrap(), luma.iter().max().unwrap());
            assert!(light - dark > 100, "an empty picture: {dark} to {light}");
        }
    }
}
