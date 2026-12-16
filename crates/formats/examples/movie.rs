//! Run from the repository root with cargo run --release -p formats --example movie.
//! One checksum warmup and seven timed passes per local movie. Alternate
//! video bursts and PCM reads to exercise both direct and queued delivery.
//! Excludes disk I/O, MPEG decoding, and presentation.
#[path = "../../game/src/fmv/demux.rs"]
mod demux;
use formats::pss::{AudioStream, VideoStream};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    hint::black_box,
    io::Cursor,
    time::Instant,
};
fn main() -> anyhow::Result<()> {
    for name in ["AGETEC", "ERDEMO", "EROPEN", "STAFF", "TEXT0", "TEXT1"] {
        let data: std::sync::Arc<[u8]> = std::fs::read(format!("game/{name}.PSS"))?.into();
        let mut times = Vec::new();
        let mut hash = DefaultHasher::new();
        for run in 0..8 {
            let input = Cursor::new(data.clone());
            let start = Instant::now();
            let (v, a) = demux::split(input);
            let mut video = VideoStream::open(v);
            let mut audio = AudioStream::open(a)?;
            let mut frames = [[0; 2]; 2048];
            let mut count = 0;
            loop {
                for _ in 0..16 {
                    let Some(chunk) = video.next_slice()? else { break };
                    black_box(chunk);
                    if run == 0 {
                        chunk.hash(&mut hash);
                    }
                    count += 1;
                }
                let n = match &mut audio {
                    Some(a) => a.read_frames(&mut frames)?,
                    None => 0,
                };
                black_box(&frames[..n]);
                if run == 0 {
                    frames[..n].hash(&mut hash);
                }
                if n == 0 && count < 16 {
                    break;
                }
                count = 0;
            }
            if run != 0 {
                times.push(start.elapsed().as_secs_f64() * 1000.);
            }
        }
        times.sort_by(f64::total_cmp);
        println!("{name} {:.2} ms {:x}", times[3], hash.finish());
    }
    Ok(())
}
