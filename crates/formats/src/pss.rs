//! Reader for PlayStation 2 `.PSS` cutscene files (MPEG-2 Program Stream with
//! Sony `SShd`/`SSbd` PCM audio inside `private_stream_1` packets).

use anyhow::{Context, Result, bail, ensure};
use std::io::Read;

const SUBSTREAM_PCM: [u8; 4] = [0xFF, 0xA0, 0x00, 0x00];
const MAX_PROBE_BYTES: usize = 2 * 1024 * 1024;
const READ_CHUNK: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioInfo {
    pub sample_rate: u32,
    pub channels: u32,
    pub interleave: usize,
    pub data_size: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PssInfo {
    pub video: VideoInfo,
    pub audio: Option<AudioInfo>,
}

/// Scans the beginning of a `.PSS` stream for its MPEG-2 video header and
/// optional Sony `SShd`/`SSbd` audio header without reading the whole file.
pub fn probe<R: Read>(reader: R) -> Result<PssInfo> {
    let mut scanner = PesScanner::new(reader.take(MAX_PROBE_BYTES as u64));
    let mut video_es = Vec::new();
    let mut audio_es = Vec::new();
    let mut video = None;
    let mut audio = None;

    while let Some(pkt) = scanner.next_packet()? {
        match pkt.stream_id {
            0xE0..=0xEF if video.is_none() => {
                video_es.extend_from_slice(&scanner.buf[pkt.payload.clone()]);
                if let Some(info) = parse_mpeg2_sequence_header(&video_es)? {
                    video = Some(info);
                }
            }
            0xBD if audio.is_none() && scanner.buf[pkt.payload.clone()].starts_with(&SUBSTREAM_PCM) => {
                audio_es.extend_from_slice(&scanner.buf[pkt.payload][SUBSTREAM_PCM.len()..]);
                if let Some((info, _)) = try_parse_sshd(&audio_es)? {
                    audio = Some(info);
                }
            }
            _ => {}
        }
        if video.is_some() && (audio.is_some() || scanner.bytes_read >= MAX_PROBE_BYTES) {
            break;
        }
        if scanner.bytes_read >= MAX_PROBE_BYTES {
            break;
        }
    }

    ensure!(audio.is_some() || audio_es.is_empty(), "truncated SShd/SSbd audio header");
    let video = video.context("no MPEG-2 video sequence header found in PSS stream")?;
    Ok(PssInfo { video, audio })
}

/// Streaming reader that demuxes MPEG-2 video elementary stream packets
/// (`0xE0..=0xEF`) from a `.PSS` file.
pub struct VideoStream<R: Read> {
    scanner: PesScanner<R>,
}

impl<R: Read> VideoStream<R> {
    pub fn open(reader: R) -> Self {
        Self { scanner: PesScanner::new(reader) }
    }

    /// Returns the next video PES payload chunk, or `Ok(None)` at EOF.
    pub fn next_chunk(&mut self) -> Result<Option<Vec<u8>>> {
        Ok(self.next_slice()?.map(<[u8]>::to_vec))
    }

    /// Borrow the next video payload until the next stream read.
    pub fn next_slice(&mut self) -> Result<Option<&[u8]>> {
        while let Some(pkt) = self.scanner.next_packet()? {
            if matches!(pkt.stream_id, 0xE0..=0xEF) && !pkt.payload.is_empty() {
                return Ok(Some(&self.scanner.buf[pkt.payload]));
            }
        }
        Ok(None)
    }
}

/// Streaming reader that demuxes `SShd`/`SSbd` PCM audio from a `.PSS` file
/// into stereo `[i16; 2]` frames.
pub struct AudioStream<R: Read> {
    scanner: PesScanner<R>,
    info: AudioInfo,
    /// Continuous undecoded audio bytes carried across PES packet boundaries.
    raw: Vec<u8>,
    raw_pos: usize,
    /// Bytes of `SSbd` payload still unread from `raw` + `scanner`.
    remaining: usize,
    eof: bool,
    decoded: Vec<[i16; 2]>,
    decoded_pos: usize,
}

impl<R: Read> AudioStream<R> {
    /// Opens the `SShd`/`SSbd` audio stream in a `.PSS` file, returning
    /// `Ok(None)` if the stream contains no Sony PCM audio track.
    pub fn open(reader: R) -> Result<Option<Self>> {
        let mut scanner = PesScanner::new(reader);
        let mut raw = Vec::new();

        while let Some(pkt) = scanner.next_packet()? {
            if pkt.stream_id == 0xBD && scanner.buf[pkt.payload.clone()].starts_with(&SUBSTREAM_PCM) {
                raw.extend_from_slice(&scanner.buf[pkt.payload][SUBSTREAM_PCM.len()..]);
                if let Some((info, header_end)) = try_parse_sshd(&raw)? {
                    let tail = raw.split_off(header_end);
                    let remaining = info.data_size;
                    return Ok(Some(AudioStream {
                        scanner,
                        info,
                        raw: tail,
                        raw_pos: 0,
                        remaining,
                        eof: false,
                        decoded: Vec::new(),
                        decoded_pos: 0,
                    }));
                }
            }
            if raw.is_empty() && scanner.bytes_read >= MAX_PROBE_BYTES {
                return Ok(None);
            }
        }
        if !raw.is_empty() {
            bail!("truncated SShd/SSbd audio header");
        }
        Ok(None)
    }

    pub fn info(&self) -> &AudioInfo {
        &self.info
    }

    /// Reads up to `out.len()` decoded stereo `[i16; 2]` frames, returning `0` at EOF.
    pub fn read_frames(&mut self, out: &mut [[i16; 2]]) -> Result<usize> {
        let mut written = 0;
        while written < out.len() {
            if self.decoded_pos < self.decoded.len() {
                let avail = self.decoded.len() - self.decoded_pos;
                let take = avail.min(out.len() - written);
                out[written..written + take].copy_from_slice(&self.decoded[self.decoded_pos..self.decoded_pos + take]);
                self.decoded_pos += take;
                written += take;
                continue;
            }
            if !self.decode_next_block()? {
                break;
            }
        }
        Ok(written)
    }

    fn decode_next_block(&mut self) -> Result<bool> {
        self.decoded.clear();
        self.decoded_pos = 0;
        if self.remaining == 0 {
            return Ok(false);
        }

        let block_bytes = self.info.block_bytes(self.remaining)?;
        while self.raw_avail() < block_bytes && !self.eof {
            self.pull_audio_packet()?;
        }
        ensure!(self.raw_avail() >= block_bytes, "truncated SSbd block");
        self.info.decode(&self.raw[self.raw_pos..][..block_bytes], &mut self.decoded);
        self.consume_raw(block_bytes);
        self.remaining -= block_bytes;
        Ok(true)
    }

    fn raw_avail(&self) -> usize {
        self.raw.len() - self.raw_pos
    }

    fn consume_raw(&mut self, n: usize) {
        self.raw_pos += n;
        if self.raw_pos == self.raw.len() {
            self.raw.clear();
            self.raw_pos = 0;
        } else if self.raw_pos >= 8192 {
            self.raw.drain(..self.raw_pos);
            self.raw_pos = 0;
        }
    }

    fn pull_audio_packet(&mut self) -> Result<()> {
        while let Some(pkt) = self.scanner.next_packet()? {
            if pkt.stream_id == 0xBD && self.scanner.buf[pkt.payload.clone()].starts_with(&SUBSTREAM_PCM) {
                self.raw.extend_from_slice(&self.scanner.buf[pkt.payload][SUBSTREAM_PCM.len()..]);
                return Ok(());
            }
        }
        self.eof = true;
        Ok(())
    }
}

impl AudioInfo {
    fn block_bytes(&self, remaining: usize) -> Result<usize> {
        let block =
            if self.channels == 1 { 1024 } else { self.interleave.checked_mul(2).context("PCM block overflow")? };
        Ok(remaining.min(block))
    }

    fn decode(&self, block: &[u8], frames: &mut Vec<[i16; 2]>) {
        let (left, right) = if self.channels == 1 { (block, block) } else { block.split_at(block.len() / 2) };
        frames.clear();
        frames.extend(
            left.as_chunks::<2>()
                .0
                .iter()
                .zip(right.as_chunks::<2>().0)
                .map(|(&l, &r)| [i16::from_le_bytes(l), i16::from_le_bytes(r)]),
        );
    }
}

/// Read once, delivering MPEG video payloads and complete stereo PCM blocks
/// as they become available. Either callback may return an error to stop.
pub fn demux(
    reader: impl Read,
    mut video: impl FnMut(&[u8]) -> Result<()>,
    mut audio: impl FnMut(AudioInfo, &[[i16; 2]]) -> Result<()>,
) -> Result<Option<AudioInfo>> {
    let mut scanner = PesScanner::new(reader);
    let mut pending = Vec::new();
    let mut frames = Vec::new();
    let mut track = None;
    let mut remaining = 0;
    while let Some(pkt) = scanner.next_packet()? {
        if matches!(pkt.stream_id, 0xE0..=0xEF) && !pkt.payload.is_empty() {
            video(&scanner.buf[pkt.payload.clone()])?;
        }
        if pkt.stream_id != 0xBD || !scanner.buf[pkt.payload.clone()].starts_with(&SUBSTREAM_PCM) {
            continue;
        }
        pending.extend_from_slice(&scanner.buf[pkt.payload][SUBSTREAM_PCM.len()..]);
        let mut pos = 0;
        let info = if let Some(info) = track {
            info
        } else {
            let Some((info, end)) = try_parse_sshd(&pending)? else {
                continue;
            };
            pos = end;
            remaining = info.data_size;
            track = Some(info);
            info
        };
        while remaining > 0 {
            let n = info.block_bytes(remaining)?;
            let Some(block) = pending[pos..].get(..n) else {
                break;
            };
            info.decode(block, &mut frames);
            audio(info, &frames)?;
            pos += n;
            remaining -= n;
        }
        if remaining == 0 {
            pending.clear();
        } else {
            pending.drain(..pos);
        }
    }
    ensure!(pending.is_empty() && remaining == 0, "truncated Sony PCM stream");
    Ok(track)
}

fn parse_mpeg2_sequence_header(data: &[u8]) -> Result<Option<VideoInfo>> {
    let Some(pos) = data.windows(4).position(|w| w == [0x00, 0x00, 0x01, 0xB3]) else {
        return Ok(None);
    };
    if data.len() < pos + 8 {
        return Ok(None);
    }
    let b = &data[pos + 4..pos + 8];
    let width = (u32::from(b[0]) << 4) | (u32::from(b[1]) >> 4);
    let height = ((u32::from(b[1]) & 0xF) << 8) | u32::from(b[2]);
    let (fps_num, fps_den) = match b[3] & 0xF {
        1 => (24_000, 1001),
        2 => (24, 1),
        3 => (25, 1),
        4 => (30_000, 1001),
        5 => (30, 1),
        6 => (50, 1),
        7 => (60_000, 1001),
        8 => (60, 1),
        code => bail!("unsupported MPEG-2 frame rate code {code}"),
    };
    if width == 0 || height == 0 {
        bail!("MPEG-2 sequence header has zero dimensions ({width}x{height})");
    }
    Ok(Some(VideoInfo { width, height, fps_num, fps_den }))
}

fn try_parse_sshd(data: &[u8]) -> Result<Option<(AudioInfo, usize)>> {
    if data.len() < 8 {
        return Ok(None);
    }
    if &data[0..4] != b"SShd" {
        bail!("expected SShd audio header, found {:?}", &data[0..4]);
    }
    let header_size = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    if !(16..=1024).contains(&header_size) {
        bail!("invalid SShd header size {header_size}");
    }
    let ssbd_at = 8 + header_size;
    if data.len() < ssbd_at + 8 {
        return Ok(None);
    }
    let format = u32::from_le_bytes(data[8..12].try_into().unwrap());
    if format != 1 {
        bail!("unsupported SShd audio format {format} (only 16-bit PCM supported)");
    }
    let sample_rate = u32::from_le_bytes(data[12..16].try_into().unwrap());
    let channels = u32::from_le_bytes(data[16..20].try_into().unwrap());
    let interleave = u32::from_le_bytes(data[20..24].try_into().unwrap()) as usize;
    if !(1..=192_000).contains(&sample_rate) {
        bail!("SShd audio header has invalid sample rate {sample_rate}");
    }
    if channels != 1 && channels != 2 {
        bail!("unsupported SShd channel count {channels}");
    }
    ensure!(interleave <= 1024 * 1024, "oversized SShd interleave");
    if channels == 2 && (interleave == 0 || !interleave.is_multiple_of(2)) {
        bail!("invalid stereo SShd interleave {interleave}");
    }
    if &data[ssbd_at..ssbd_at + 4] != b"SSbd" {
        bail!("expected SSbd chunk after SShd, found {:?}", &data[ssbd_at..ssbd_at + 4]);
    }
    let data_size = u32::from_le_bytes(data[ssbd_at + 4..ssbd_at + 8].try_into().unwrap()) as usize;
    let frame_bytes = (channels as usize).checked_mul(2).context("PCM frame size overflow")?;
    ensure!(data_size.is_multiple_of(frame_bytes), "partial SSbd frame");
    Ok(Some((AudioInfo { sample_rate, channels, interleave, data_size }, ssbd_at + 8)))
}

// Payload indexes the scanner buffer until the next call to next_packet.
struct PesPacket {
    stream_id: u8,
    payload: std::ops::Range<usize>,
}

struct PesScanner<R: Read> {
    reader: R,
    buf: Vec<u8>,
    end: usize,
    pos: usize,
    eof: bool,
    bytes_read: usize,
}

impl<R: Read> PesScanner<R> {
    fn new(reader: R) -> Self {
        PesScanner { reader, buf: vec![0; READ_CHUNK], end: 0, pos: 0, eof: false, bytes_read: 0 }
    }

    fn next_packet(&mut self) -> Result<Option<PesPacket>> {
        loop {
            let Some(stream_id) = self.find_start_code()? else {
                return Ok(None);
            };
            match stream_id {
                0xB9 => return Ok(None),
                0xBA => {
                    let Some(first) = self.peek_byte()? else {
                        return Ok(None);
                    };
                    if first & 0xC0 == 0x40 {
                        // MPEG-2 pack header: 10 bytes followed by stuffing.
                        if !self.ensure(10)? {
                            return Ok(None);
                        }
                        let stuffing = (self.buf[self.pos + 9] & 0x07) as usize;
                        self.skip(10 + stuffing)?;
                    } else if first & 0xF0 == 0x20 {
                        self.skip(8)?;
                    } else {
                        bail!("invalid MPEG pack header byte 0x{first:02X}");
                    }
                }
                0xBB | 0xBE | 0xBF => {
                    let Some(len) = self.read_u16_be()? else {
                        return Ok(None);
                    };
                    self.skip(usize::from(len))?;
                }
                0xBD | 0xC0..=0xEF => {
                    let Some(len) = self.read_u16_be()? else {
                        return Ok(None);
                    };
                    let len = usize::from(len);
                    if len < 3 {
                        bail!("PES packet 0x{stream_id:02X} too short ({len} bytes)");
                    }
                    if !self.ensure(len)? {
                        return Ok(None);
                    }
                    let hdr_len = usize::from(self.buf[self.pos + 2]);
                    if 3 + hdr_len > len {
                        bail!("PES header length {hdr_len} exceeds packet length {len}");
                    }
                    let pay_start = self.pos + 3 + hdr_len;
                    let pay_end = self.pos + len;
                    let payload = pay_start..pay_end;
                    self.advance(len);
                    return Ok(Some(PesPacket { stream_id, payload }));
                }
                _ => {}
            }
        }
    }

    fn find_start_code(&mut self) -> Result<Option<u8>> {
        loop {
            let slice = &self.buf[self.pos..self.end];
            if slice.len() >= 4 {
                if let Some(off) = slice.windows(3).position(|w| w == [0x00, 0x00, 0x01]) {
                    if off + 4 <= slice.len() {
                        let id = slice[off + 3];
                        self.advance(off + 4);
                        return Ok(Some(id));
                    }
                    self.advance(off);
                } else {
                    self.advance(slice.len() - 2);
                }
            }
            if !self.fill()? {
                return Ok(None);
            }
        }
    }

    fn peek_byte(&mut self) -> Result<Option<u8>> {
        if !self.ensure(1)? {
            return Ok(None);
        }
        Ok(Some(self.buf[self.pos]))
    }

    fn read_u16_be(&mut self) -> Result<Option<u16>> {
        if !self.ensure(2)? {
            return Ok(None);
        }
        let v = u16::from_be_bytes([self.buf[self.pos], self.buf[self.pos + 1]]);
        self.advance(2);
        Ok(Some(v))
    }

    fn skip(&mut self, mut n: usize) -> Result<()> {
        while n > 0 {
            let avail = self.end - self.pos;
            if avail > 0 {
                let take = avail.min(n);
                self.advance(take);
                n -= take;
            } else if !self.fill()? {
                break;
            }
        }
        Ok(())
    }

    fn ensure(&mut self, n: usize) -> Result<bool> {
        while self.end - self.pos < n {
            if !self.fill()? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn advance(&mut self, n: usize) {
        self.pos += n;
    }

    fn fill(&mut self) -> Result<bool> {
        if self.eof {
            return Ok(false);
        }
        // Track readers often return one short PES packet. Reuse initialized
        // storage and expose only bytes actually supplied by the reader.
        if self.pos > 0 {
            self.buf.copy_within(self.pos..self.end, 0);
            self.end -= self.pos;
            self.pos = 0;
        }
        if self.end == self.buf.len() {
            self.buf.resize(self.end + READ_CHUNK, 0);
        }
        let limit = self.buf.len().min(self.end + READ_CHUNK);
        let n = self.reader.read(&mut self.buf[self.end..limit]).context("reading PSS stream")?;
        self.end += n;
        self.bytes_read = self.bytes_read.saturating_add(n);
        if n == 0 {
            self.eof = true;
            return Ok(false);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn pes(stream_id: u8, payload: &[u8]) -> Vec<u8> {
        let len = (3 + payload.len()) as u16;
        let mut out = vec![0x00, 0x00, 0x01, stream_id];
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&[0x80, 0x00, 0x00]);
        out.extend_from_slice(payload);
        out
    }

    fn pack_header() -> Vec<u8> {
        // MPEG-2 pack header with 0 stuffing bytes.
        vec![0x00, 0x00, 0x01, 0xBA, 0x44, 0x00, 0x04, 0x00, 0x04, 0x01, 0x00, 0x00, 0x03, 0xF8]
    }

    fn mpeg2_seq(width: u32, height: u32, fps_code: u8) -> Vec<u8> {
        vec![
            0x00,
            0x00,
            0x01,
            0xB3,
            (width >> 4) as u8,
            (((width & 0xF) << 4) | (height >> 8)) as u8,
            (height & 0xFF) as u8,
            0x10 | (fps_code & 0xF),
        ]
    }

    fn sshd_stream(rate: u32, channels: u32, interleave: u32, pcm: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"SShd");
        out.extend_from_slice(&24u32.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&interleave.to_le_bytes());
        out.extend_from_slice(&u32::MAX.to_le_bytes());
        out.extend_from_slice(&u32::MAX.to_le_bytes());
        out.extend_from_slice(b"SSbd");
        out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        out.extend_from_slice(pcm);
        out
    }

    fn audio_pes(chunk: &[u8]) -> Vec<u8> {
        let mut payload = SUBSTREAM_PCM.to_vec();
        payload.extend_from_slice(chunk);
        pes(0xBD, &payload)
    }

    #[test]
    fn probes_video_and_audio_headers() {
        let mut pss = pack_header();
        pss.extend_from_slice(&pes(0xE0, &mpeg2_seq(640, 448, 5)));
        pss.extend_from_slice(&audio_pes(&sshd_stream(48_000, 2, 512, &[0; 1024])));
        pss.extend_from_slice(&[0x00, 0x00, 0x01, 0xB9]);

        let info = probe(Cursor::new(pss)).unwrap();
        assert_eq!(info.video, VideoInfo { width: 640, height: 448, fps_num: 30, fps_den: 1 });
        assert_eq!(info.audio, Some(AudioInfo { sample_rate: 48_000, channels: 2, interleave: 512, data_size: 1024 }));
    }

    #[test]
    fn audio_stream_deinterleaves_across_odd_length_pes_packets() {
        // Two stereo blocks of interleave = 8 bytes (4 samples per channel per block).
        let mut pcm = Vec::new();
        for block in 0..2i16 {
            for i in 0..4i16 {
                pcm.extend_from_slice(&(block * 10 + i + 1).to_le_bytes());
            }
            for i in 0..4i16 {
                pcm.extend_from_slice(&(-(block * 10 + i + 1)).to_le_bytes());
            }
        }
        let stream = sshd_stream(48_000, 2, 8, &pcm);

        // Split the stream into odd-sized chunks (e.g. 43 bytes then 7 bytes)
        // so 16-bit PCM samples cross PES packet boundaries.
        let mut pss = pack_header();
        pss.extend_from_slice(&audio_pes(&stream[..43]));
        pss.extend_from_slice(&audio_pes(&stream[43..50]));
        pss.extend_from_slice(&audio_pes(&stream[50..]));
        pss.extend_from_slice(&[0x00, 0x00, 0x01, 0xB9]);

        let mut reader = AudioStream::open(Cursor::new(pss)).unwrap().unwrap();
        let mut frames = Vec::new();
        let mut chunk = [[0i16; 2]; 3];
        loop {
            let n = reader.read_frames(&mut chunk).unwrap();
            if n == 0 {
                break;
            }
            frames.extend_from_slice(&chunk[..n]);
        }
        assert_eq!(frames, vec![[1, -1], [2, -2], [3, -3], [4, -4], [11, -11], [12, -12], [13, -13], [14, -14]]);
    }

    #[test]
    fn mono_audio_duplicates_channels() {
        let pcm: Vec<u8> = [100i16, -200, 300].into_iter().flat_map(i16::to_le_bytes).collect();
        let mut pss = pack_header();
        pss.extend_from_slice(&audio_pes(&sshd_stream(48_000, 1, 0, &pcm)));
        let mut reader = AudioStream::open(Cursor::new(pss)).unwrap().unwrap();
        let mut out = [[0i16; 2]; 8];
        let n = reader.read_frames(&mut out).unwrap();
        assert_eq!(n, 3);
        assert_eq!(&out[..3], &[[100, 100], [-200, -200], [300, 300]]);
    }

    #[test]
    fn video_only_stream_has_no_audio() {
        let mut pss = pack_header();
        pss.extend_from_slice(&pes(0xE0, &mpeg2_seq(320, 240, 4)));
        let info = probe(Cursor::new(&pss)).unwrap();
        assert_eq!(info.video, VideoInfo { width: 320, height: 240, fps_num: 30_000, fps_den: 1001 });
        assert_eq!(info.audio, None);
        assert!(AudioStream::open(Cursor::new(&pss)).unwrap().is_none());
    }

    #[test]
    fn malformed_input_returns_error() {
        assert!(probe(Cursor::new(b"not a pss file")).is_err());
        let bad_audio = audio_pes(b"BAD!000000000000");
        assert!(AudioStream::open(Cursor::new(bad_audio)).is_err());
    }

    #[test]
    fn rejects_bad_audio_sizes_and_truncated_headers() {
        for (at, value) in [(4, u32::MAX), (12, u32::MAX), (16, 3), (20, u32::MAX - 1), (20, 1), (36, u32::MAX)] {
            let mut data = sshd_stream(48000, 2, 4, &[0; 8]);
            data[at..at + 4].copy_from_slice(&value.to_le_bytes());
            assert!(AudioStream::open(audio_pes(&data).as_slice()).is_err());
        }
        let mut data = pes(0xe0, &mpeg2_seq(320, 240, 4));
        data.extend(audio_pes(b"SShd"));
        assert!(probe(data.as_slice()).is_err());
    }

    #[test]
    fn demux_preserves_video_around_split_headers_and_samples() {
        let stream = sshd_stream(48000, 2, 4, &[1, 0, 2, 0, 3, 0, 4, 0]);
        let mut data = Vec::new();
        for (i, chunk) in stream.chunks(7).enumerate() {
            data.extend(pes(0xe0, &[i as u8]));
            data.extend(audio_pes(chunk));
        }
        data.extend(pes(0xe0, &[7]));
        let mut video = Vec::new();
        let mut audio = Vec::new();
        let info = demux(
            data.as_slice(),
            |v| {
                video.extend_from_slice(v);
                Ok(())
            },
            |_, a| {
                audio.extend_from_slice(a);
                Ok(())
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(info.sample_rate, 48000);
        assert_eq!(video, [0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(audio, [[1, 3], [2, 4]]);
        assert!(demux(audio_pes(&stream[..45]).as_slice(), |_| Ok(()), |_, _| Ok(())).is_err());
    }

    #[test]
    fn borrowed_video_survives_short_reads_growth_and_truncated_tail() {
        struct Short(std::io::Cursor<Vec<u8>>);
        impl Read for Short {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                let n = out.len().min(7);
                self.0.read(&mut out[..n])
            }
        }
        let large = vec![42; 50000];
        let mut data = pes(0xe0, &large);
        data.extend(pes(0xe0, &[7]));
        data.extend([0, 0, 1, 0xe0, 0, 9, 0]);
        let mut video = VideoStream::open(Short(std::io::Cursor::new(data)));
        assert_eq!(video.next_slice().unwrap().unwrap(), large);
        assert_eq!(video.next_chunk().unwrap().unwrap(), [7]);
        assert!(video.next_slice().unwrap().is_none());
    }
}
