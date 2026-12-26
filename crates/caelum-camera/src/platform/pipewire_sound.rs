// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What the other programs play, through PipeWire. Each one's stream is
//! linked to one of Caelum's besides the speakers. Taking what the speakers
//! get would be simpler, but has the voices of the call in it, which the
//! others would hear come back.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;

use super::{
    BUFFERS_DATA_TYPE, BUFFERS_OBJECT, Buffer, CHOICE_FLAGS, Connection, CoreMethods, Dict,
    DictItem, FORMAT_OBJECT, Functions, Hook, ID, INT, Interface, MEDIA_SUBTYPE, MEDIA_TYPE,
    Object, PARAM_BUFFERS, PARAM_ENUM_FORMAT, PARAM_FORMAT, RAW, RegistryEvents, RegistryMethods,
    StreamEvents, choice, id, object, plane, registry,
};
use crate::Listen;

const NODE: &CStr = c"PipeWire:Interface:Node";
const PORT: &CStr = c"PipeWire:Interface:Port";
const CLIENT: &CStr = c"PipeWire:Interface:Client";
const LINK: &CStr = c"PipeWire:Interface:Link";
/// The version of these interfaces.
const VERSION: u32 = 3;

const ARRAY: u32 = 13;
const AUDIO: u32 = 1;
const AUDIO_FORMAT: u32 = 0x1_0001;
const AUDIO_RATE: u32 = 0x1_0003;
const AUDIO_CHANNELS: u32 = 0x1_0004;
const AUDIO_POSITION: u32 = 0x1_0005;
/// 32-bit floats of this machine.
const F32: u32 = if cfg!(target_endian = "little") {
    0x11b
} else {
    0x11c
};
const FRONT_LEFT: u32 = 3;
const FRONT_RIGHT: u32 = 4;

#[repr(C)]
struct NodeMethods {
    version: u32,
    add_listener: Option<
        unsafe extern "C" fn(*mut c_void, *mut Hook, *const NodeEvents, *mut c_void) -> c_int,
    >,
}

#[repr(C)]
struct NodeEvents {
    version: u32,
    info: Option<unsafe extern "C" fn(*mut c_void, *const NodeInfo)>,
    param: Option<unsafe extern "C" fn(*mut c_void, c_int, u32, u32, u32, *const u32)>,
}

/// The start of `struct pw_node_info`.
#[repr(C)]
struct NodeInfo {
    id: u32,
    max_input_ports: u32,
    max_output_ports: u32,
    change_mask: u64,
    n_input_ports: u32,
    n_output_ports: u32,
    state: c_int,
    error: *const c_char,
    properties: *const Dict,
}

/// Which ear something is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Left,
    Right,
    Both,
}

impl Side {
    /// Of a channel by its name, such as `FL`.
    fn of(channel: Option<&CStr>) -> Self {
        match channel.map(CStr::to_bytes) {
            Some(b"FL" | b"SL" | b"RL" | b"FLC" | b"RLC" | b"AUX0") => Self::Left,
            Some(b"FR" | b"SR" | b"RR" | b"FRC" | b"RRC" | b"AUX1") => Self::Right,
            _ => Self::Both,
        }
    }

    fn goes_to(self, other: Self) -> bool {
        self == other || self == Self::Both || other == Self::Both
    }
}

/// Where sound goes into a node, or comes out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Port {
    node: u32,
    out: bool,
    side: Side,
}

/// The ports to link: from every program that is heard to the node `own`,
/// where they are for the same ear.
fn to_link(
    ports: &HashMap<u32, Port>,
    own: u32,
    is_heard: impl Fn(u32) -> bool,
) -> Vec<(u32, u32)> {
    let outs = ports.iter().filter(|(_, p)| p.out && is_heard(p.node));
    let ins = || ports.iter().filter(|(_, p)| !p.out && p.node == own);
    outs.flat_map(|(out, from)| {
        let meant = ins().filter(|(_, to)| from.side.goes_to(to.side));
        meant.map(|(into, _)| (*out, *into))
    })
    .collect()
}

