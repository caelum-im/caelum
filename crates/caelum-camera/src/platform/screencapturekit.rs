// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The screens and windows of macOS, through ScreenCaptureKit. Its picker,
//! which asks the user, came with macOS 14. It needs no permission besides.

use std::ptr::NonNull;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::anyhow;
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, Message, define_class, msg_send};
use objc2_core_audio_types::{kAudioFormatFlagIsFloat, kAudioFormatLinearPCM};
use objc2_core_media::{CMAudioFormatDescriptionGetStreamBasicDescription, CMSampleBuffer, CMTime};
use objc2_core_video::{
    CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight,
    CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress, kCVPixelFormatType_32BGRA,
};
use objc2_foundation::NSError;
use objc2_screen_capture_kit::{
    SCContentFilter, SCContentSharingPicker, SCContentSharingPickerMode,
    SCContentSharingPickerObserver, SCStream, SCStreamConfiguration, SCStreamDelegate,
    SCStreamErrorCode, SCStreamOutput, SCStreamOutputType,
};

use crate::slot::Slot;
use crate::{Listen, Picture, ScreenProblem, convert};

/// What the user chose, on its way from the picker's thread.
struct Chosen(Retained<SCContentFilter>);

// SAFETY: a filter does not change once it is made.
unsafe impl Send for Chosen {}

type Answer = Result<Option<Chosen>, String>;

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = AllocAnyThread]
    #[name = "CaelumScreenChoice"]
    #[ivars = Sender<Answer>]
    struct Choice;

    unsafe impl NSObjectProtocol for Choice {}

    unsafe impl SCContentSharingPickerObserver for Choice {
        #[unsafe(method(contentSharingPicker:didCancelForStream:))]
        unsafe fn canceled(&self, _: &SCContentSharingPicker, _: Option<&SCStream>) {
            let _ = self.ivars().send(Ok(None));
        }

        #[unsafe(method(contentSharingPicker:didUpdateWithFilter:forStream:))]
        unsafe fn chose(
            &self,
            _: &SCContentSharingPicker,
            filter: &SCContentFilter,
            _: Option<&SCStream>,
        ) {
            let _ = self.ivars().send(Ok(Some(Chosen(filter.retain()))));
        }

        #[unsafe(method(contentSharingPickerStartDidFailWithError:))]
        unsafe fn failed(&self, error: &NSError) {
            let _ = self.ivars().send(Err(error.to_string()));
        }
    }
);

/// Where what comes goes.
#[derive(Clone, Default)]
struct To {
    pictures: Arc<Slot>,
    /// The sound, once someone listens.
    sound: Arc<Mutex<Option<Listen>>>,
}

impl To {
    fn sound(&self) -> MutexGuard<'_, Option<Listen>> {
        self.sound.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = AllocAnyThread]
    #[name = "CaelumScreenPictures"]
    #[ivars = To]
    struct Pictures;

    unsafe impl NSObjectProtocol for Pictures {}

    unsafe impl SCStreamOutput for Pictures {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        unsafe fn came(&self, _: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind == SCStreamOutputType::Screen
                && let Some(picture) = picture(sample)
            {
                self.ivars().pictures.put(picture);
            } else if kind == SCStreamOutputType::Audio
                && let Some(listen) = &*self.ivars().sound()
                && let Some(samples) = samples(sample)
            {
                listen(&samples);
            }
        }
    }

    unsafe impl SCStreamDelegate for Pictures {
        #[unsafe(method(stream:didStopWithError:))]
        unsafe fn stopped(&self, _: &SCStream, error: &NSError) {
            // The user stops it in the menu bar, or closed the window.
            log::info!("the screen is no longer shared: {error}");
            self.ivars().pictures.end(None);
        }
    }
);

/// The picture in a sample. Those that only say that nothing changed have
/// none.
fn picture(sample: &CMSampleBuffer) -> Option<Picture> {
    // SAFETY: the sample is there, and its pixels while they are locked.
    unsafe {
        let pixels = sample.image_buffer()?;
        let lock = CVPixelBufferLockFlags::ReadOnly;
        if CVPixelBufferLockBaseAddress(&pixels, lock) != 0 {
            return None;
        }
        let (width, height) = (
            CVPixelBufferGetWidth(&pixels),
            CVPixelBufferGetHeight(&pixels),
        );
        let stride = CVPixelBufferGetBytesPerRow(&pixels);
        let base = CVPixelBufferGetBaseAddress(&pixels);
        let picture = (!base.is_null()).then(|| {
            let data = std::slice::from_raw_parts(base.cast::<u8>(), stride * height);
            convert::bgra(data, width as u32, height as u32, stride as u32)
        });
        CVPixelBufferUnlockBaseAddress(&pixels, lock);
        picture?
            .inspect_err(|e| log::debug!("a broken picture: {e:#}"))
            .ok()
    }
}

/// The sound in a sample, as it was asked for: one channel of floats.
fn samples(sample: &CMSampleBuffer) -> Option<Vec<f32>> {
    // SAFETY: the sample is there, with what it says of itself, and there is
    // room for all that is copied.
    unsafe {
        let format = sample.format_description()?;
        let format = CMAudioFormatDescriptionGetStreamBasicDescription(&format).as_ref()?;
        let as_asked = format.mFormatID == kAudioFormatLinearPCM
            && format.mFormatFlags & kAudioFormatFlagIsFloat != 0
            && format.mBitsPerChannel == 32
            && format.mChannelsPerFrame == 1
            && format.mSampleRate == f64::from(crate::SOUND_RATE);
        if !as_asked {
            log::debug!("sound of the screen in {format:?}");
            return None;
        }
        let data = sample.data_buffer()?;
        let mut samples = vec![0f32; data.data_length() / 4];
        let to = NonNull::new(samples.as_mut_ptr())?.cast();
        (data.copy_data_bytes(0, samples.len() * 4, to) == 0).then_some(samples)
    }
}

