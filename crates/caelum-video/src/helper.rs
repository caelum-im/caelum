// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The process that decodes with the graphics card. A driver may crash or
//! hang on what a stranger put in a file, and so may what reads the file for
//! it; there, neither takes Caelum along.
//!
//! It is the same program, started with [`ARGUMENT`]. It reads [`Order`]s
//! and writes [`Answer`]s, and goes when there are no more orders.

use std::io::{self, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context as _, Result, bail, ensure};
use gpu_video::parameters::{DecoderParameters, VideoDeviceDescriptor, VideoInstanceDescriptor};
use gpu_video::{BytesDecoderH264, DecoderEvent, EncodedInputChunk, VideoInstance};

use crate::media::Micros;

const ARGUMENT: &str = "--decode-video";
/// Graphics cards decode no wider or higher H.264.
pub const LONGEST_SIDE: u32 = 4096;
/// No encoded picture is larger.
const LARGEST_SAMPLE: u32 = 64 * 1024 * 1024;

/// What Caelum tells the helper.
#[derive(Debug, PartialEq)]
pub enum Order {
    /// Decode an encoded picture, shown at the time.
    Decode(Micros, Vec<u8>),
    /// Hand over the pictures still on their way, then say so.
    Finish,
}

/// What the helper says.
#[derive(Debug, PartialEq)]
pub enum Answer {
    Picture(Micros, Nv12),
    Finished,
    /// It cannot decode this video, or not any further, and goes.
    Failed(String),
    /// No graphics card here decodes videos.
    NoCard,
}

/// A picture as graphics cards give it: a byte of brightness for each pixel,
/// then two of color for each two by two.
#[derive(PartialEq)]
pub struct Nv12 {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl std::fmt::Debug for Nv12 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Nv12({} × {})", self.width, self.height)
    }
}

impl Nv12 {
    /// How many bytes one has, if it may be that large.
    fn len(width: u32, height: u32) -> Option<usize> {
        let sides = 2..=LONGEST_SIDE;
        let fits = sides.contains(&width) && sides.contains(&height);
        (fits && width % 2 == 0 && height % 2 == 0)
            .then(|| width as usize * height as usize * 3 / 2)
    }
}

fn number<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn bytes(input: &mut impl Read, len: usize) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; len];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

impl Order {
    pub fn write(&self, to: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Decode(at, data) => {
                let len = u32::try_from(data.len()).map_err(io::Error::other)?;
                to.write_all(b"d")?;
                to.write_all(&at.to_le_bytes())?;
                to.write_all(&len.to_le_bytes())?;
                to.write_all(data)?;
            }
            Self::Finish => to.write_all(b"f")?,
        }
        to.flush()
    }

    /// The next one; an error at the end too.
    fn read(from: &mut impl Read) -> Result<Self> {
        Ok(match &number(from)? {
            b"d" => {
                let at = Micros::from_le_bytes(number(from)?);
                let len = u32::from_le_bytes(number(from)?);
                ensure!(len <= LARGEST_SAMPLE, "a sample of {len} bytes");
                Self::Decode(at, bytes(from, len as usize)?)
            }
            b"f" => Self::Finish,
            _ => bail!("an unknown order"),
        })
    }
}

impl Answer {
    fn write(&self, to: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Picture(at, picture) => {
                to.write_all(b"p")?;
                to.write_all(&at.to_le_bytes())?;
                to.write_all(&picture.width.to_le_bytes())?;
                to.write_all(&picture.height.to_le_bytes())?;
                to.write_all(&picture.data)?;
            }
            Self::Finished => to.write_all(b"f")?,
            Self::Failed(why) => {
                let why = &why.as_bytes()[..why.len().min(u16::MAX.into())];
                to.write_all(b"x")?;
                to.write_all(&(why.len() as u16).to_le_bytes())?;
                to.write_all(why)?;
            }
            Self::NoCard => to.write_all(b"n")?,
        }
        to.flush()
    }

    /// The next one; an error at the end too.
    pub fn read(from: &mut impl Read) -> Result<Self> {
        Ok(match &number(from)? {
            b"p" => {
                let at = Micros::from_le_bytes(number(from)?);
                let width = u32::from_le_bytes(number(from)?);
                let height = u32::from_le_bytes(number(from)?);
                let len = Nv12::len(width, height).context("a picture of an odd size")?;
                let data = bytes(from, len)?;
                Self::Picture(
                    at,
                    Nv12 {
                        width,
                        height,
                        data,
                    },
                )
            }
            b"f" => Self::Finished,
            b"x" => {
                let len = u16::from_le_bytes(number(from)?);
                let why = bytes(from, len.into())?;
                Self::Failed(String::from_utf8_lossy(&why).into_owned())
            }
            b"n" => Self::NoCard,
            _ => bail!("the helper says what makes no sense"),
        })
    }
}

/// Where a decoder's pictures go, in the order they are shown in.
pub type Pictures = Box<dyn FnMut(Micros, Nv12) + Send>;

/// What decodes there.
pub trait Card {
    /// Decodes an encoded picture, a byte stream as in H.264's Annex B.
    fn decode(&mut self, at: Micros, data: &[u8]) -> Result<()>;
    /// Hands over all pictures still on their way.
    fn finish(&mut self) -> Result<()>;
}