/// Whether a stream is Caelum's own, by what it and its client say. With
/// PulseAudio's library the client is PipeWire's stand-in for its server, but
/// the stream names its process; with ALSA's it is the other way round. In a
/// container the numbers differ, but the name stays.
fn is_own(stream: &Dict, client: Option<&str>) -> bool {
    let process = std::process::id().to_string();
    // SAFETY: the callers' dictionary is PipeWire's, and still there.
    let get = |key| unsafe { stream.get(key) }.and_then(|value| value.to_str().ok());
    let program = std::env::current_exe().ok();
    let program = program.as_ref().and_then(|path| path.file_name()?.to_str());
    client == Some(&process)
        || get(c"application.process.id") == Some(&process)
        || program
            .zip(get(c"application.name"))
            .is_some_and(|(program, name)| {
                // As both name the programs they stand in for, and Linux keeps
                // only the start of long names.
                let short = program.get(..15).unwrap_or(program);
                name.contains(&format!("[{program}]")) || name.contains(&format!("[{short}]"))
            })
}

/// Whether a stream only passes on what others play, which is heard already.
fn passes_on(stream: &Dict) -> bool {
    // SAFETY: as above.
    let get = |key| unsafe { stream.get(key) };
    get(c"node.link-group").is_some() || get(c"media.category") == Some(c"Filter")
}

/// Another program's stream.
struct Stream {
    id: u32,
    proxy: Object,
    hook: Hook,
    client: Option<u32>,
    watch: *mut Watch,
}

/// What the listeners share. Only the library's thread uses it once that
/// runs.
struct Watch {
    functions: &'static Functions,
    core: Object,
    registry: Object,
    stream: Object,
    listen: Listen,
    /// What the clients' processes are.
    clients: HashMap<u32, String>,
    /// Boxes, which the library knows the addresses of.
    streams: HashMap<u32, *mut Stream>,
    /// Those to hear, once they said what they are.
    heard: HashSet<u32>,
    ports: HashMap<u32, Port>,
    links: HashMap<(u32, u32), Object>,
    mixed: Vec<f32>,
}

impl Watch {
    /// Links what is to be heard and is not yet.
    ///
    /// # Safety
    /// Only for the library's thread, while the connection is there.
    unsafe fn link(&mut self) {
        // SAFETY: the stream is there for as long as this is.
        let own = unsafe { (self.functions.pw_stream_get_node_id)(self.stream) };
        let heard = |node| self.heard.contains(&node);
        for (out, into) in to_link(&self.ports, own, heard) {
            if self.links.contains_key(&(out, into)) {
                continue;
            }
            let values = [out, into].map(|id| CString::new(id.to_string()).expect("no zero"));
            let items = [
                (c"link.output.port", values[0].as_c_str()),
                (c"link.input.port", &values[1]),
                // It does not keep the speakers awake.
                (c"link.passive", c"true"),
            ]
            .map(|(key, value)| DictItem {
                key: key.as_ptr(),
                value: value.as_ptr(),
            });
            let properties = Dict {
                flags: 0,
                n_items: items.len() as u32,
                items: items.as_ptr(),
            };
            // SAFETY: a core begins as `Interface`, with a table as declared.
            // The library copies the properties.
            let link = unsafe {
                let core = &*self.core.cast::<Interface>();
                let methods = &*core.methods.cast::<CoreMethods>();
                methods.create_object.map(|create| {
                    let factory = c"link-factory".as_ptr();
                    create(core.data, factory, LINK.as_ptr(), VERSION, &properties, 0)
                })
            };
            if let Some(link) = link.filter(|link| !link.is_null()) {
                self.links.insert((out, into), link);
            }
        }
    }

