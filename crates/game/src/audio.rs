//! Host audio output through cpal, draining stereo samples from the runtime's
//! [`AudioBuffer`].

use crate::config::SharedConfig;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream};
use runtime::audio::buffer::AudioBuffer;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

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

/// How often an output that could not be opened is tried again.
const RETRY: Duration = Duration::from_secs(2);

/// The open stream, on the device picked in the settings or, while that one
/// is missing, on the system's default.
struct Player<S> {
    stream: Option<S>,
    selected: Option<String>,
    /// `stream` stands in for the selected device.
    fallback: bool,
    retry_at: Option<Instant>,
    last_error: String,
}

impl<S> Default for Player<S> {
    fn default() -> Self {
        Player { stream: None, selected: None, fallback: false, retry_at: None, last_error: String::new() }
    }
}

impl<S> Player<S> {
    /// `failed`: the stream stopped working. `open` takes a device's name, or None for the default.
    fn update(
        &mut self,
        now: Instant,
        selected: Option<String>,
        failed: bool,
        mut open: impl FnMut(Option<&str>) -> anyhow::Result<S>,
    ) {
        if failed || selected != self.selected {
            self.stream = None;
            self.selected = selected;
            self.retry_at = None;
        }
        let playing = self.stream.is_some() && !self.fallback;
        if playing || self.retry_at.is_some_and(|t| now < t) {
            return;
        }
        self.retry_at = Some(now + RETRY);
        match open(self.selected.as_deref()) {
            Ok(stream) => {
                self.stream = Some(stream);
                self.fallback = false;
                self.last_error.clear();
                return;
            }
            Err(e) => self.log(e),
        }
        if self.stream.is_none() && self.selected.is_some() {
            match open(None) {
                Ok(stream) => {
                    self.stream = Some(stream);
                    self.fallback = true;
                    eprintln!("[audio] using the default output until the selected one is back");
                }
                Err(e) => self.log(e),
            }
        }
    }

    /// Once, not at every retry.
    fn log(&mut self, error: anyhow::Error) {
        let error = error.to_string();
        if self.last_error != error {
            eprintln!("[audio] {error}");
            self.last_error = error;
        }
    }
}

// Keep device enumeration and stream reconstruction off the callback thread.
pub fn open(buffer: Arc<AudioBuffer>, level: Arc<Level>) -> Output {
    let stop = Arc::new(AtomicBool::new(false));
    let done = stop.clone();
    let worker = std::thread::spawn(move || {
        let mut player = Player::default();
        let mut selected = None;
        let mut seen = None;
        while !done.load(Ordering::Acquire) {
            let generation = level.config.generation();
            if seen != Some(generation) {
                seen = Some(generation);
                selected = level.config.snapshot().audio.device;
            }
            let failed = player
                .stream
                .as_ref()
                .is_some_and(|(_, failed): &(Stream, Arc<AtomicBool>)| failed.load(Ordering::Acquire));
            player.update(Instant::now(), selected.clone(), failed, |name| {
                let failed = Arc::new(AtomicBool::new(false));
                Ok((start(buffer.clone(), level.clone(), name, failed.clone())?, failed))
            });
            std::thread::park_timeout(Duration::from_millis(250));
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
    fn a_missing_device_falls_back_to_the_default_until_it_is_back() {
        use std::cell::RefCell;
        let (present, tried) = (RefCell::new(vec!["default"]), RefCell::new(Vec::new()));
        let open = |name: Option<&str>| {
            let name = name.unwrap_or("default").to_owned();
            tried.borrow_mut().push(name.clone());
            anyhow::ensure!(present.borrow().contains(&name.as_str()), "output unavailable: {name}");
            Ok(name)
        };
        let usb = || Some("usb".to_owned());
        let mut player = Player::default();
        let mut now = Instant::now();

        player.update(now, usb(), false, open);
        assert_eq!(player.stream.as_deref(), Some("default"));
        player.update(now, usb(), false, open);
        assert_eq!(tried.take(), ["usb", "default"], "no retry before its time");

        // Retries leave the default playing.
        now += RETRY;
        player.update(now, usb(), false, open);
        assert_eq!((player.stream.as_deref(), tried.take()), (Some("default"), vec!["usb".into()]));

        present.borrow_mut().push("usb");
        now += RETRY;
        player.update(now, usb(), false, open);
        assert_eq!(player.stream.as_deref(), Some("usb"));
        now += RETRY;
        tried.take();
        player.update(now, usb(), false, open);
        assert!(tried.take().is_empty(), "nothing to do while it plays");

        // Unplugged while playing: at once, without waiting for a retry.
        present.borrow_mut().pop();
        player.update(now, usb(), true, open);
        assert_eq!(player.stream.as_deref(), Some("default"));
        player.update(now, None, false, open);
        assert!(player.stream.as_deref() == Some("default") && !player.fallback, "picked by the player");

        present.borrow_mut().clear();
        player.update(now, None, true, open);
        assert_eq!(player.stream, None);
        present.borrow_mut().push("default");
        player.update(now + RETRY, None, false, open);
        assert_eq!(player.stream.as_deref(), Some("default"));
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
