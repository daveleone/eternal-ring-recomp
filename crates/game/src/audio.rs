//! Host audio output through cpal, draining stereo samples from the runtime's
//! [`AudioBuffer`].

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream};
use runtime::audio::buffer::AudioBuffer;
use std::sync::Arc;

pub struct Output {
    _stream: Stream,
}

/// Starts playback on the default audio output device, returning `None` if no
/// device is available or opening the stream fails.
pub fn open(buffer: Arc<AudioBuffer>) -> Option<Output> {
    match start(buffer) {
        Ok(output) => Some(output),
        Err(e) => {
            eprintln!("[audio] no audio output: {e}");
            None
        }
    }
}

fn start(buffer: Arc<AudioBuffer>) -> anyhow::Result<Output> {
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or_else(|| anyhow::anyhow!("no default output device"))?;
    let supported = device.default_output_config()?;
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let channels = usize::from(config.channels);
    let sample_rate = config.sample_rate.0;
    let err_fn = |err| eprintln!("[audio] stream error: {err}");

    let stream = match format {
        SampleFormat::F32 => device.build_output_stream(
            &config,
            move |data: &mut [f32], _| buffer.fill_f32(data, channels, sample_rate),
            err_fn,
            None,
        )?,
        SampleFormat::I16 => device.build_output_stream(
            &config,
            move |data: &mut [i16], _| buffer.fill_i16(data, channels, sample_rate),
            err_fn,
            None,
        )?,
        SampleFormat::U16 => device.build_output_stream(
            &config,
            move |data: &mut [u16], _| buffer.fill_u16(data, channels, sample_rate),
            err_fn,
            None,
        )?,
        other => anyhow::bail!("unsupported sample format: {other:?}"),
    };
    stream.play()?;
    let name = device.name().unwrap_or_else(|_| "default".into());
    eprintln!("[audio] output: {name} ({sample_rate} Hz, {channels} ch, {format:?})");
    Ok(Output { _stream: stream })
}
