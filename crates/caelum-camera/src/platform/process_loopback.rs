// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What programs play, on Windows: WASAPI's process loopback, which can
//! leave one out, or take only one, with those it started. It came with
//! version 2004 of Windows 10.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVE_FORMAT_PCM, WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{BLOB, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{Error, IUnknown, Interface, Result as Outcome, implement};

use crate::Listen;

/// How long the system may take to begin.
const PATIENCE: Duration = Duration::from_secs(3);
/// How much the system keeps for Caelum, in units of 100 ns.
const KEPT: i64 = 2_000_000;

/// Whose sound to take.
#[derive(Clone, Copy, Debug)]
pub enum Whose {
    /// That of all programs but Caelum.
    Others,
    /// That of this process, and those it started.
    Of(u32),
}

/// What programs play, until this is dropped.
pub struct Sound {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Sound {
    /// `None` if the system cannot, as before that version.
    pub fn start(whose: Whose, listen: Listen) -> Option<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let (began_tx, began) = channel();
        let stops = stop.clone();
        let thread = std::thread::Builder::new()
            .name("screen sound".into())
            .spawn(move || {
                // SAFETY: the thread is new, and ends after this.
                let outcome =
                    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }.and_then(|()| {
                        let outcome = run(whose, &listen, &stops, &began_tx);
                        // SAFETY: as above; what was made is gone.
                        unsafe { CoUninitialize() };
                        outcome
                    });
                if let Err(e) = outcome {
                    log::info!("no sound of the screen: {e}");
                }
            })
            .ok()?;
        let this = Self {
            stop,
            thread: Some(thread),
        };
        began.recv_timeout(PATIENCE).ok().map(|()| this)
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Told, on a thread of the system's, once there is an answer.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Answered(Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Answered_Impl {
    fn ActivateCompleted(
        &self,
        _: windows::core::Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> Outcome<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

fn activate(whose: Whose) -> Outcome<IAudioClient> {
    let (process, mode) = match whose {
        Whose::Others => (
            std::process::id(),
            PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
        ),
        Whose::Of(process) => (process, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE),
    };
    let mut wanted = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: process,
                ProcessLoopbackMode: mode,
            },
        },
    };
    // Never cleared, which would free what is on the stack here.
    let parameters = std::mem::ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of_val(&wanted) as u32,
                        pBlobData: (&raw mut wanted).cast(),
                    },
                },
            }),
        },
    });
    let (answered_tx, answered): (_, Receiver<()>) = channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Answered(answered_tx).into();
    // SAFETY: the parameters are there until there is an answer, or for as
    // long as the system may take for one.
    unsafe {
        let asked = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*parameters),
            &handler,
        )?;
        // The parameters are copied by now, so giving up is safe.
        if answered.recv_timeout(PATIENCE).is_err() {
            return Err(Error::empty());
        }
        let (mut outcome, mut client) = (Default::default(), None::<IUnknown>);
        asked.GetActivateResult(&mut outcome, &mut client)?;
        outcome.ok()?;
        client.ok_or_else(Error::empty)?.cast()
    }
}

/// Closes an event once nothing waits for it.
struct Event(HANDLE);

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: it is ours.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn run(whose: Whose, listen: &Listen, stop: &AtomicBool, began: &Sender<()>) -> Outcome<()> {
    const CHANNELS: u16 = 2;
    let client = activate(whose)?;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: CHANNELS,
        nSamplesPerSec: crate::SOUND_RATE,
        nAvgBytesPerSec: crate::SOUND_RATE * u32::from(CHANNELS) * 2,
        nBlockAlign: CHANNELS * 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    // SAFETY: the client and what it makes are there, and each buffer from
    // when it is taken until it is given back.
    unsafe {
        let event = Event(CreateEventW(None, false, false, None)?);
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            KEPT,
            0,
            &format,
            None,
        )?;
        client.SetEventHandle(event.0)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        let _ = began.send(());
        let mut mixed = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            // Nothing comes while nothing plays.
            WaitForSingleObject(event.0, 100);
            while capture.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                mixed.clear();
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    mixed.resize(frames as usize, 0.);
                } else {
                    let pairs =
                        std::slice::from_raw_parts(data.cast::<[i16; 2]>(), frames as usize);
                    mixed.extend(
                        pairs
                            .iter()
                            .map(|&[left, right]| (f32::from(left) + f32::from(right)) / 65536.),
                    );
                }
                capture.ReleaseBuffer(frames)?;
                listen(&mixed);
            }
        }
        client.Stop()
    }
}
