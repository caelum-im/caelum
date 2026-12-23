//! Cameras through PipeWire. Its library is loaded while Anemo runs, so that
//! building Anemo does not need it, nor running Anemo where there is none.
//! What is declared here is the library's stable interface
//! (`libpipewire-0.3.so.0`), as in its headers.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::anyhow;
use libloading::Library;

use crate::{Picture, Problem, convert};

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

/// The first methods of a core; the library's table goes on.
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
    metas: *const c_void,
    datas: *const Data,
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
const OBJECT: u32 = 15;
const CHOICE: u32 = 19;
const CHOICE_RANGE: u32 = 1;
const CHOICE_ENUM: u32 = 3;
const CHOICE_FLAGS: u32 = 4;

const FORMAT_OBJECT: u32 = 0x4_0003;
const BUFFERS_OBJECT: u32 = 0x4_0004;
const PARAM_ENUM_FORMAT: u32 = 3;
const PARAM_FORMAT: u32 = 4;
const PARAM_BUFFERS: u32 = 5;

const MEDIA_TYPE: u32 = 1;
const MEDIA_SUBTYPE: u32 = 2;
const VIDEO_FORMAT: u32 = 0x2_0001;
const VIDEO_SIZE: u32 = 0x2_0003;
const BUFFERS_DATA_TYPE: u32 = 6;

const VIDEO: u32 = 2;
const RAW: u32 = 1;
const MJPG: u32 = 0x2_0002;

const YUY2: u32 = 4;
const BGRX: u32 = 8;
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

/// The formats Anemo reads, the best first.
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

/// Asks for pictures in memory that this process can read: PipeWire then
/// copies those of a camera that has them elsewhere.
fn buffers() -> Vec<u32> {
    let kinds = (1 << 1) | (1 << 2);
    object(
        BUFFERS_OBJECT,
        PARAM_BUFFERS,
        &[(BUFFERS_DATA_TYPE, choice(CHOICE_FLAGS, INT, 1, &[kinds]))],
    )
}

/// What the camera sends.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Format {
    subtype: u32,
    video: u32,
    width: u32,
    height: u32,
}