pub struct Screen {
    to: To,
    /// The system hands over what plays there too.
    sounds: bool,
    stream: Retained<SCStream>,
    /// The stream keeps no hold of it as its delegate.
    _output: Retained<Pictures>,
}

impl Screen {
    pub fn choose() -> Result<Option<Self>, ScreenProblem> {
        if AnyClass::get(c"SCContentSharingPicker").is_none() {
            return Err(ScreenProblem::NotSupported);
        }
        match ask() {
            Ok(Some(Chosen(filter))) => Self::share(&filter).map(Some),
            Ok(None) => Ok(None),
            Err(why) => Err(ScreenProblem::Other(anyhow!("the picker: {why}"))),
        }
    }

    fn share(filter: &SCContentFilter) -> Result<Self, ScreenProblem> {
        let to = To::default();
        let output = Pictures::alloc().set_ivars(to.clone());
        // SAFETY: the classes are there, as the picker's is, and the calls
        // are as their headers say.
        unsafe {
            let output: Retained<Pictures> = msg_send![super(output), init];
            let settings = SCStreamConfiguration::new();
            let (size, scale) = (filter.contentRect().size, filter.pointPixelScale());
            let side = |points: f64| (points * f64::from(scale)).round().max(2.) as usize;
            settings.setWidth(side(size.width));
            settings.setHeight(side(size.height));
            settings.setMinimumFrameInterval(CMTime::new(1, crate::SCREEN_RATE as i32));
            settings.setPixelFormat(kCVPixelFormatType_32BGRA);
            // Others are to see what the user points at.
            settings.setShowsCursor(true);
            // For a window that is the sound of its program. The voices of
            // the call are not to go back to the others.
            settings.setCapturesAudio(true);
            settings.setExcludesCurrentProcessAudio(true);
            settings.setSampleRate(crate::SOUND_RATE as isize);
            settings.setChannelCount(1);
            let stream = SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                filter,
                &settings,
                Some(ProtocolObject::from_ref(&*output)),
            );
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    SCStreamOutputType::Screen,
                    Some(&DispatchQueue::new("im.caelum.screen", None)),
                )
                .map_err(|e| ScreenProblem::Other(anyhow!("{e}")))?;
            let sounds = stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    SCStreamOutputType::Audio,
                    Some(&DispatchQueue::new("im.caelum.screen-sound", None)),
                )
                .inspect_err(|e| log::warn!("no sound of the screen: {e}"))
                .is_ok();
            let (started_tx, started) = channel();
            let done = RcBlock::new(move |error: *mut NSError| {
                // SAFETY: null, or an error that is there for this call.
                let error = error.as_ref().map(|e| (e.code(), e.to_string()));
                let _ = started_tx.send(error);
            });
            stream.startCaptureWithCompletionHandler(Some(&done));
            match started.recv_timeout(Duration::from_secs(10)) {
                Ok(None) => {}
                Ok(Some((code, _))) if code == SCStreamErrorCode::UserDeclined.0 => {
                    return Err(ScreenProblem::NotAllowed);
                }
                Ok(Some((_, why))) => return Err(ScreenProblem::Other(anyhow!("{why}"))),
                Err(_) => return Err(ScreenProblem::Other(anyhow!("it does not start"))),
            }
            Ok(Self {
                to,
                sounds,
                stream,
                _output: output,
            })
        }
    }

    pub fn next(&mut self, wait: Duration) -> Result<Option<Picture>, ScreenProblem> {
        let next = self.to.pictures.take(wait);
        next.map_err(|why| ScreenProblem::Other(anyhow!("{why}")))
    }

    pub fn listen(&mut self, to: Listen) -> bool {
        *self.to.sound() = Some(to);
        self.sounds
    }

    pub fn is_over(&self) -> bool {
        self.to.pictures.is_over()
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // SAFETY: one that stopped already only reports an error.
        unsafe { self.stream.stopCaptureWithCompletionHandler(None) }
    }
}

/// Shows the system's picker and waits for the user.
fn ask() -> Answer {
    let (answer_tx, answer) = channel();
    let choice = Choice::alloc().set_ivars(answer_tx);
    // SAFETY: as above; the observer goes once it told what it was there for.
    unsafe {
        let choice: Retained<Choice> = msg_send![super(choice), init];
        let picker = SCContentSharingPicker::sharedPicker();
        let settings = picker.defaultConfiguration();
        settings.setAllowedPickerModes(
            SCContentSharingPickerMode::SingleWindow | SCContentSharingPickerMode::SingleDisplay,
        );
        // Another choice is a new start here.
        settings.setAllowsChangingSelectedContent(false);
        picker.setDefaultConfiguration(&settings);
        picker.addObserver(ProtocolObject::from_ref(&*choice));
        // It shows a window, as only the main thread may.
        DispatchQueue::main().exec_async(|| {
            let picker = SCContentSharingPicker::sharedPicker();
            picker.setActive(true);
            picker.present();
        });
        let answer = answer.recv().unwrap_or(Ok(None));
        picker.removeObserver(ProtocolObject::from_ref(&*choice));
        if !matches!(answer, Ok(Some(_))) {
            picker.setActive(false);
        }
        answer
    }
}
