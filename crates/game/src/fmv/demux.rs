//! Route complete PES packets to the existing stream parsers. Either consumer
//! can advance the shared reader, so decode backpressure cannot block audio.
use std::collections::VecDeque;
use std::io::{self, Read};
use std::sync::{Arc, Mutex};

struct Source {
    reader: Box<dyn Read + Send>,
    pending: [VecDeque<u8>; 2],
    live: [bool; 2],
}

pub(super) struct Track(Arc<Mutex<Source>>, usize);

pub(super) fn split(reader: impl Read + Send + 'static) -> (Track, Track) {
    let src =
        Arc::new(Mutex::new(Source { reader: Box::new(reader), pending: Default::default(), live: [true, true] }));
    (Track(src.clone(), 0), Track(src, 1))
}

impl Drop for Track {
    fn drop(&mut self) {
        if let Ok(mut source) = self.0.lock() {
            source.live[self.1] = false;
            source.pending[self.1].clear();
        }
    }
}

impl Read for Track {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let mut src = self.0.lock().map_err(|_| io::Error::other("movie reader failed"))?;
        while src.pending[self.1].is_empty() {
            if let Some(n) = src.packet(self.1, out)? {
                return Ok(n);
            }
        }
        src.pending[self.1].read(out)
    }
}

impl Source {
    // None means a packet was skipped or queued. Some(0) signals EOF.
    fn packet(&mut self, requested: usize, out: &mut [u8]) -> io::Result<Option<usize>> {
        let mut code = 0xffffffffu32;
        let mut byte = [0];
        loop {
            if self.reader.read(&mut byte)? == 0 {
                return Ok(Some(0));
            }
            code = (code << 8) | u32::from(byte[0]);
            if code >> 8 == 1 {
                break;
            }
        }
        let id = code as u8;
        match id {
            0xb9 => return Ok(Some(0)),
            0xba => {
                let mut header = [0; 10];
                self.reader.read_exact(&mut header[..8])?;
                if header[0] & 0xc0 == 0x40 {
                    self.reader.read_exact(&mut header[8..])?;
                    let stuffing = (header[9] & 7) as usize;
                    self.reader.read_exact(&mut header[..stuffing])?;
                }
            }
            0xbb..=0xef => {
                let mut len = [0; 2];
                self.reader.read_exact(&mut len)?;
                let n = u16::from_be_bytes(len) as usize;
                let track = usize::from(id == 0xbd);
                if (id == 0xbd || id >= 0xe0) && self.live[track] {
                    // Bypass the queue for the active consumer whenever the
                    // complete packet fits. Preserve order for the other track.
                    if track == requested && out.len() >= 6 + n {
                        out[..4].copy_from_slice(&code.to_be_bytes());
                        out[4..6].copy_from_slice(&len);
                        self.reader.read_exact(&mut out[6..6 + n])?;
                        return Ok(Some(6 + n));
                    }
                    let q = &mut self.pending[track];
                    q.extend(code.to_be_bytes());
                    q.extend(len);
                    let start = q.len();
                    q.resize(start + n, 0);
                    self.reader.read_exact(&mut q.make_contiguous()[start..])?;
                } else {
                    io::copy(&mut self.reader.by_ref().take(n as u64), &mut io::sink())?;
                }
            }
            _ => {}
        }
        Ok(None)
    }
}

#[test]
fn interleaved_packets_survive_consumers_reading_at_different_rates() {
    let a = [0, 0, 1, 0xbd, 0, 4, 0, 0, 0, 1];
    let v = [0, 0, 1, 0xe0, 0, 4, 0, 0, 0, 2];
    let (mut video, mut audio) = split(io::Cursor::new([a, v, a, v].concat()));
    let mut bytes = Vec::new();
    video.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, [v, v].concat());
    bytes.clear();
    audio.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, [a, a].concat());
}

#[test]
fn direct_and_buffered_reads_preserve_packet_boundaries() {
    let v = [0, 0, 1, 0xe0, 0, 4, 0, 0, 0, 2];
    let (mut video, _audio) = split(io::Cursor::new([v, v].concat()));
    let mut out = [0; 20];
    assert_eq!(video.read(&mut out).unwrap(), v.len());
    video.read_exact(&mut out[10..13]).unwrap();
    video.read_exact(&mut out[13..]).unwrap();
    assert_eq!(out.as_slice(), [v, v].concat());
}
