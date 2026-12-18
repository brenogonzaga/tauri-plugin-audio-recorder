use cpal::traits::{DeviceTrait, HostTrait};
use cpal::{SampleFormat, SampleRate, SupportedStreamConfig, SupportedStreamConfigRange};

use crate::error::{Error, Result};
use crate::models::{AudioChannel, AudioDevice, AudioQuality};

/// The stream to open for a recording, and which of its channels to keep.
#[derive(Debug)]
pub struct CaptureFormat {
    pub stream: SupportedStreamConfig,
    /// `None` keeps every channel.
    pub selected_channel: Option<u16>,
}

impl CaptureFormat {
    /// Channels that end up in the file.
    pub fn output_channels(&self) -> u16 {
        match self.selected_channel {
            Some(_) => 1,
            None => self.stream.channels(),
        }
    }
}

pub fn list_devices() -> Result<Vec<AudioDevice>> {
    let host = cpal::default_host();
    let default_name = host.default_input_device().and_then(|d| d.name().ok());

    Ok(input_devices(&host)?
        .filter_map(|device| device.name().ok())
        .map(|name| AudioDevice {
            id: name.clone(),
            is_default: default_name.as_ref() == Some(&name),
            name,
        })
        .collect())
}

pub fn list_channels(device_id: Option<&str>) -> Result<Vec<AudioChannel>> {
    let device = find_input_device(device_id)?;
    Ok((0..channel_count(&device))
        .map(|index| AudioChannel {
            id: index.to_string(),
            name: format!("Channel {}", index + 1),
            is_default: index == 0,
        })
        .collect())
}

fn input_devices(host: &cpal::Host) -> Result<cpal::InputDevices<cpal::Devices>> {
    host.input_devices()
        .map_err(|e| Error::Recording(format!("Failed to enumerate devices: {e}")))
}

/// Resolve the input device for a recording: the device whose name matches
/// `device_id` (as returned by `get_devices`), or the system default when no
/// id is given.
///
/// A requested device that is no longer present falls back to the default so
/// the recording still succeeds. A `channel_id` requested alongside it is
/// still validated against the fallback device.
pub fn find_input_device(device_id: Option<&str>) -> Result<cpal::Device> {
    let host = cpal::default_host();
    if let Some(id) = device_id {
        let requested =
            input_devices(&host)?.find(|device| device.name().is_ok_and(|name| name == id));
        if let Some(device) = requested {
            return Ok(device);
        }
        log::warn!("Requested input device '{id}' not found, falling back to default");
    }
    host.default_input_device().ok_or(Error::DeviceNotFound)
}

/// Number of input channels a device can deliver: the widest configuration it
/// supports, since that is the stream a single channel has to be picked out of.
fn channel_count(device: &cpal::Device) -> u16 {
    let widest = device
        .supported_input_configs()
        .ok()
        .and_then(|configs| configs.map(|config| config.channels()).max());

    widest
        .or_else(|| device.default_input_config().ok().map(|c| c.channels()))
        .unwrap_or(1)
        .max(1)
}

/// Picks how to open `device` for the requested quality and channel.
pub fn capture_format(
    device: &cpal::Device,
    quality: AudioQuality,
    channel_id: Option<&str>,
) -> Result<CaptureFormat> {
    let available_channels = channel_count(device);
    let selected_channel = resolve_channel(channel_id, available_channels)?;
    let default = device
        .default_input_config()
        .map_err(|e| Error::Recording(format!("Failed to get device config: {e}")))?;

    let negotiated = device.supported_input_configs().ok().and_then(|configs| {
        negotiate(
            configs,
            quality.sample_rate(),
            // A single channel can only be picked out of a stream that
            // carries it, so capture them all and drop the rest on write.
            selected_channel.map_or(quality.channels(), |_| available_channels),
            selected_channel.is_some(),
            default.sample_format(),
        )
    });

    let stream = match negotiated {
        Some(stream) => stream,
        None if is_encodable(default.sample_format())
            && default.channels() > selected_channel.unwrap_or(0) =>
        {
            default
        }
        None => return Err(Error::UnsupportedFormat),
    };

    log::info!(
        "Capturing {}Hz, {} channel(s), {:?} for quality preset {quality:?}",
        stream.sample_rate().0,
        stream.channels(),
        stream.sample_format(),
    );
    Ok(CaptureFormat {
        stream,
        selected_channel,
    })
}

/// Resolve the channel index for a recording, or `None` to record every
/// channel. Unlike a missing device, a channel the device does not have is an
/// error — silently recording a different channel would be indistinguishable
/// from success.
fn resolve_channel(channel_id: Option<&str>, available: u16) -> Result<Option<u16>> {
    let Some(id) = channel_id else {
        return Ok(None);
    };
    let index: u16 = id
        .parse()
        .map_err(|_| Error::InvalidChannel(format!("'{id}' is not a channel id")))?;
    if index >= available {
        return Err(Error::InvalidChannel(format!(
            "'{id}' — device has {available} channel(s)"
        )));
    }
    Ok(Some(index))
}

