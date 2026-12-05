//! Host audio output through cpal, draining stereo samples from the runtime's
//! [`AudioBuffer`].

use crate::config::{AudioConfig, SharedConfig};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream};
use runtime::audio::buffer::AudioBuffer;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// How loud the output plays: the volume setting, and silence in the
/// background if the player asked for it.
pub struct Level {
    config: Arc<SharedConfig>,
    focused: AtomicBool,
}

impl Level {
    pub fn new(config: Arc<SharedConfig>) -> Arc<Self> {
        Arc::new(Level { config, focused: AtomicBool::new(true) })
    }

    pub fn set_focused(&self, focused: bool) {
        self.focused.store(focused, Ordering::Relaxed);
    }
}

/// The audio thread's view of a [`Level`]: it reads the settings only when
/// they change.
struct Gain {
    level: Arc<Level>,
    seen: Option<u64>,
    audio: AudioConfig,
}

impl Gain {
    fn new(level: Arc<Level>) -> Self {
        Gain { level, seen: None, audio: AudioConfig::default() }
    }

    fn current(&mut self) -> f32 {
        let generation = self.level.config.generation();
        if self.seen != Some(generation) {
            self.seen = Some(generation);
            self.audio = self.level.config.snapshot().audio;
        }
        if self.audio.mute_in_background && !self.level.focused.load(Ordering::Relaxed) {
            0.0
        } else {
            self.audio.gain()
        }
    }
}

pub struct Output {
    _stream: Stream,
}

/// Starts playback on the default audio output device, returning `None` if no
/// device is available or opening the stream fails.
pub fn open(buffer: Arc<AudioBuffer>, level: Arc<Level>) -> Option<Output> {
    match start(buffer, level) {
        Ok(output) => Some(output),
        Err(e) => {
            eprintln!("[audio] no audio output: {e}");
            None
        }
    }
}

fn start(buffer: Arc<AudioBuffer>, level: Arc<Level>) -> anyhow::Result<Output> {
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or_else(|| anyhow::anyhow!("no default output device"))?;
    let supported = device.default_output_config()?;
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let channels = usize::from(config.channels);
    let sample_rate = config.sample_rate.0;
    let err_fn = |err| eprintln!("[audio] stream error: {err}");
    let mut gain = Gain::new(level);

    let stream = match format {
        SampleFormat::F32 => device.build_output_stream(
            &config,
            move |data: &mut [f32], _| {
                buffer.fill_f32(data, channels, sample_rate);
                scale(data, gain.current(), |s, g| s * g);
            },
            err_fn,
            None,
        )?,
        SampleFormat::I16 => device.build_output_stream(
            &config,
            move |data: &mut [i16], _| {
                buffer.fill_i16(data, channels, sample_rate);
                scale(data, gain.current(), |s, g| (f32::from(s) * g).round() as i16);
            },
            err_fn,
            None,
        )?,
        SampleFormat::U16 => device.build_output_stream(
            &config,
            move |data: &mut [u16], _| {
                buffer.fill_u16(data, channels, sample_rate);
                scale(data, gain.current(), |s, g| ((f32::from(s) - 32768.0) * g + 32768.0).round() as u16);
            },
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

fn scale<T: Copy>(data: &mut [T], gain: f32, apply: impl Fn(T, f32) -> T) {
    if gain != 1.0 {
        data.iter_mut().for_each(|s| *s = apply(*s, gain));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn gain_follows_the_settings_and_the_focus() {
        let config = SharedConfig::new(Config::default());
        let level = Level::new(config.clone());
        let mut gain = Gain::new(level.clone());
        assert_eq!(gain.current(), 1.0);

        config.update(|c| c.audio.volume = 50);
        assert_eq!(gain.current(), 0.25);

        level.set_focused(false);
        assert_eq!(gain.current(), 0.25, "not muted unless asked");
        config.update(|c| c.audio.mute_in_background = true);
        assert_eq!(gain.current(), 0.0);
        level.set_focused(true);
        assert_eq!(gain.current(), 0.25);
    }

    #[test]
    fn samples_scale_around_silence() {
        let mut floats = [1.0f32, -0.5];
        scale(&mut floats, 0.5, |s, g| s * g);
        assert_eq!(floats, [0.5, -0.25]);
        let mut unsigned = [65535u16, 32768, 0];
        scale(&mut unsigned, 0.0, |s, g| ((f32::from(s) - 32768.0) * g + 32768.0).round() as u16);
        assert_eq!(unsigned, [32768; 3]);
    }
}
