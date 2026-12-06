//! Cutscene playback: decodes MPEG-2 video from `.PSS` files via `ffmpeg` and
//! streams the container's `SShd`/`SSbd` PCM audio through [`AudioBuffer`].

use crate::window::FrameSender;
use anyhow::{Context, Result};
use formats::pss::{self, AudioStream};
use runtime::audio::buffer::{AudioBuffer, INPUT_RATE};
use runtime::gs::Frame;
use runtime::sif::pad::{Input, button};
use std::fs::File;
use std::io::{BufReader, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const SKIP_BUTTONS: u16 = button::START | button::CROSS | button::CIRCLE;
/// Audio kept buffered ahead of playback time (60 ms, safely inside `AudioBuffer`'s 100 ms cap).
const AUDIO_LEAD_SECS: f64 = 0.060;
const POLL_STEP: Duration = Duration::from_millis(5);

pub fn player(
    game_dir: PathBuf,
    frames: FrameSender,
    audio: Option<Arc<AudioBuffer>>,
    inputs: Vec<Arc<Input>>,
) -> impl FnMut(&str) + Send + 'static {
    let skip_all = std::env::var_os("ER_SKIP_FMV").is_some();
    move |name: &str| {
        if skip_all {
            eprintln!("[fmv] {name}: skipped (ER_SKIP_FMV)");
            return;
        }
        if let Err(e) = play(&game_dir, name, &frames, audio.as_deref(), &inputs) {
            eprintln!("[fmv] {name}: {e:#}");
        }
    }
}

fn play(
    game_dir: &Path,
    name: &str,
    frames: &FrameSender,
    audio: Option<&AudioBuffer>,
    inputs: &[Arc<Input>],
) -> Result<()> {
    let Some(path) = resolve_movie_path(game_dir, name) else {
        anyhow::bail!("movie file not found in {}", game_dir.display());
    };

    let info = pss::probe(BufReader::new(File::open(&path).with_context(|| format!("opening {}", path.display()))?))
        .with_context(|| format!("probing {}", path.display()))?;
    let video = info.video;
    if video.width == 0 || video.height == 0 || video.fps_num == 0 || video.fps_den == 0 {
        anyhow::bail!("invalid video parameters: {video:?}");
    }

    let mut audio_stream = match audio {
        Some(_) => AudioStream::open(BufReader::new(File::open(&path)?))?,
        None => None,
    };

    let child = match Command::new(crate::paths::ffmpeg())
        .args(["-hide_banner", "-v", "error", "-i"])
        .arg(&path)
        .args(["-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(child) => child,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            eprintln!("[fmv] {name}: ffmpeg not found next to the game or on PATH, skipping");
            return Ok(());
        }
        Err(e) => return Err(e).context("spawning ffmpeg"),
    };
    let mut guard = ChildGuard(child);
    let mut stdout = guard.0.stdout.take().context("ffmpeg stdout missing")?;

    if let Some(buf) = audio {
        buf.clear();
    }
    eprintln!(
        "[fmv] playing {name} ({}x{} @ {:.2} fps{})",
        video.width,
        video.height,
        f64::from(video.fps_num) / f64::from(video.fps_den),
        match info.audio {
            Some(a) => format!(", {} Hz {} ch", a.sample_rate, a.channels),
            None => String::new(),
        }
    );

    let frame_bytes = video.width as usize * video.height as usize * 4;
    let mut raw = vec![0u8; frame_bytes];
    let mut audio_feeder = audio_stream.take().map(AudioFeeder::new);
    let mut skip = SkipDetector::new(inputs);

    // Wait for ffmpeg to decode the first frame before starting the A/V clock
    // so audio and video launch in sync regardless of process startup time.
    if !read_frame(&mut stdout, &mut raw)? {
        return Ok(());
    }
    if skip.triggered(inputs) {
        return Ok(());
    }

    let started = Instant::now();
    if let (Some(feeder), Some(buf)) = (&mut audio_feeder, audio) {
        feeder.pump(Duration::ZERO, buf)?;
    }
    frames.present(Frame { width: video.width, height: video.height, pixels: rgba_to_u32(&raw) });
    let mut frame_index = 1u64;
    let mut skipped = false;

    loop {
        if let (Some(feeder), Some(buf)) = (&mut audio_feeder, audio) {
            feeder.pump(started.elapsed(), buf)?;
        }
        if skip.triggered(inputs) {
            skipped = true;
            break;
        }
        if !read_frame(&mut stdout, &mut raw)? {
            break;
        }

        let target = frame_deadline(frame_index, video.fps_num, video.fps_den);
        if !wait_until(started, target, &mut audio_feeder, audio, &mut skip, inputs)? {
            skipped = true;
            break;
        }

        frames.present(Frame { width: video.width, height: video.height, pixels: rgba_to_u32(&raw) });
        frame_index += 1;
    }

    if !skipped && frame_index > 0 {
        let end = frame_deadline(frame_index, video.fps_num, video.fps_den);
        let _ = wait_until(started, end, &mut audio_feeder, audio, &mut skip, inputs);
    }
    if skipped && let Some(buf) = audio {
        buf.clear();
    }
    Ok(())
}

