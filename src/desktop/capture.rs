use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};

use cpal::traits::DeviceTrait;
use cpal::{FromSample, SampleFormat, SizedSample};

use super::device::CaptureFormat;
use super::session::EndSignal;
use super::writer::WriterMsg;
use crate::error::{Error, Result};

/// Where the audio callback sends what it hears.
pub struct CaptureLinks {
    pub writer: mpsc::Sender<WriterMsg>,
    pub pool: mpsc::Receiver<Vec<i16>>,
    /// False while paused.
    pub capturing: Arc<AtomicBool>,
    pub end: EndSignal,
}

/// Opens the input stream, converting whatever the device delivers to 16-bit.
pub fn open_stream(
    device: &cpal::Device,
    format: &CaptureFormat,
    links: CaptureLinks,
) -> Result<cpal::Stream> {
    match format.stream.sample_format() {
        SampleFormat::I16 => build::<i16>(device, format, links),
        SampleFormat::U16 => build::<u16>(device, format, links),
        SampleFormat::I32 => build::<i32>(device, format, links),
        SampleFormat::F32 => build::<f32>(device, format, links),
        _ => Err(Error::UnsupportedFormat),
    }
}

/// The callback does no file I/O and takes no locks: it converts into a
/// recycled buffer and hands it to the writer thread.
fn build<T>(
    device: &cpal::Device,
    format: &CaptureFormat,
    links: CaptureLinks,
) -> Result<cpal::Stream>
where
    T: SizedSample + Send + 'static,
    i16: FromSample<T>,
{
    let channels = format.stream.channels();
    let selected_channel = format.selected_channel;
    let end = links.end.clone();

    device
        .build_input_stream(
            &format.stream.config(),
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                if !links.capturing.load(Ordering::Relaxed) {
                    return;
                }
                let mut buffer = links.pool.try_recv().unwrap_or_default();
                buffer.extend(
                    kept_samples(data, selected_channel, channels)
                        .map(|&sample| i16::from_sample_(sample)),
                );
                if links.writer.send(WriterMsg::Samples(buffer)).is_err() {
                    links.end.failed("the writer thread stopped unexpectedly");
                }
            },
            move |error| end.failed(error.to_string()),
            None,
        )
        .map_err(|e| Error::Recording(format!("Failed to build audio stream: {e}")))
}

/// Samples that belong in the file: the whole interleaved buffer, or only the
/// selected channel's sample from each frame.
fn kept_samples<T>(data: &[T], selected: Option<u16>, channels: u16) -> impl Iterator<Item = &T> {
    let (offset, step) = match selected {
        Some(index) => (index as usize, channels as usize),
        None => (0, 1),
    };
    data.iter().skip(offset).step_by(step)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_every_channel_or_just_the_selected_one() {
        // Two interleaved frames: [left, right, left, right]
        let data = [1, 2, 3, 4];
        let kept = |selected| -> Vec<i32> { kept_samples(&data, selected, 2).copied().collect() };
        assert_eq!(kept(None), [1, 2, 3, 4]);
        assert_eq!(kept(Some(0)), [1, 3]);
        assert_eq!(kept(Some(1)), [2, 4]);
    }

    #[test]
    fn conversion_to_16_bit_saturates_instead_of_wrapping() {
        assert_eq!(i16::from_sample_(0.0f32), 0);
        assert_eq!(i16::from_sample_(1.0f32), i16::MAX);
        assert_eq!(i16::from_sample_(1.7f32), i16::MAX);
        assert_eq!(i16::from_sample_(-1.0f32), i16::MIN);
        assert_eq!(i16::from_sample_(32_768u16), 0);
        assert_eq!(i16::from_sample_(i32::MIN), i16::MIN);
    }
}