/// Sample formats the capture callback can convert to 16-bit PCM.
fn is_encodable(format: SampleFormat) -> bool {
    matches!(
        format,
        SampleFormat::I16 | SampleFormat::U16 | SampleFormat::I32 | SampleFormat::F32
    )
}

/// The supported configuration closest to the requested preset.
///
/// Devices rarely offer every rate, so this settles for the nearest one,
/// preferring to exceed the preset over falling short of it. `exact_channels`
/// rules out streams of any other width, where a channel index would point at
/// a different physical channel.
fn negotiate(
    configs: impl IntoIterator<Item = SupportedStreamConfigRange>,
    sample_rate: u32,
    channels: u16,
    exact_channels: bool,
    preferred_format: SampleFormat,
) -> Option<SupportedStreamConfig> {
    configs
        .into_iter()
        .filter(|config| config.channels() > 0 && is_encodable(config.sample_format()))
        .filter(|config| !exact_channels || config.channels() == channels)
        .map(|config| {
            let nearest = sample_rate.clamp(config.min_sample_rate().0, config.max_sample_rate().0);
            config.with_sample_rate(SampleRate(nearest))
        })
        .min_by_key(|config| {
            let rate = config.sample_rate().0;
            (
                rate < sample_rate,
                rate.abs_diff(sample_rate),
                config.channels().abs_diff(channels),
                config.sample_format() != preferred_format,
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpal::SupportedBufferSize;

    fn range(
        channels: u16,
        min: u32,
        max: u32,
        format: SampleFormat,
    ) -> SupportedStreamConfigRange {
        SupportedStreamConfigRange::new(
            channels,
            SampleRate(min),
            SampleRate(max),
            SupportedBufferSize::Unknown,
            format,
        )
    }

    fn pick(
        configs: impl IntoIterator<Item = SupportedStreamConfigRange>,
        rate: u32,
        channels: u16,
        exact: bool,
    ) -> Option<(u32, u16, SampleFormat)> {
        negotiate(configs, rate, channels, exact, SampleFormat::F32)
            .map(|c| (c.sample_rate().0, c.channels(), c.sample_format()))
    }

    use SampleFormat::{F32, F64, I16};

    #[test]
    fn resolves_only_channels_the_device_has() {
        assert_eq!(resolve_channel(None, 2).unwrap(), None);
        assert_eq!(resolve_channel(Some("1"), 2).unwrap(), Some(1));
        for id in ["2", "abc", "-1", ""] {
            assert!(matches!(
                resolve_channel(Some(id), 2),
                Err(Error::InvalidChannel(_))
            ));
        }
    }

    #[test]
    fn an_exact_match_wins_over_a_wider_stream() {
        let configs = [range(8, 16_000, 48_000, F32), range(1, 44_100, 48_000, F32)];
        assert_eq!(pick(configs, 44_100, 1, false), Some((44_100, 1, F32)));
    }

    #[test]
    fn a_missing_rate_settles_for_the_nearest_one_above() {
        // A MacBook microphone asked for the 16kHz preset: 44.1kHz, not the
        // 96kHz the device may happen to be set to.
        let configs = [
            range(1, 96_000, 96_000, F32),
            range(1, 44_100, 44_100, F32),
            range(1, 8_000, 8_000, F32),
        ];
        assert_eq!(pick(configs, 16_000, 1, false), Some((44_100, 1, F32)));
    }

    #[test]
    fn a_rate_below_the_preset_is_the_last_resort() {
        let configs = [range(1, 8_000, 16_000, F32)];
        assert_eq!(pick(configs, 48_000, 2, false), Some((16_000, 1, F32)));
    }

    #[test]
    fn the_format_belongs_to_the_chosen_range() {
        // The default format only exists in stereo here; opening the mono
        // stream with it would be rejected by the driver.
        let configs = [range(2, 48_000, 48_000, F32), range(1, 48_000, 48_000, I16)];
        assert_eq!(pick(configs, 48_000, 1, false), Some((48_000, 1, I16)));
    }

    #[test]
    fn a_selected_channel_never_accepts_a_narrower_stream() {
        let configs = [range(2, 44_100, 48_000, F32)];
        assert_eq!(pick(configs, 44_100, 8, true), None);
        assert_eq!(pick(configs, 44_100, 8, false), Some((44_100, 2, F32)));
    }

    #[test]
    fn unusable_configurations_are_ignored() {
        let configs = [range(0, 8_000, 48_000, F32), range(1, 8_000, 48_000, F64)];
        assert_eq!(pick(configs, 44_100, 1, false), None);
    }
}
