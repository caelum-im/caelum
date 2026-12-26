// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The screens and windows of Windows, through Windows Graphics Capture and
//! its own picker, which asks the user (since Windows 10 version 1903).

use std::sync::Arc;
use std::time::Duration;

use anyhow::anyhow;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCapturePicker,
    GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::Shell::IInitializeWithWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EnumWindows, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
    IsWindowVisible, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};
use windows::core::{BOOL, Interface, Result as Outcome};

use crate::slot::Slot;
use crate::{Listen, Picture, ScreenProblem, convert};

#[path = "process_loopback.rs"]
mod sound;

use sound::{Sound, Whose};

/// `AsyncStatus.Started`: the user is still choosing.
const UNDER_WAY: i32 = 0;
const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
/// One that waits to be read, one that arrives, and one to spare.
const FRAMES: i32 = 3;

pub struct Screen {
    frames: Arc<Slot<Direct3D11CaptureFrame>>,
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    size: SizeInt32,
    surfaces: IDirect3DDevice,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// Where the processor can read a picture, kept for the next one.
    readable: Option<ID3D11Texture2D>,
    item: GraphicsCaptureItem,
    sound: Option<Sound>,
}

fn problem(error: windows::core::Error) -> ScreenProblem {
    ScreenProblem::Other(error.into())
}