/// Reads the format the camera and Anemo agreed on.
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
    /// Connects, without anything happening until [`Self::start`].
    fn new() -> Option<Self> {
        let functions = functions()?;
        // SAFETY: each object is made from the one before, and `drop` takes
        // them down in turn.
        unsafe {
            let thread = (functions.pw_thread_loop_new)(c"anemo-camera".as_ptr(), ptr::null());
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
            this.core = (functions.pw_context_connect)(this.context, ptr::null_mut(), 0);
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
    let connection = Connection::new()?;
    let data = (&raw const listed_tx).cast_mut().cast::<c_void>();
    // SAFETY: a core and a registry begin as `Interface`, with tables as
    // declared above. The thread does not run yet.
    let registry = unsafe {
        let core = &*connection.core.cast::<Interface>();
        let methods = &*core.methods.cast::<CoreMethods>();
        (methods.add_listener?)(core.data, &raw mut core_hook, &CORE_EVENTS, data);
        let registry = (methods.get_registry?)(core.data, 3, 0);
        if registry.is_null() {
            return None;
        }
        let interface = &*registry.cast::<Interface>();
        let methods_of = &*interface.methods.cast::<RegistryMethods>();
        (methods_of.add_listener?)(
            interface.data,
            &raw mut registry_hook,
            &REGISTRY_EVENTS,
            data,
        );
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
    pictures: SyncSender<Result<Option<Picture>, String>>,
}

pub struct Camera {
    pictures: Receiver<Result<Option<Picture>, String>>,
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
    if state >= 0 {
        return;
    }
    // SAFETY: `data` is the `Shared`, there until the thread stopped; an
    // error comes with text or none.
    unsafe {
        let why = match error.is_null() {
            true => "it stopped".to_owned(),
            false => CStr::from_ptr(error).to_string_lossy().into_owned(),
        };
        let _ = (*data.cast::<Shared>()).pictures.try_send(Err(why));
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
        let mut params = [buffers.as_ptr()];
        (shared.functions.pw_stream_update_params)(shared.stream, params.as_mut_ptr(), 1);
    }
}

unsafe extern "C" fn process(data: *mut c_void) {
    // SAFETY: `data` as above. A buffer taken from the stream is there until
    // it is given back.
    unsafe {
        let shared = &*data.cast::<Shared>();
        // The latest one: earlier ones are out of date.
        let mut latest: *mut Buffer = ptr::null_mut();
        loop {
            let next = (shared.functions.pw_stream_dequeue_buffer)(shared.stream);
            if next.is_null() {
                break;
            }
            if !latest.is_null() {
                (shared.functions.pw_stream_queue_buffer)(shared.stream, latest);
            }
            latest = next;
        }
        if latest.is_null() {
            return;
        }
        let picture = shared
            .format
            .and_then(|format| picture(&*(*latest).buffer, format));
        (shared.functions.pw_stream_queue_buffer)(shared.stream, latest);
        // Left out while nobody took the last one.
        let _ = shared.pictures.try_send(Ok(picture));
    }
}

/// The picture in a buffer, or `None` if it arrived broken.
///
/// # Safety
/// The buffer must be one PipeWire passed, and still there.
unsafe fn picture(buffer: &SpaBuffer, format: Format) -> Option<Picture> {
    // The bytes of a plane, and how many from one row to the next.
    let plane = |ix: u32| {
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
        if chunk.flags & CORRUPTED != 0 {
            return None;
        }
        let from = chunk.offset.min(data.maxsize);
        let size = chunk.size.min(data.maxsize - from);
        // SAFETY: `maxsize` bytes are mapped.
        let bytes =
            unsafe { std::slice::from_raw_parts(data.data.add(from as usize), size as usize) };
        Some((bytes, u32::try_from(chunk.stride).unwrap_or(0)))
    };
    let (bytes, stride) = plane(0)?;
    if bytes.is_empty() {
        return None;
    }
    let (width, height) = (format.width, format.height);
    let read = match (format.subtype, format.video) {
        (MJPG, _) => convert::jpeg(bytes),
        (RAW, YUY2) => convert::yuyv(bytes, width, height, stride),
        (RAW, BGRX | BGRA) => convert::bgra(bytes, width, height, stride.max(width * 4)),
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
        other => Err(anyhow!("the camera sends {other:?}")),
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

impl Camera {
    pub fn open() -> Result<Self, Problem> {
        let connection = Connection::new().ok_or(Problem::NotThere)?;
        let functions = connection.functions;
        let (pictures_tx, pictures) = sync_channel(1);
        // SAFETY: the stream takes the properties. The thread does not run
        // yet, so nothing is called before it is all in place.
        unsafe {
            let properties = (functions.pw_properties_new_string)(
                c"media.type=Video media.category=Capture media.role=Camera".as_ptr(),
            );
            let stream = (functions.pw_stream_new)(connection.core, c"Anemo".as_ptr(), properties);
            if stream.is_null() {
                return Err(Problem::Other(anyhow!("PipeWire makes no stream")));
            }
            let shared = Box::into_raw(Box::new(Shared {
                functions,
                stream,
                format: None,
                pictures: pictures_tx,
            }));
            let camera = Self {
                pictures,
                stream,
                shared,
                hook: Box::into_raw(Box::new(Hook::new())),
                connection: Some(connection),
            };
            (functions.pw_stream_add_listener)(stream, camera.hook, &STREAM_EVENTS, shared.cast());
            let formats = formats();
            let mut params = [formats[0].as_ptr(), formats[1].as_ptr()];
            // Connect by itself, and map the pictures' memory.
            let flags = (1 << 0) | (1 << 2);
            let any = u32::MAX;
            let connected = (functions.pw_stream_connect)(
                stream,
                0,
                any,
                flags,
                params.as_mut_ptr(),
                params.len() as u32,
            );
            if connected < 0 || !camera.connection.as_ref().is_some_and(Connection::start) {
                return Err(Problem::Other(anyhow!("PipeWire does not connect")));
            }
            Ok(camera)
        }
    }

    pub fn next(&mut self, wait: Duration) -> Result<Option<Picture>, Problem> {
        match self.pictures.recv_timeout(wait) {
            Ok(Ok(picture)) => Ok(picture),
            Ok(Err(why)) => Err(Problem::Other(anyhow!("PipeWire: {why}"))),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                Err(Problem::Other(anyhow!("PipeWire went away")))
            }
        }
    }
}

impl Drop for Camera {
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
            let mut camera = Camera::open().unwrap();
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