/// Follows the orders until there are no more. `open` finds what decodes,
/// if there is anything.
pub fn serve<C: Card>(
    input: impl Read,
    output: impl Write + Send + 'static,
    open: impl FnOnce(Pictures) -> Result<Option<C>>,
) {
    let output = Arc::new(Mutex::new(output));
    let say = move |answer: Answer| {
        let mut output = output.lock().unwrap_or_else(|e| e.into_inner());
        answer.write(&mut *output)
    };
    let pictures = {
        let say = say.clone();
        // Not heard anymore, it is about to go.
        Box::new(move |at, picture| drop(say(Answer::Picture(at, picture))))
    };
    let work = || -> Result<()> {
        let Some(mut card) = open(pictures)? else {
            return Ok(say(Answer::NoCard)?);
        };
        let mut input = BufReader::new(input);
        while let Ok(order) = Order::read(&mut input) {
            match order {
                Order::Decode(at, data) => card.decode(at, &data)?,
                Order::Finish => {
                    card.finish()?;
                    say(Answer::Finished)?;
                }
            }
        }
        Ok(())
    };
    if let Err(e) = work() {
        let _ = say(Answer::Failed(format!("{e:#}")));
    }
}

/// Vulkan's or VideoToolbox's decoder.
pub struct Gpu(BytesDecoderH264);

impl Gpu {
    pub fn open(mut pictures: Pictures) -> Result<Option<Self>> {
        let Ok(instance) = VideoInstance::new(&VideoInstanceDescriptor::default()) else {
            return Ok(None);
        };
        let Some(card) = instance.iter_adapters().ok().and_then(|mut cards| {
            cards.find(|card| card.info().decode_capabilities.h264.is_some())
        }) else {
            return Ok(None);
        };
        let device = card.create_device(&VideoDeviceDescriptor::default())?;
        let decoder =
            device.create_bytes_decoder_h264(DecoderParameters::default(), move |frame| {
                let at = frame.metadata.pts.unwrap_or_default().cast_signed();
                let picture = Nv12 {
                    width: frame.data.width,
                    height: frame.data.height,
                    data: frame.data.frame,
                };
                // Another size than it says would garble all that follows.
                if Nv12::len(picture.width, picture.height) == Some(picture.data.len()) {
                    pictures(at, picture);
                }
            })?;
        Ok(Some(Self(decoder)))
    }
}

impl Card for Gpu {
    fn decode(&mut self, at: Micros, data: &[u8]) -> Result<()> {
        self.0.decode(EncodedInputChunk {
            data,
            pts: Some(at.cast_unsigned()),
        })?;
        // It would wait for the next one to see that this one is whole.
        Ok(self.0.process_event(DecoderEvent::SignalFrameEnd)?)
    }

    fn finish(&mut self) -> Result<()> {
        Ok(self.0.flush()?)
    }
}

/// This program, which can be a helper.
static PROGRAM: OnceLock<PathBuf> = OnceLock::new();

/// Lets videos be decoded by the graphics card. A program calls this before
/// anything else: it is started again for that, and then this says so once
/// that is over, and the program is to end.
pub fn helped() -> bool {
    if std::env::args_os().nth(1).is_some_and(|a| a == ARGUMENT) {
        serve(io::stdin(), io::stdout(), Gpu::open);
        return true;
    }
    if let Ok(program) = std::env::current_exe() {
        let _ = PROGRAM.set(program);
    }
    false
}

/// Starts a helper, if the program said it can be one.
pub fn command() -> Option<std::process::Command> {
    let mut command = std::process::Command::new(PROGRAM.get()?);
    command.arg(ARGUMENT);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    Some(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_and_answers_arrive_as_they_were_sent() {
        let orders = [
            Order::Decode(-40_000, vec![1, 2, 3]),
            Order::Finish,
            Order::Decode(i64::MAX, Vec::new()),
        ];
        let mut sent = Vec::new();
        for order in &orders {
            order.write(&mut sent).unwrap();
        }
        let mut sent = &sent[..];
        for order in orders {
            assert_eq!(Order::read(&mut sent).unwrap(), order);
        }
        assert!(Order::read(&mut sent).is_err());

        let answers = [
            Answer::Picture(
                -7,
                Nv12 {
                    width: 4,
                    height: 2,
                    data: (0..12).collect(),
                },
            ),
            Answer::Finished,
            Answer::Failed("why".into()),
            Answer::NoCard,
        ];
        let mut sent = Vec::new();
        for answer in &answers {
            answer.write(&mut sent).unwrap();
        }
        let mut sent = &sent[..];
        for answer in answers {
            assert_eq!(Answer::read(&mut sent).unwrap(), answer);
        }
        assert!(Answer::read(&mut sent).is_err());
    }

    #[test]
    fn a_picture_that_would_fill_the_memory_is_refused() {
        let mut said = b"p".to_vec();
        said.extend([0; 8]);
        said.extend(u32::MAX.to_le_bytes());
        said.extend(u32::MAX.to_le_bytes());
        assert!(Answer::read(&mut &said[..]).is_err());
    }
}
