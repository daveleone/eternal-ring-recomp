//! Cutscene playback: decodes MPEG-2 video from `.PSS` files via `ffmpeg` when
//! available or the built-in pure-Rust `oxideav-mpeg12video` decoder otherwise,
//! and streams the container's `SShd`/`SSbd` PCM audio through [`AudioBuffer`].

use crate::window::FrameSender;
use anyhow::{Context, Result, anyhow};
use formats::pss::{self, AudioStream, VideoStream};
use oxideav_mpeg12video::frame_assembly::{FrameBuffer, chroma_shift};
use oxideav_mpeg12video::video_sequence::SequenceDecoder;
use runtime::audio::buffer::{AudioBuffer, INPUT_RATE};
use runtime::gs::Frame;
use runtime::sif::pad::{Input, button};
use std::fs::File;
use std::io::{BufReader, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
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

    let mut decoder = if std::env::var_os("ER_FMV_BUILTIN").is_some() {
        VideoDecoder::Builtin(Box::new(BuiltinMpeg2Decoder::open(&path)?))
    } else {
        match FfmpegDecoder::open(&path, video.width, video.height)? {
            Some(ff) => VideoDecoder::Ffmpeg(ff),
            None => VideoDecoder::Builtin(Box::new(BuiltinMpeg2Decoder::open(&path)?)),
        }
    };

    if let Some(buf) = audio {
        buf.clear();
    }
    eprintln!(
        "[fmv] playing {name} ({}x{} @ {:.2} fps{}, {})",
        video.width,
        video.height,
        f64::from(video.fps_num) / f64::from(video.fps_den),
        match info.audio {
            Some(a) => format!(", {} Hz {} ch", a.sample_rate, a.channels),
            None => String::new(),
        },
        decoder.kind_name()
    );

    let mut audio_feeder = audio_stream.take().map(AudioFeeder::new);
    let mut skip = SkipDetector::new(inputs);

    // Decode frames on a worker thread into a small bounded queue (~267 ms
    // ahead at 30 fps) so complex MPEG-2 frames never stall audio pumping or
    // skip polling on the playback thread.
    let stop_decode = Arc::new(AtomicBool::new(false));
    let stop_worker = Arc::clone(&stop_decode);
    let (frame_tx, frame_rx) = mpsc::sync_channel::<Result<Frame>>(8);
    let decode_thread = std::thread::spawn(move || {
        while !stop_worker.load(Ordering::Relaxed) {
            match decoder.next_frame() {
                Ok(Some(frame)) => {
                    if frame_tx.send(Ok(frame)).is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = frame_tx.send(Err(e));
                    break;
                }
            }
        }
    });

    let result = (|| -> Result<()> {
        // Wait for the first frame before starting the A/V clock so audio and
        // video launch in sync regardless of decoder startup time.
        let Some(first_frame) = recv_frame_cancellable::<BufReader<File>>(&frame_rx, None, None, &mut skip, inputs)?
        else {
            return Ok(());
        };

        let started = Instant::now();
        if let (Some(feeder), Some(buf)) = (&mut audio_feeder, audio) {
            feeder.pump(Duration::ZERO, buf)?;
        }
        frames.present(first_frame);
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
            let Some(frame) =
                recv_frame_cancellable(&frame_rx, Some((started, &mut audio_feeder)), audio, &mut skip, inputs)?
            else {
                // Distinguish skip from EOF.
                if held_buttons(inputs) & SKIP_BUTTONS != 0 {
                    skipped = true;
                }
                break;
            };

            let target = frame_deadline(frame_index, video.fps_num, video.fps_den);
            if !wait_until(started, target, &mut audio_feeder, audio, &mut skip, inputs)? {
                skipped = true;
                break;
            }

            frames.present(frame);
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
    })();

    stop_decode.store(true, Ordering::Relaxed);
    drop(frame_rx);
    let _ = decode_thread.join();
    result
}