    /// Asks a stream what it is.
    ///
    /// # Safety
    /// As for [`Self::link`].
    unsafe fn ask(&mut self, id: u32, client: Option<u32>) {
        let watch: *mut Self = self;
        // SAFETY: a registry and a node begin as `Interface`, with tables as
        // declared. What listens stays where it is until the node's proxy is
        // gone.
        unsafe {
            let registry = &*self.registry.cast::<Interface>();
            let methods = &*registry.methods.cast::<RegistryMethods>();
            let Some(bind) = methods.bind else { return };
            let proxy = bind(registry.data, id, NODE.as_ptr(), VERSION, 0);
            if proxy.is_null() {
                return;
            }
            let stream = Box::into_raw(Box::new(Stream {
                id,
                proxy,
                hook: Hook::new(),
                client,
                watch,
            }));
            let node = &*proxy.cast::<Interface>();
            let methods = &*node.methods.cast::<NodeMethods>();
            if let Some(add_listener) = methods.add_listener {
                let hook = &raw mut (*stream).hook;
                add_listener(node.data, hook, &NODE_EVENTS, stream.cast());
            }
            self.streams.insert(id, stream);
        }
    }

    /// Something of the server's is gone.
    ///
    /// # Safety
    /// As for [`Self::link`].
    unsafe fn forget(&mut self, id: u32) {
        self.clients.remove(&id);
        self.heard.remove(&id);
        let port = self.ports.remove(&id).is_some();
        let links = self
            .links
            .extract_if(|(out, into), _| port && (*out == id || *into == id));
        for (_, link) in links {
            // SAFETY: it is there until now, and nothing uses it after.
            unsafe { (self.functions.pw_proxy_destroy)(link) };
        }
        if let Some(stream) = self.streams.remove(&id) {
            // SAFETY: as above; nothing listens once the proxy is gone.
            unsafe {
                (self.functions.pw_proxy_destroy)((*stream).proxy);
                drop(Box::from_raw(stream));
            }
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        for stream in self.streams.values() {
            // SAFETY: the connection is gone, and with it what used them.
            drop(unsafe { Box::from_raw(*stream) });
        }
    }
}

unsafe extern "C" fn global(
    data: *mut c_void,
    id: u32,
    _: u32,
    kind: *const c_char,
    _: u32,
    properties: *const Dict,
) {
    // SAFETY: `data` is the `Watch`, there until the thread stopped, and the
    // rest is PipeWire's, for this call.
    unsafe {
        let watch = &mut *data.cast::<Watch>();
        let Some(properties) = properties.as_ref() else {
            return;
        };
        let get = |key| properties.get(key);
        let number = |key| get(key)?.to_str().ok()?.parse().ok();
        let kind = CStr::from_ptr(kind);
        if kind == CLIENT {
            if let Some(process) = get(c"pipewire.sec.pid") {
                let process = process.to_string_lossy().into_owned();
                watch.clients.insert(id, process);
            }
        } else if kind == NODE {
            if get(c"media.class") == Some(c"Stream/Output/Audio") {
                watch.ask(id, number(c"client.id"));
            }
        } else if kind == PORT {
            // What is no sound has no channel, such as notes.
            let sound = get(c"format.dsp").is_none_or(|f| f == c"32 bit float mono audio");
            let monitor = get(c"port.monitor") == Some(c"true");
            if let Some(node) = number(c"node.id").filter(|_| sound && !monitor) {
                let port = Port {
                    node,
                    out: get(c"port.direction") == Some(c"out"),
                    side: Side::of(get(c"audio.channel")),
                };
                watch.ports.insert(id, port);
                watch.link();
            }
        }
    }
}

unsafe extern "C" fn global_remove(data: *mut c_void, id: u32) {
    // SAFETY: as above.
    unsafe { (*data.cast::<Watch>()).forget(id) }
}

unsafe extern "C" fn info(data: *mut c_void, info: *const NodeInfo) {
    // SAFETY: `data` is the `Stream`, there until its proxy is gone, and the
    // information is PipeWire's, for this call.
    unsafe {
        let Stream {
            id, client, watch, ..
        } = *data.cast::<Stream>();
        let watch = &mut *watch;
        // Not every change tells the properties again.
        let Some(properties) = (*info).properties.as_ref().filter(|p| p.n_items > 0) else {
            return;
        };
        let client = client.and_then(|client| watch.clients.get(&client));
        let heard = !is_own(properties, client.map(String::as_str)) && !passes_on(properties);
        if heard && watch.heard.insert(id) {
            log::debug!("stream {id} goes out with the screen");
            watch.link();
        }
    }
}

unsafe extern "C" fn param_changed(data: *mut c_void, id: u32, param: *const u32) {
    if id != PARAM_FORMAT || param.is_null() {
        return;
    }
    let buffers = object(
        BUFFERS_OBJECT,
        PARAM_BUFFERS,
        &[(
            BUFFERS_DATA_TYPE,
            choice(CHOICE_FLAGS, INT, 1, &[(1 << 1) | (1 << 2)]),
        )],
    );
    let mut params = [buffers.as_ptr()];
    // SAFETY: `data` is the `Watch`.
    unsafe {
        let watch = &*data.cast::<Watch>();
        (watch.functions.pw_stream_update_params)(watch.stream, params.as_mut_ptr(), 1);
    }
}

unsafe extern "C" fn process(data: *mut c_void) {
    // SAFETY: `data` is the `Watch`. A buffer taken from the stream is there
    // until it is given back.
    unsafe {
        let watch = &mut *data.cast::<Watch>();
        loop {
            let next: *mut Buffer = (watch.functions.pw_stream_dequeue_buffer)(watch.stream);
            if next.is_null() {
                return;
            }
            watch.mixed.clear();
            if let Some((bytes, _)) = plane(&*(*next).buffer, 0) {
                mix(bytes, &mut watch.mixed);
            }
            (watch.functions.pw_stream_queue_buffer)(watch.stream, next);
            if !watch.mixed.is_empty() {
                (watch.listen)(&watch.mixed);
            }
        }
    }
}

/// Both ears as one, from pairs of samples.
fn mix(bytes: &[u8], mixed: &mut Vec<f32>) {
    let pairs = bytes.as_chunks::<8>().0.iter();
    mixed.extend(pairs.map(|&[a, b, c, d, e, f, g, h]| {
        let (left, right) = ([a, b, c, d], [e, f, g, h]);
        let sum = f32::from_ne_bytes(left) + f32::from_ne_bytes(right);
        if sum.is_finite() { sum / 2. } else { 0. }
    }));
}

static REGISTRY_EVENTS: RegistryEvents = RegistryEvents {
    version: 0,
    global: Some(global),
    global_remove: Some(global_remove),
};

static NODE_EVENTS: NodeEvents = NodeEvents {
    version: 0,
    info: Some(info),
    param: None,
};

static STREAM_EVENTS: StreamEvents = StreamEvents {
    version: 0,
    destroy: None,
    state_changed: None,
    control_info: None,
    io_changed: None,
    param_changed: Some(param_changed),
    add_buffer: None,
    remove_buffer: None,
    process: Some(process),
    drained: None,
};

fn format() -> Vec<u32> {
    object(
        FORMAT_OBJECT,
        PARAM_ENUM_FORMAT,
        &[
            (MEDIA_TYPE, id(AUDIO)),
            (MEDIA_SUBTYPE, id(RAW)),
            (AUDIO_FORMAT, id(F32)),
            (AUDIO_RATE, vec![4, INT, crate::SOUND_RATE]),
            (AUDIO_CHANNELS, vec![4, INT, 2]),
            (
                AUDIO_POSITION,
                vec![16, ARRAY, 4, ID, FRONT_LEFT, FRONT_RIGHT],
            ),
        ],
    )
}

/// What the other programs play, until this is dropped.
pub struct Sound {
    stream: Object,
    watch: *mut Watch,
    /// Of the stream, and of the registry.
    hooks: *mut [Hook; 2],
    /// `None` only while this is dropped.
    connection: Option<Connection>,
}

impl Sound {
    /// `None` where the server does not let Caelum, or is not there.
    pub fn start(listen: Listen) -> Option<Self> {
        // The portal's connection shows only the screen.
        let connection = Connection::new(None)?;
        let functions = connection.functions;
        // SAFETY: the stream takes the properties. The thread does not run
        // yet, so nothing is called before it is all in place, and `drop`
        // takes everything down after it stopped.
        unsafe {
            let properties = (functions.pw_properties_new_string)(
                c"media.type=Audio media.category=Capture media.role=Screen \
                  node.name=caelum.screen-sound node.autoconnect=false \
                  node.latency=960/48000"
                    .as_ptr(),
            );
            let name = c"Sound of the shared screen".as_ptr();
            let stream = (functions.pw_stream_new)(connection.core, name, properties);
            if stream.is_null() {
                return None;
            }
            let watch = Box::into_raw(Box::new(Watch {
                functions,
                core: connection.core,
                registry: ptr::null_mut(),
                stream,
                listen,
                clients: HashMap::new(),
                streams: HashMap::new(),
                heard: HashSet::new(),
                ports: HashMap::new(),
                links: HashMap::new(),
                mixed: Vec::new(),
            }));
            let hooks = Box::into_raw(Box::new([Hook::new(), Hook::new()]));
            let mut this = Self {
                stream,
                watch,
                hooks,
                connection: Some(connection),
            };
            let connection = this.connection.as_mut()?;
            let of_stream = &raw mut (*hooks)[0];
            (functions.pw_stream_add_listener)(stream, of_stream, &STREAM_EVENTS, watch.cast());
            let of_registry = &raw mut (*hooks)[1];
            (*watch).registry = registry(connection, &REGISTRY_EVENTS, of_registry, watch.cast())?;
            let format = format();
            let mut params = [format.as_ptr()];
            // Only map the memory: the links come later.
            let flags = 1 << 2;
            let any = u32::MAX;
            let connect = functions.pw_stream_connect;
            let connected = connect(stream, 0, any, flags, params.as_mut_ptr(), 1);
            (connected >= 0 && connection.start()).then_some(this)
        }
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        let connection = self.connection.take().expect("taken only here");
        connection.stop();
        // SAFETY: the thread that used them stopped. The connection takes
        // what was made through it down, so what listens there goes last.
        unsafe {
            (connection.functions.pw_stream_destroy)(self.stream);
            drop(connection);
            drop(Box::from_raw(self.watch));
            drop(Box::from_raw(self.hooks));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Child, Command};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn each_ear_is_linked_to_its_own() {
        let port = |node, out, channel| Port {
            node,
            out,
            side: Side::of(channel),
        };
        let ports = HashMap::from([
            (1, port(7, false, Some(c"FL"))),
            (2, port(7, false, Some(c"FR"))),
            (3, port(8, true, Some(c"FL"))),
            (4, port(8, true, Some(c"FR"))),
            (5, port(9, true, Some(c"MONO"))),
            // Not to be heard, and not from anyone.
            (6, port(10, true, Some(c"FL"))),
            (7, port(8, false, Some(c"FL"))),
        ]);
        let mut links = to_link(&ports, 7, |node| node != 10);
        links.sort_unstable();
        assert_eq!(links, [(3, 1), (4, 2), (5, 1), (5, 2)]);
        assert_eq!(to_link(&ports, u32::MAX, |_| true), []);
    }

    #[test]
    fn both_ears_become_one() {
        let samples = [1f32, 0., 0.5, 0.5, f32::NAN, 1., 9.];
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_ne_bytes()).collect();
        let mut mixed = Vec::new();
        mix(&bytes, &mut mixed);
        assert_eq!(mixed, [0.5, 0.5, 0.]);
    }