fn frame_deadline(index: u64, fps_num: u32, fps_den: u32) -> Duration {
    let nanos = u128::from(index) * u128::from(fps_den) * 1_000_000_000 / u128::from(fps_num);
    Duration::from_nanos(nanos as u64)
}

fn wait_until<R: Read>(
    started: Instant,
    deadline: Duration,
    feeder: &mut Option<AudioFeeder<R>>,
    audio: Option<&AudioBuffer>,
    skip: &mut SkipDetector,
    inputs: &[Arc<Input>],
) -> Result<bool> {
    loop {
        if let (Some(f), Some(buf)) = (feeder.as_mut(), audio) {
            f.pump(started.elapsed(), buf)?;
        }
        if skip.triggered(inputs) {
            return Ok(false);
        }
        let now = started.elapsed();
        if now >= deadline {
            return Ok(true);
        }
        std::thread::sleep((deadline - now).min(POLL_STEP));
    }
}

fn read_frame(reader: &mut impl Read, buf: &mut [u8]) -> Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = reader.read(&mut buf[filled..]).context("reading video frame from ffmpeg")?;
        if n == 0 {
            return Ok(false);
        }
        filled += n;
    }
    Ok(true)
}

fn rgba_to_u32(raw: &[u8]) -> Vec<u32> {
    raw.as_chunks::<4>().0.iter().copied().map(u32::from_le_bytes).collect()
}

/// Strips optional PS2 `cdrom0:\` prefix and `;1` version suffix.
fn normalize_movie_name(name: &str) -> String {
    let trimmed = name.split_once(':').map_or(name, |(_, rest)| rest);
    let trimmed = trimmed.split(';').next().unwrap_or(trimmed).trim_start_matches(['\\', '/']);
    trimmed.replace('\\', "/")
}

/// Resolves a PS2 movie filename (e.g. `AGETEC.PSS` or `cdrom0:\AGETEC.PSS;1`)
/// inside `game_dir`, falling back to a case-insensitive match on Linux.
fn resolve_movie_path(game_dir: &Path, name: &str) -> Option<PathBuf> {
    let rel = normalize_movie_name(name);
    let direct = game_dir.join(&rel);
    if direct.is_file() {
        return Some(direct);
    }
    let file_name = Path::new(&rel).file_name()?.to_str()?;
    std::fs::read_dir(game_dir).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        (path.is_file() && entry.file_name().to_str().is_some_and(|n| n.eq_ignore_ascii_case(file_name)))
            .then_some(path)
    })
}

/// Edge-triggered skip detection so a button already held when the movie
/// starts does not immediately dismiss it.
struct SkipDetector {
    prev: u16,
}

impl SkipDetector {
    fn new(inputs: &[Arc<Input>]) -> Self {
        SkipDetector { prev: held_buttons(inputs) }
    }

    fn triggered(&mut self, inputs: &[Arc<Input>]) -> bool {
        let cur = held_buttons(inputs);
        let pressed = cur & !self.prev;
        self.prev = cur;
        pressed & SKIP_BUTTONS != 0
    }
}