fn recv_frame_cancellable<R: Read>(
    rx: &mpsc::Receiver<Result<Frame>>,
    mut clock_and_feeder: Option<(Instant, &mut Option<AudioFeeder<R>>)>,
    audio: Option<&AudioBuffer>,
    skip: &mut SkipDetector,
    inputs: &[Arc<Input>],
) -> Result<Option<Frame>> {
    loop {
        if let (Some((started, feeder)), Some(buf)) = (clock_and_feeder.as_mut(), audio)
            && let Some(f) = feeder.as_mut()
        {
            f.pump(started.elapsed(), buf)?;
        }
        if skip.triggered(inputs) {
            return Ok(None);
        }
        match rx.recv_timeout(POLL_STEP) {
            Ok(Ok(frame)) => return Ok(Some(frame)),
            Ok(Err(e)) => return Err(e),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

enum VideoDecoder {
    Builtin(Box<BuiltinMpeg2Decoder>),
    Ffmpeg(FfmpegDecoder),
}

impl VideoDecoder {
    fn kind_name(&self) -> &'static str {
        match self {
            VideoDecoder::Builtin(_) => "built-in mpeg2",
            VideoDecoder::Ffmpeg(_) => "ffmpeg",
        }
    }

    fn next_frame(&mut self) -> Result<Option<Frame>> {
        match self {
            VideoDecoder::Builtin(d) => d.next_frame(),
            VideoDecoder::Ffmpeg(d) => d.next_frame(),
        }
    }
}

struct BuiltinMpeg2Decoder {
    stream: VideoStream<BufReader<File>>,
    decoder: SequenceDecoder,
    finished: bool,
}

impl BuiltinMpeg2Decoder {
    fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        Ok(Self {
            stream: VideoStream::open(BufReader::with_capacity(64 * 1024, file)),
            decoder: SequenceDecoder::with_concealment(),
            finished: false,
        })
    }

    fn next_frame(&mut self) -> Result<Option<Frame>> {
        loop {
            if let Some(decoded) = self.decoder.next_frame().map_err(|e| anyhow!("mpeg2 decode: {e:?}"))? {
                return Ok(Some(frame_buffer_to_frame(&decoded.frame)));
            }
            if self.finished {
                return Ok(None);
            }
            match self.stream.next_chunk()? {
                Some(chunk) => self.decoder.push(&chunk),
                None => {
                    self.decoder.finish();
                    self.finished = true;
                }
            }
        }
    }
}

/// Converts a planar BT.601 limited-range YCbCr [`FrameBuffer`] into a packed
/// `0xFF_BB_GG_RR` [`Frame`] matching `rgba_to_u32`.
fn frame_buffer_to_frame(fb: &FrameBuffer) -> Frame {
    let w = fb.width;
    let h = fb.height;
    let y_stride = fb.y.width();
    let cb_stride = fb.cb.width();
    let cr_stride = fb.cr.width();
    let y_samples = fb.y.samples();
    let cb_samples = fb.cb.samples();
    let cr_samples = fb.cr.samples();
    let (sx, sy) = chroma_shift(fb.chroma_format);

    let mut pixels = vec![0u32; w * h];
    for row in 0..h {
        let y_row = &y_samples[row * y_stride..row * y_stride + w];
        let c_row = row >> sy;
        let cb_row = &cb_samples[c_row * cb_stride..];
        let cr_row = &cr_samples[c_row * cr_stride..];
        let dst = &mut pixels[row * w..(row + 1) * w];
        for col in 0..w {
            let y = i32::from(y_row[col]) - 16;
            let cx = col >> sx;
            let cb = i32::from(cb_row[cx]) - 128;
            let cr = i32::from(cr_row[cx]) - 128;

            // BT.601 studio-swing (16..235 luma, 16..240 chroma) -> 0..255 RGB.
            let c = 298 * y + 128;
            let r = ((c + 409 * cr) >> 8).clamp(0, 255) as u32;
            let g = ((c - 100 * cb - 208 * cr) >> 8).clamp(0, 255) as u32;
            let b = ((c + 516 * cb) >> 8).clamp(0, 255) as u32;
            dst[col] = r | (g << 8) | (b << 16) | 0xFF00_0000;
        }
    }
    Frame { width: w as u32, height: h as u32, pixels }
}

struct FfmpegDecoder {
    _guard: ChildGuard,
    stdout: std::process::ChildStdout,
    width: u32,
    height: u32,
    raw: Vec<u8>,
}

impl FfmpegDecoder {
    fn open(path: &Path, width: u32, height: u32) -> Result<Option<Self>> {
        let mut cmd = Command::new(crate::paths::ffmpeg());
        cmd.args(["-hide_banner", "-v", "error", "-i"])
            .arg(path)
            .args(["-f", "rawvideo", "-pix_fmt", "rgba", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).context("spawning ffmpeg"),
        };
        let mut guard = ChildGuard(child);
        let stdout = guard.0.stdout.take().context("ffmpeg stdout missing")?;
        let raw = vec![0u8; width as usize * height as usize * 4];
        Ok(Some(Self { _guard: guard, stdout, width, height, raw }))
    }

    fn next_frame(&mut self) -> Result<Option<Frame>> {
        if !read_frame(&mut self.stdout, &mut self.raw)? {
            return Ok(None);
        }
        Ok(Some(Frame { width: self.width, height: self.height, pixels: rgba_to_u32(&self.raw) }))
    }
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

    #[test]
    fn bt601_conversion_maps_black_and_white() {
        use oxideav_mpeg12video::sequence_extension::ChromaFormat;
        let mut fb = FrameBuffer::new(2, 2, ChromaFormat::Yuv420);
        fb.y.put_sample(0, 0, 16);
        fb.y.put_sample(1, 0, 235);
        fb.cb.put_sample(0, 0, 128);
        fb.cr.put_sample(0, 0, 128);
        let frame = frame_buffer_to_frame(&fb);
        assert_eq!(frame.pixels[0].to_le_bytes(), [0, 0, 0, 255]);
        assert_eq!(frame.pixels[1].to_le_bytes(), [255, 255, 255, 255]);
    }

    #[test]
    #[ignore = "requires local game/ PSS files"]
    fn decodes_real_pss_movies_in_process() {
        let game_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../game");
        for name in ["AGETEC.PSS", "EROPEN.PSS", "ERDEMO.PSS", "STAFF.PSS", "TEXT0.PSS", "TEXT1.PSS"] {
            let path = resolve_movie_path(&game_dir, name).expect(name);
            let mut dec = BuiltinMpeg2Decoder::open(&path).unwrap();
            let t0 = Instant::now();
            let mut count = 0usize;
            let mut non_black = 0usize;
            let mut sample_frame = None;
            while let Some(frame) = dec.next_frame().unwrap() {
                assert_eq!((frame.width, frame.height), (640, 448));
                if frame.pixels.iter().any(|&p| (p & 0x00FF_FFFF) != 0) {
                    non_black += 1;
                    if sample_frame.is_none() && count >= 45 {
                        sample_frame = Some((count, frame));
                    }
                }
                count += 1;
                if count >= 75 {
                    break;
                }
            }
            let secs = t0.elapsed().as_secs_f64();
            eprintln!(
                "{name}: decoded {count} frames ({non_black} non-black) in {secs:.2}s ({:.1} fps), concealed={} skipped={}",
                count as f64 / secs,
                dec.decoder.concealed(),
                dec.decoder.skipped()
            );
            assert!(count >= 60, "{name}: too few frames decoded ({count})");
            if !name.starts_with("TEXT") {
                assert!(non_black > 0, "{name}: all frames black");
            }

            // Compare one non-black frame against ffmpeg when available to verify color/pixel accuracy.
            if name == "AGETEC.PSS"
                && let Some((idx, frame)) = sample_frame
                && let Ok(Some(mut ff)) = FfmpegDecoder::open(&path, 640, 448)
            {
                let mut ff_frame = None;
                for i in 0..=idx {
                    ff_frame = ff.next_frame().unwrap();
                    if i == idx {
                        break;
                    }
                }
                let ff_frame = ff_frame.expect("ffmpeg frame");
                let mut total_diff = 0u64;
                for (&a, &b) in frame.pixels.iter().zip(&ff_frame.pixels) {
                    let ab = a.to_le_bytes();
                    let bb = b.to_le_bytes();
                    for c in 0..3 {
                        total_diff += u64::from(ab[c].abs_diff(bb[c]));
                    }
                }
                let mae = total_diff as f64 / (frame.pixels.len() as f64 * 3.0);
                eprintln!("{name} frame #{idx} MAE vs ffmpeg: {mae:.2} / 255");
                assert!(mae < 8.0, "{name} frame #{idx} diverged from ffmpeg (MAE={mae:.2})");
            }
        }
    }
}