    /// How much of a tone there is, by the Goertzel algorithm: about its
    /// amplitude.
    fn tone(samples: &[f32], frequency: f32) -> f32 {
        let turn = std::f32::consts::TAU * frequency / crate::SOUND_RATE as f32;
        let (mut one, mut two) = (0f32, 0f32);
        for sample in samples {
            (one, two) = (sample + 2. * turn.cos() * one - two, one);
        }
        let power = one * one + two * two - 2. * turn.cos() * one * two;
        power.max(0.).sqrt() * 2. / samples.len() as f32
    }

    struct Player(Child);

    impl Player {
        /// Plays a tone at half of the full volume, as another program or as
        /// this one.
        fn start(dir: &std::path::Path, frequency: f32, channels: u16, own: bool) -> Self {
            let file = dir.join(format!("{frequency}.wav"));
            let samples = (0..crate::SOUND_RATE * 20).flat_map(|at| {
                let turn = std::f32::consts::TAU * frequency / crate::SOUND_RATE as f32;
                let sample = ((at as f32 * turn).sin() * 16384.) as i16;
                std::iter::repeat_n(sample, channels.into())
            });
            let data: Vec<u8> = samples.flat_map(i16::to_le_bytes).collect();
            let mut wav = b"RIFF".to_vec();
            wav.extend((36 + data.len() as u32).to_le_bytes());
            wav.extend(b"WAVEfmt ");
            wav.extend(16u32.to_le_bytes());
            wav.extend([1, channels].map(u16::to_le_bytes).concat());
            wav.extend(crate::SOUND_RATE.to_le_bytes());
            wav.extend((crate::SOUND_RATE * u32::from(channels) * 2).to_le_bytes());
            wav.extend([channels * 2, 16].map(u16::to_le_bytes).concat());
            wav.extend(b"data");
            wav.extend((data.len() as u32).to_le_bytes());
            wav.extend(data);
            std::fs::write(&file, wav).unwrap();
            let mut command = Command::new("pw-cat");
            command.arg("-p");
            if own {
                let process = std::process::id();
                let says = format!("{{ application.process.id = {process} }}");
                command.args(["-P", &says]);
            }
            Self(command.arg(file).spawn().expect("pw-cat"))
        }
    }