fn held_buttons(inputs: &[Arc<Input>]) -> u16 {
    inputs.iter().fold(0, |acc, input| acc | input.get().buttons)
}

/// Streams PCM audio from [`AudioStream`] into [`AudioBuffer`] paced to wall time.
struct AudioFeeder<R: Read> {
    stream: AudioStream<R>,
    pushed: u64,
    eof: bool,
    scratch: Vec<[i16; 2]>,
}

impl<R: Read> AudioFeeder<R> {
    fn new(stream: AudioStream<R>) -> Self {
        AudioFeeder { stream, pushed: 0, eof: false, scratch: vec![[0; 2]; 1024] }
    }

    fn pump(&mut self, elapsed: Duration, buffer: &AudioBuffer) -> Result<()> {
        if self.eof {
            return Ok(());
        }
        let rate = self.stream.info().sample_rate.max(1);
        let target = ((elapsed.as_secs_f64() + AUDIO_LEAD_SECS) * f64::from(rate)) as u64;
        while self.pushed < target {
            let want = (target - self.pushed).min(self.scratch.len() as u64) as usize;
            let got = self.stream.read_frames(&mut self.scratch[..want])?;
            if got == 0 {
                self.eof = true;
                break;
            }
            if rate == INPUT_RATE {
                buffer.push(&self.scratch[..got]);
            } else {
                let resampled = resample_linear(&self.scratch[..got], rate, INPUT_RATE);
                buffer.push(&resampled);
            }
            self.pushed += got as u64;
        }
        Ok(())
    }
}

fn resample_linear(input: &[[i16; 2]], from_rate: u32, to_rate: u32) -> Vec<[i16; 2]> {
    if input.is_empty() || from_rate == 0 || to_rate == 0 {
        return Vec::new();
    }
    let out_len = ((input.len() as u64) * u64::from(to_rate) / u64::from(from_rate)).max(1) as usize;
    let step = f64::from(from_rate) / f64::from(to_rate);
    (0..out_len)
        .map(|i| {
            let pos = i as f64 * step;
            let idx = (pos as usize).min(input.len() - 1);
            let next = (idx + 1).min(input.len() - 1);
            let t = (pos - idx as f64) as f32;
            let lerp = |a: i16, b: i16| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as i16;
            [lerp(input[idx][0], input[next][0]), lerp(input[idx][1], input[next][1])]
        })
        .collect()
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::sif::pad::State;

    #[test]
    fn skip_detector_requires_fresh_press() {
        let input = Arc::new(Input::default());
        input.set(State { buttons: button::START, ..State::default() });
        let inputs = vec![input.clone()];

        let mut skip = SkipDetector::new(&inputs);
        assert!(!skip.triggered(&inputs), "already held before movie started");

        input.set(State::default());
        assert!(!skip.triggered(&inputs), "release does not trigger");

        input.set(State { buttons: button::CROSS, ..State::default() });
        assert!(skip.triggered(&inputs), "fresh press skips");
    }

    #[test]
    fn rgba_packing_preserves_byte_order() {
        let packed = rgba_to_u32(&[0x11, 0x22, 0x33, 0xFF, 0xAA, 0xBB, 0xCC, 0x80]);
        assert_eq!(packed[0].to_le_bytes(), [0x11, 0x22, 0x33, 0xFF]);
        assert_eq!(packed[1].to_le_bytes(), [0xAA, 0xBB, 0xCC, 0x80]);
    }

    #[test]
    fn frame_deadline_matches_30fps() {
        assert_eq!(frame_deadline(0, 30, 1), Duration::ZERO);
        assert_eq!(frame_deadline(30, 30, 1), Duration::from_secs(1));
    }

    #[test]
    fn normalizes_ps2_movie_names() {
        assert_eq!(normalize_movie_name("AGETEC.PSS"), "AGETEC.PSS");
        assert_eq!(normalize_movie_name(r"cdrom0:\EROPEN.PSS;1"), "EROPEN.PSS");
        assert_eq!(normalize_movie_name(r"\MOVIES\TEXT0.PSS;1"), "MOVIES/TEXT0.PSS");
    }
}
