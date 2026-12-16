//! Host audio output through cpal, draining stereo samples from the runtime's
//! [`AudioBuffer`].

use crate::config::SharedConfig;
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

struct Gain(Arc<Level>);
impl Gain {
    fn new(level: Arc<Level>) -> Self {
        Self(level)
    }
    fn current(&self) -> f32 {
        self.0.config.gain(self.0.focused.load(Ordering::Relaxed))
    }
}

pub fn devices() -> Vec<String> {
    cpal::default_host().output_devices().into_iter().flatten().filter_map(|d| d.name().ok()).collect()
}

pub struct Output(std::thread::JoinHandle<()>, Arc<AtomicBool>);
impl Drop for Output {
    fn drop(&mut self) {
        self.1.store(true, Ordering::Release);
        self.0.thread().unpark();
    }
}

// Keep device enumeration and stream reconstruction off the callback thread.
pub fn open(buffer: Arc<AudioBuffer>, level: Arc<Level>) -> Output {
    let stop = Arc::new(AtomicBool::new(false));
    let done = stop.clone();
    let worker = std::thread::spawn(move || {
        let mut stream = None;
        let mut selected = None;
        let mut seen = None;
        let failed = Arc::new(AtomicBool::new(false));
        while !done.load(Ordering::Acquire) {
            let generation = level.config.generation();
            if seen != Some(generation) {
                seen = Some(generation);
                let device = level.config.snapshot().audio.device;
                if device != selected {
                    stream = None;
                    selected = device;
                }
            }
            if failed.swap(false, Ordering::AcqRel) {
                stream = None;
            }
            if stream.is_none() {
                match start(buffer.clone(), level.clone(), selected.as_deref(), failed.clone()) {
                    Ok(s) => stream = Some(s),
                    Err(e) => {
                        eprintln!("[audio] {e}");
                        std::thread::park_timeout(std::time::Duration::from_secs(2));
                        continue;
                    }
                }
            }
            std::thread::park_timeout(std::time::Duration::from_millis(250));
        }
    });
    Output(worker, stop)
}

fn start(
    buffer: Arc<AudioBuffer>,
    level: Arc<Level>,
    name: Option<&str>,
    failed: Arc<AtomicBool>,
) -> anyhow::Result<Stream> {
    let host = cpal::default_host();
    let device = match name {
        Some(name) => host
            .output_devices()?
            .find(|d| d.name().ok().as_deref() == Some(name))
            .ok_or_else(|| anyhow::anyhow!("output unavailable: {name}"))?,
        None => host.default_output_device().ok_or_else(|| anyhow::anyhow!("no default output device"))?,
    };
    let supported = device.default_output_config()?;
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let channels = usize::from(config.channels);
    let sample_rate = config.sample_rate.0;
    let err_fn = move |_| failed.store(true, Ordering::Release);
    let gain = Gain::new(level);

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
    Ok(stream)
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
        let gain = Gain::new(level.clone());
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
