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

struct Gain {
    level: Arc<Level>,
    smoothed: f32,
}
impl Gain {
    fn new(level: Arc<Level>) -> Self {
        let smoothed = level.config.gain(level.focused.load(Ordering::Relaxed));
        Self { level, smoothed }
    }
    fn current(&self) -> f32 {
        self.level.config.gain(self.level.focused.load(Ordering::Relaxed))
    }
    /// Ramps gain per frame over ~5 ms so volume or focus-mute changes never click.
    fn apply<T: Copy>(
        &mut self,
        data: &mut [T],
        channels: usize,
        sample_rate: u32,
        scale_sample: impl Fn(T, f32) -> T,
    ) {
        let target = self.current();
        if (self.smoothed - target).abs() < 1e-6 {
            self.smoothed = target;
            scale(data, target, scale_sample);
            return;
        }
        let ramp_frames = (sample_rate as usize / 200).max(1);
        let max_step = 1.0 / ramp_frames as f32;
        for frame in data.chunks_mut(channels.max(1)) {
            let delta = (target - self.smoothed).clamp(-max_step, max_step);
            self.smoothed += delta;
            let g = self.smoothed;
            for sample in frame {
                *sample = scale_sample(*sample, g);
            }
        }
        if (self.smoothed - target).abs() < 1e-6 {
            self.smoothed = target;
        }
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
    let mut gain = Gain::new(level);

    let stream = match format {
        SampleFormat::F32 => device.build_output_stream(
            &config,
            move |data: &mut [f32], _| {
                buffer.fill_f32(data, channels, sample_rate);
                gain.apply(data, channels, sample_rate, |s, g| s * g);
            },
            err_fn,
            None,
        )?,
        SampleFormat::I16 => device.build_output_stream(
            &config,
            move |data: &mut [i16], _| {
                buffer.fill_i16(data, channels, sample_rate);
                gain.apply(data, channels, sample_rate, |s, g| (f32::from(s) * g).round() as i16);
            },
            err_fn,
            None,
        )?,
        SampleFormat::U16 => device.build_output_stream(
            &config,
            move |data: &mut [u16], _| {
                buffer.fill_u16(data, channels, sample_rate);
                gain.apply(data, channels, sample_rate, |s, g| ((f32::from(s) - 32768.0) * g + 32768.0).round() as u16);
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
    fn gain_ramps_smoothly_without_step_clicks() {
        let config = SharedConfig::new(Config::default());
        let level = Level::new(config.clone());
        let mut gain = Gain::new(level.clone());
        config.update(|c| c.audio.mute_in_background = true);
        level.set_focused(false);

        let mut buf = [1.0f32; 480];
        gain.apply(&mut buf, 1, 48_000, |s, g| s * g);
        let mut prev = 1.0f32;
        for &v in &buf {
            assert!((prev - v).abs() <= 0.01, "abrupt gain jump: {prev} -> {v}");
            prev = v;
        }
        assert_eq!(prev, 0.0, "muted by the end of the 10 ms buffer");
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