impl Screen {
    pub fn choose() -> Result<Option<Self>, ScreenProblem> {
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            return Err(ScreenProblem::NotSupported);
        }
        // The picker belongs to the window in which the user asked for it,
        // which is the one in front.
        // SAFETY: it takes nothing.
        let window = unsafe { GetForegroundWindow() }.0 as usize;
        // It wants a thread of its own, one that handles its messages.
        let asked = std::thread::Builder::new()
            .name("screen picker".into())
            .spawn(move || ask(window))
            .map_err(|e| ScreenProblem::Other(e.into()))?;
        let answer = asked
            .join()
            .map_err(|_| ScreenProblem::Other(anyhow!("the picker failed")))?;
        match answer.map_err(problem)? {
            Some(item) => Self::share(item).map(Some).map_err(problem),
            None => Ok(None),
        }
    }

    fn share(item: GraphicsCaptureItem) -> Outcome<Self> {
        let (device, context) = device()?;
        // The frames arrive on a thread of the system's.
        let threads: ID3D11Multithread = context.cast()?;
        // SAFETY: the device is there; so in what follows.
        let _ = unsafe { threads.SetMultithreadProtected(true) };
        let surfaces: IDirect3DDevice =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)? }
                .cast()?;
        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&surfaces, FORMAT, FRAMES, size)?;
        let frames = Arc::new(Slot::default());
        let put = frames.clone();
        pool.FrameArrived(&TypedEventHandler::new(
            move |pool: windows::core::Ref<Direct3D11CaptureFramePool>, _| {
                if let Ok(frame) = pool.ok()?.TryGetNextFrame() {
                    put.put(frame);
                }
                Ok(())
            },
        ))?;
        let end = frames.clone();
        item.Closed(&TypedEventHandler::new(move |_, _| {
            end.end(None);
            Ok(())
        }))?;
        let session = pool.CreateCaptureSession(&item)?;
        session.StartCapture()?;
        Ok(Self {
            frames,
            session,
            pool,
            size,
            surfaces,
            device,
            context,
            readable: None,
            item,
            sound: None,
        })
    }

    pub fn next(&mut self, wait: Duration) -> Result<Option<Picture>, ScreenProblem> {
        let frame = self
            .frames
            .take(wait)
            .map_err(|why| ScreenProblem::Other(anyhow!("{why}")))?;
        let Some(frame) = frame else {
            return Ok(None);
        };
        let picture = self.read(&frame);
        let _ = frame.Close();
        picture.map_err(ScreenProblem::Other)
    }

    /// Copies a frame to where the processor can read it. `None` if there is
    /// nothing in it, as in a window that is minimized.
    fn read(&mut self, frame: &Direct3D11CaptureFrame) -> anyhow::Result<Option<Picture>> {
        let size = frame.ContentSize()?;
        if size.Width < 1 || size.Height < 1 {
            return Ok(None);
        }
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        // SAFETY: the textures are there, and the pixels while mapped.
        let picture = unsafe {
            let texture: ID3D11Texture2D = access.GetInterface()?;
            let mut about = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut about);
            let readable = self.readable(about)?;
            self.context.CopyResource(&readable, &texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&readable, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let length = mapped.RowPitch as usize * about.Height as usize;
            let data = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), length);
            // A window that shrank leaves room around it, and one that grew
            // is cut off, until frames have its new size.
            let (width, height) = (size.Width as u32, size.Height as u32);
            let picture = convert::part_of_bgra(
                data,
                [about.Width, about.Height],
                [0, 0, width.min(about.Width), height.min(about.Height)],
                mapped.RowPitch,
                false,
            );
            self.context.Unmap(&readable, 0);
            picture?
        };
        if size != self.size {
            self.size = size;
            self.pool.Recreate(&self.surfaces, FORMAT, FRAMES, size)?;
        }
        Ok(Some(picture))
    }

    /// A texture as large as the one it is `about`.
    fn readable(&mut self, about: D3D11_TEXTURE2D_DESC) -> Outcome<ID3D11Texture2D> {
        if let Some(texture) = &self.readable {
            let mut has = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: the texture is there.
            unsafe { texture.GetDesc(&mut has) };
            if (has.Width, has.Height) == (about.Width, about.Height) {
                return Ok(texture.clone());
            }
        }
        let wanted = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            ..about
        };
        let mut texture = None;
        // SAFETY: the description is there for the call.
        unsafe {
            self.device
                .CreateTexture2D(&wanted, None, Some(&mut texture))?
        };
        self.readable = texture;
        self.readable
            .clone()
            .ok_or_else(windows::core::Error::empty)
    }

    /// The sound of a window is that of its program.
    pub fn listen(&mut self, to: Listen) -> bool {
        self.sound = whose(&self.item).and_then(|whose| Sound::start(whose, to));
        self.sound.is_some()
    }

    pub fn is_over(&self) -> bool {
        self.frames.is_over()
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// The windows that show, by their titles and processes, and the sizes of the
/// screens.
#[derive(Default)]
struct There {
    windows: Vec<(String, u32)>,
    screens: Vec<(i32, i32)>,
}

/// Whose sound belongs to what the user chose. The system tells only its name
/// and its size; `None` if those could be of several.
fn whose(item: &GraphicsCaptureItem) -> Option<Whose> {
    unsafe extern "system" fn window(window: HWND, there: LPARAM) -> BOOL {
        // SAFETY: `there` is the one below, for as long as they are listed.
        unsafe {
            let there = &mut *(there.0 as *mut There);
            if IsWindowVisible(window).as_bool() {
                let mut title = [0; 512];
                let length = GetWindowTextW(window, &mut title).max(0) as usize;
                let mut process = 0;
                GetWindowThreadProcessId(window, Some(&mut process));
                if length > 0 && process != 0 {
                    let title = String::from_utf16_lossy(&title[..length]);
                    there.windows.push((title, process));
                }
            }
        }
        true.into()
    }
    unsafe extern "system" fn screen(_: HMONITOR, _: HDC, place: *mut RECT, there: LPARAM) -> BOOL {
        // SAFETY: as above.
        unsafe {
            let (there, place) = (&mut *(there.0 as *mut There), &*place);
            let size = (place.right - place.left, place.bottom - place.top);
            there.screens.push(size);
        }
        true.into()
    }
    let (name, size) = (
        item.DisplayName().ok()?.to_string_lossy(),
        item.Size().ok()?,
    );
    let mut there = There::default();
    let to = LPARAM(&raw mut there as isize);
    // SAFETY: both are called only until these return.
    unsafe {
        EnumWindows(Some(window), to).ok()?;
        EnumDisplayMonitors(None, None, Some(screen), to)
            .ok()
            .ok()?;
    }
    belongs(&there, &name, (size.Width, size.Height))
}

fn belongs(there: &There, name: &str, size: (i32, i32)) -> Option<Whose> {
    let mut named = there.windows.iter().filter(|(title, _)| title == name);
    match named.next() {
        // The others would hear themselves.
        Some((_, process)) if *process == std::process::id() => None,
        Some((_, process)) => named
            .all(|(_, other)| other == process)
            .then_some(Whose::Of(*process)),
        None if there.screens.contains(&size) => Some(Whose::Others),
        None => None,
    }
}

/// The graphics processor, or else what stands in for one.
fn device() -> Outcome<(ID3D11Device, ID3D11DeviceContext)> {
    let mut failed = windows::core::Error::empty();
    for kind in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let (mut device, mut context) = (None, None);
        // SAFETY: both have room for what is made.
        let made = unsafe {
            D3D11CreateDevice(
                None,
                kind,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        match (made, device, context) {
            (Ok(()), Some(device), Some(context)) => return Ok((device, context)),
            (Err(e), ..) => failed = e,
            _ => {}
        }
    }
    Err(failed)
}

/// Shows the system's picker in front of a window, and waits for the user.
fn ask(window: usize) -> Outcome<Option<GraphicsCaptureItem>> {
    // SAFETY: the thread is new, and ends after this.
    unsafe { RoInitialize(RO_INIT_SINGLETHREADED)? };
    let chosen = pick(window);
    // SAFETY: as above.
    unsafe { RoUninitialize() };
    chosen
}

fn pick(window: usize) -> Outcome<Option<GraphicsCaptureItem>> {
    let picker = GraphicsCapturePicker::new()?;
    let owned: IInitializeWithWindow = picker.cast()?;
    let window = HWND(window as *mut _);
    // SAFETY: a window that is gone is refused.
    unsafe { owned.Initialize(window)? };
    let asked = picker.PickSingleItemAsync()?;
    while asked.Status()?.0 == UNDER_WAY {
        let mut message = MSG::default();
        // SAFETY: the message has room for one.
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    match asked.GetResults() {
        Ok(item) => Ok(Some(item)),
        // Nothing at all is no error, but no choice.
        Err(e) if e.code().is_ok() => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_has_the_sound_of_its_program_and_a_screen_all() {
        let own = std::process::id();
        let window = |title: &str, process| (title.to_owned(), process);
        let there = There {
            windows: vec![
                window("Music", own + 1),
                window("Notes", own + 1),
                window("Notes", own + 2),
                window("Tabs", own + 3),
                window("Tabs", own + 3),
                window("Caelum", own),
            ],
            screens: vec![(1920, 1080)],
        };
        let of = |name, size| match belongs(&there, name, size) {
            Some(Whose::Of(process)) => format!("of {}", process - own),
            Some(Whose::Others) => "all".into(),
            None => "none".into(),
        };
        assert_eq!(of("Music", (800, 600)), "of 1");
        assert_eq!(of("Tabs", (800, 600)), "of 3");
        assert_eq!(of("Notes", (800, 600)), "none", "of one of two");
        assert_eq!(of("Caelum", (1920, 1080)), "none");
        assert_eq!(of("Display 1", (1920, 1080)), "all");
        assert_eq!(of("Closed", (800, 600)), "none");
    }
}