    impl Drop for Player {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Needs a PipeWire server, such as that of `scripts/try-screen.py`: see
    /// the README.
    #[test]
    #[ignore]
    fn the_sound_of_a_screen_is_that_of_the_other_programs() {
        let dir = std::env::temp_dir().join(format!("caelum-sound-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _before = Player::start(&dir, 500., 2, false);
        std::thread::sleep(Duration::from_millis(500));
        let heard = Arc::new(Mutex::new(Vec::new()));
        let to = heard.clone();
        let sound = Sound::start(Arc::new(move |samples: &[f32]| {
            to.lock().unwrap().extend_from_slice(samples);
        }))
        .expect("PipeWire");
        // A second of it, after what changed had the time to.
        let listen = || {
            std::thread::sleep(Duration::from_millis(1000));
            heard.lock().unwrap().clear();
            let started = Instant::now();
            loop {
                assert!(started.elapsed().as_secs() < 5, "nothing is heard");
                std::thread::sleep(Duration::from_millis(50));
                let samples = heard.lock().unwrap();
                if let Some(second) = samples.get(..crate::SOUND_RATE as usize) {
                    // Without gaps, at the right speed.
                    assert!(started.elapsed().as_millis() < 1300);
                    return [500., 700., 1100.].map(|of| tone(second, of));
                }
            }
        };
        let near = |level: f32| (level - 0.5).abs() < 0.05;
        let [before, ..] = listen();
        assert!(near(before), "{before}");
        let after = Player::start(&dir, 700., 1, false);
        let _own = Player::start(&dir, 1100., 2, true);
        let [before, new, own] = listen();
        assert!(
            near(before) && new > 0.3 && own < 0.01,
            "{before} {new} {own}"
        );
        drop(after);
        let [before, new, own] = listen();
        assert!(
            near(before) && new < 0.01 && own < 0.01,
            "{before} {new} {own}"
        );
        drop(sound);
        std::thread::sleep(Duration::from_millis(100));
        heard.lock().unwrap().clear();
        std::thread::sleep(Duration::from_millis(300));
        assert!(heard.lock().unwrap().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
