//! Texture dumping and HD replacement packs for the hardware GS.
//!
//! Every decoded texture gets a content hash over its size and RGBA texels
//! (after CLUT/TEXA expansion), so the same image hashes the same wherever it
//! sits in VRAM, on every run and machine. Dumps are `<hash>_<w>x<h>.png`;
//! a replacement is any `<hash>.png` or `<hash>_*.png` under the texture
//! directory (subfolders included, `dump/` skipped) whose size is a whole
//! multiple of the original's.
//!
//! PNG alpha is the PS2's doubled: 255 in a PNG is the GS's fully opaque 0x80.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};

/// Largest replacement scale per axis.
pub const MAX_HD_SCALE: u32 = 16;
/// Largest replacement side, wgpu's default 2D texture limit.
pub const MAX_HD_SIZE: u32 = 8192;
/// Decoded replacements kept in memory before LRU eviction kicks in.
const MAX_CACHED_BYTES: usize = 1 << 30;
/// PNG `tEXt` key marking raw unscaled PS2 alpha (`0..=255`) for textures using alpha > 0x80.
const RAW_ALPHA_TEXT_KEY: &str = "er-alpha";
const RAW_ALPHA_TEXT_VAL: &str = "raw";

/// Where to look for replacements and where to dump.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TexturePackConfig {
    /// Folder scanned (recursively) for `<hash>*.png` replacements.
    pub replace_dir: PathBuf,
    /// Whether replacements are used.
    pub replace: bool,
    /// Folder each newly seen texture is written to, if dumping.
    pub dump_dir: Option<PathBuf>,
}

/// A decoded replacement in the GS's texel layout (alpha 0..=0x80).
#[derive(Debug, PartialEq, Eq)]
pub struct HdImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl HdImage {
    /// Per-axis scale over a `w`x`h` original, if the size is a whole multiple.
    pub fn scale_for(&self, w: u32, h: u32) -> Option<(u32, u32)> {
        if w == 0 || h == 0 || !self.width.is_multiple_of(w) || !self.height.is_multiple_of(h) {
            return None;
        }
        let (sx, sy) = (self.width / w, self.height / h);
        let ok = (1..=MAX_HD_SCALE).contains(&sx)
            && (1..=MAX_HD_SCALE).contains(&sy)
            && self.width <= MAX_HD_SIZE
            && self.height <= MAX_HD_SIZE;
        ok.then_some((sx, sy))
    }
}

/// A 64-bit hash of a decoded `width`x`height` RGBA texture, stable across
/// runs, machines and VRAM placement (an xxHash64-style word loop).
pub fn content_hash(width: u32, height: u32, rgba: &[u8]) -> u64 {
    const P1: u64 = 0x9E37_79B1_85EB_CA87;
    const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
    const P3: u64 = 0x1656_67B1_9E37_79F9;
    let round = |acc: u64, v: u64| acc.wrapping_add(v.wrapping_mul(P2)).rotate_left(31).wrapping_mul(P1);
    let mut h = round(P3, (u64::from(width) << 32) | u64::from(height));
    let (words, rest) = rgba.as_chunks::<8>();
    for w in words {
        h = round(h, u64::from_le_bytes(*w));
    }
    if !rest.is_empty() {
        let mut tail = [0u8; 8];
        tail[..rest.len()].copy_from_slice(rest);
        h = round(h, u64::from_le_bytes(tail));
    }
    h ^= rgba.len() as u64;
    // Final avalanche (MurmurHash3 fmix64).
    h ^= h >> 33;
    h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    h ^= h >> 33;
    h = h.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    h ^ (h >> 33)
}

/// `<hash>_<w>x<h>.png`, the dump file name.
pub fn dump_name(hash: u64, w: u32, h: u32) -> String {
    format!("{hash:016x}_{w}x{h}.png")
}

/// The hash a replacement file is for: `<16 hex digits>.png` or
/// `<16 hex digits>_<anything>.png`.
pub fn parse_name(file_name: &str) -> Option<u64> {
    let stem = file_name.strip_suffix(".png").or_else(|| file_name.strip_suffix(".PNG"))?;
    let (hex, rest) = stem.split_at_checked(16)?;
    if !(rest.is_empty() || rest.starts_with('_')) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(hex, 16).ok()
}

/// Every replacement under `dir`, by hash. Subfolders are visited in name
/// order and the first file for a hash wins; `dump/` folders are skipped.
pub fn scan(dir: &Path) -> HashMap<u64, PathBuf> {
    let mut found = HashMap::new();
    scan_into(dir, &mut found);
    found
}

fn scan_into(dir: &Path, found: &mut HashMap<u64, PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = read.filter_map(Result::ok).collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if !name.eq_ignore_ascii_case("dump") {
                scan_into(&path, found);
            }
        } else if let Some(hash) = parse_name(&name) {
            found.entry(hash).or_insert(path);
        }
    }
}

/// Decode a PNG to RGBA with PS2 alpha.
pub fn load_png(path: &Path) -> Result<HdImage, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let raw_alpha = reader
        .info()
        .uncompressed_latin1_text
        .iter()
        .any(|t| t.keyword == RAW_ALPHA_TEXT_KEY && t.text == RAW_ALPHA_TEXT_VAL);
    let mut buf = vec![0; reader.output_buffer_size().ok_or("image too large")?];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let (width, height) = (info.width, info.height);
    let px = (width * height) as usize;
    let mut rgba = Vec::with_capacity(px * 4);
    let src = &buf[..info.buffer_size()];
    match info.color_type {
        png::ColorType::Rgba => rgba.extend_from_slice(src),
        png::ColorType::Rgb => {
            src.as_chunks::<3>().0.iter().for_each(|p| rgba.extend_from_slice(&[p[0], p[1], p[2], 255]))
        }
        png::ColorType::GrayscaleAlpha => {
            src.as_chunks::<2>().0.iter().for_each(|p| rgba.extend_from_slice(&[p[0], p[0], p[0], p[1]]))
        }
        png::ColorType::Grayscale => src.iter().for_each(|&g| rgba.extend_from_slice(&[g, g, g, 255])),
        png::ColorType::Indexed => return Err("unexpanded palette".into()),
    }
    if rgba.len() != px * 4 {
        return Err("unexpected pixel data size".into());
    }
    if !raw_alpha {
        for p in rgba.as_chunks_mut::<4>().0 {
            p[3] = png_to_ps2_alpha(p[3]);
        }
    }
    Ok(HdImage { width, height, rgba })
}

/// Encode RGBA with PS2 alpha as a PNG.
///
/// Textures whose alpha stays within the normal GS `0..=0x80` range are scaled
/// to `0..=255` so opaque pixels look opaque in image editors. Textures that
/// use alpha values above `0x80` (e.g. `AREF = 255` cutouts) are written with
/// raw `0..=255` alpha and tagged with an `er-alpha=raw` PNG text chunk so
/// dumping and re-importing round-trips without losing high alpha values.
pub fn encode_png(w: u32, h: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let has_high_alpha = rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0x80);
    let mut px = rgba.to_vec();
    if !has_high_alpha {
        for p in px.as_chunks_mut::<4>().0 {
            p[3] = ps2_to_png_alpha(p[3]);
        }
    }
    let mut encoder = png::Encoder::new(&mut out, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    if has_high_alpha {
        encoder
            .add_text_chunk(RAW_ALPHA_TEXT_KEY.to_string(), RAW_ALPHA_TEXT_VAL.to_string())
            .map_err(|e| e.to_string())?;
    }
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&px).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

fn ps2_to_png_alpha(a: u8) -> u8 {
    (u16::from(a) * 2).min(255) as u8
}

fn png_to_ps2_alpha(a: u8) -> u8 {
    a.div_ceil(2)
}

struct Dumper {
    seen: HashSet<u64>,
    tx: SyncSender<(PathBuf, u32, u32, Vec<u8>)>,
}

impl Dumper {
    /// Writes PNGs on a background thread so gameplay never waits on disk.
    fn new(dir: PathBuf) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel::<(PathBuf, u32, u32, Vec<u8>)>(256);
        std::thread::Builder::new()
            .name("texture-dump".into())
            .spawn(move || {
                if let Err(e) = std::fs::create_dir_all(&dir) {
                    eprintln!("[textures] cannot create {}: {e}", dir.display());
                    return;
                }
                for (path, w, h, rgba) in rx {
                    if path.exists() {
                        continue;
                    }
                    let written =
                        encode_png(w, h, &rgba).and_then(|png| std::fs::write(&path, png).map_err(|e| e.to_string()));
                    if let Err(e) = written {
                        eprintln!("[textures] dumping {}: {e}", path.display());
                    }
                }
            })
            .expect("spawning the texture dump thread");
        Dumper { seen: HashSet::new(), tx }
    }
}

struct LoaderJob {
    generation: u64,
    hash: u64,
    w: u32,
    h: u32,
    path: PathBuf,
}

struct LoaderResult {
    generation: u64,
    hash: u64,
    image: Option<Arc<HdImage>>,
}

struct Loader {
    tx: SyncSender<LoaderJob>,
    rx: Receiver<LoaderResult>,
    in_flight: HashSet<u64>,
}

impl Loader {
    fn new() -> Self {
        let (job_tx, job_rx) = std::sync::mpsc::sync_channel::<LoaderJob>(256);
        let (res_tx, res_rx) = std::sync::mpsc::channel::<LoaderResult>();
        std::thread::Builder::new()
            .name("texture-load".into())
            .spawn(move || {
                for job in job_rx {
                    let image = decode_replacement(&job.path, job.w, job.h);
                    if res_tx.send(LoaderResult { generation: job.generation, hash: job.hash, image }).is_err() {
                        break;
                    }
                }
            })
            .expect("spawning the texture load thread");
        Loader { tx: job_tx, rx: res_rx, in_flight: HashSet::new() }
    }
}

fn decode_replacement(path: &Path, w: u32, h: u32) -> Option<Arc<HdImage>> {
    match load_png(path) {
        Ok(img) if img.scale_for(w, h).is_some() => Some(Arc::new(img)),
        Ok(img) => {
            eprintln!(
                "[textures] {}: {}x{} is not a whole multiple (up to {MAX_HD_SCALE}x) of {w}x{h}; ignored",
                path.display(),
                img.width,
                img.height
            );
            None
        }
        Err(e) => {
            eprintln!("[textures] {}: {e}", path.display());
            None
        }
    }
}

struct CacheEntry {
    image: Option<Arc<HdImage>>,
    last_used: u64,
}

/// Non-blocking replacement lookup state for the hardware GS thread.
pub enum LookupState {
    /// Decoded replacement is ready in memory.
    Ready(Arc<HdImage>),
    /// Replacement exists on disk and is currently decoding on the background thread.
    Pending,
    /// No usable replacement for this texture.
    None,
}

/// The hardware GS's view of the texture directories.
pub struct TexturePacks {
    config: TexturePackConfig,
    index: HashMap<u64, PathBuf>,
    loaded: HashMap<u64, CacheEntry>,
    loaded_bytes: usize,
    max_cached_bytes: usize,
    access_clock: u64,
    generation: u64,
    loader: Option<Loader>,
    dumper: Option<(PathBuf, Dumper)>,
}

impl TexturePacks {
    pub fn new(config: TexturePackConfig) -> Self {
        let dumper = config.dump_dir.clone().map(|dir| (dir.clone(), Dumper::new(dir)));
        let mut packs = TexturePacks {
            config,
            index: HashMap::new(),
            loaded: HashMap::new(),
            loaded_bytes: 0,
            max_cached_bytes: MAX_CACHED_BYTES,
            access_clock: 0,
            generation: 0,
            loader: None,
            dumper,
        };
        packs.rescan();
        if let Some((dir, _)) = &packs.dumper {
            eprintln!("[textures] dumping new textures to {}", dir.display());
        }
        packs
    }

    /// Re-reads the replacement folder (when replacements are on).
    pub fn rescan(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.loaded.clear();
        self.loaded_bytes = 0;
        if let Some(loader) = &mut self.loader {
            loader.in_flight.clear();
            while loader.rx.try_recv().is_ok() {}
        }
        self.index = if self.config.replace { scan(&self.config.replace_dir) } else { HashMap::new() };
        if !self.index.is_empty() {
            eprintln!("[textures] {} replacements in {}", self.index.len(), self.config.replace_dir.display());
        }
    }

    pub fn replacing(&self) -> bool {
        self.config.replace
    }

    /// Turns replacements on (rescanning the folder) or off.
    pub fn set_replace(&mut self, on: bool) {
        if self.config.replace != on {
            self.config.replace = on;
            self.rescan();
        }
    }

    /// Whether decoded textures need hashing at all.
    pub fn active(&self) -> bool {
        !self.index.is_empty() || self.dumper.is_some()
    }

    /// Drains any replacements finished by the background loader thread into
    /// the LRU cache. Returns `true` if at least one new replacement arrived.
    pub fn poll_loaded(&mut self) -> bool {
        let Some(loader) = &mut self.loader else { return false };
        let mut completed = Vec::new();
        while let Ok(res) = loader.rx.try_recv() {
            if res.generation == self.generation {
                loader.in_flight.remove(&res.hash);
                completed.push((res.hash, res.image));
            }
        }
        let mut arrived = false;
        for (hash, image) in completed {
            if image.is_some() {
                arrived = true;
            }
            self.insert_loaded(hash, image);
        }
        arrived
    }

    /// Blocks until all in-flight background texture decodes finish and are
    /// inserted into the LRU cache. Returns `true` if any replacement arrived.
    #[cfg(test)]
    pub fn wait_idle(&mut self) -> bool {
        let mut arrived = self.poll_loaded();
        loop {
            let pending = self.loader.as_ref().is_some_and(|l| !l.in_flight.is_empty());
            if !pending {
                break;
            }
            let res = self.loader.as_ref().unwrap().rx.recv();
            match res {
                Ok(res) => {
                    if res.generation == self.generation {
                        if let Some(loader) = &mut self.loader {
                            loader.in_flight.remove(&res.hash);
                        }
                        if res.image.is_some() {
                            arrived = true;
                        }
                        self.insert_loaded(res.hash, res.image);
                    }
                }
                Err(_) => break,
            }
        }
        arrived
    }

    fn maybe_dump(&mut self, hash: u64, w: u32, h: u32, rgba: &[u8]) {
        if let Some((dir, dumper)) = &mut self.dumper
            && dumper.seen.insert(hash)
        {
            let job = (dir.join(dump_name(hash, w, h)), w, h, rgba.to_vec());
            if let Err(TrySendError::Full(_)) = dumper.tx.try_send(job) {
                dumper.seen.remove(&hash); // try again next time it is decoded
            }
        }
    }

    /// Hashes a freshly decoded texture, queues it for dumping, and returns
    /// its replacement synchronously if there is a usable one.
    pub fn process(&mut self, w: u32, h: u32, rgba: &[u8]) -> Option<Arc<HdImage>> {
        if !self.active() {
            return None;
        }
        self.poll_loaded();
        let hash = content_hash(w, h, rgba);
        self.maybe_dump(hash, w, h, rgba);
        self.lookup_sync(hash, w, h)
    }

    /// Non-blocking replacement lookup for the hardware GS thread: never stalls
    /// gameplay on PNG disk decoding. Uncached replacements are decoded on a
    /// background thread and reported as [`LookupState::Pending`] until ready.
    pub fn process_nonblocking(&mut self, w: u32, h: u32, rgba: &[u8]) -> LookupState {
        if !self.active() {
            return LookupState::None;
        }
        self.poll_loaded();
        let hash = content_hash(w, h, rgba);
        self.maybe_dump(hash, w, h, rgba);
        if let Some(hit) = self.get_loaded(hash) {
            return match hit {
                Some(img) => LookupState::Ready(img),
                None => LookupState::None,
            };
        }
        let Some(path) = self.index.get(&hash).cloned() else {
            return LookupState::None;
        };
        let loader = self.loader.get_or_insert_with(Loader::new);
        if loader.in_flight.contains(&hash) {
            return LookupState::Pending;
        }
        let job = LoaderJob { generation: self.generation, hash, w, h, path };
        match loader.tx.try_send(job) {
            Ok(()) => {
                loader.in_flight.insert(hash);
                LookupState::Pending
            }
            Err(TrySendError::Full(_)) => LookupState::Pending,
            Err(TrySendError::Disconnected(_)) => LookupState::None,
        }
    }

    fn get_loaded(&mut self, hash: u64) -> Option<Option<Arc<HdImage>>> {
        let entry = self.loaded.get_mut(&hash)?;
        self.access_clock += 1;
        entry.last_used = self.access_clock;
        Some(entry.image.clone())
    }

    fn insert_loaded(&mut self, hash: u64, image: Option<Arc<HdImage>>) {
        if let Some(old) = self.loaded.remove(&hash)
            && let Some(old_img) = old.image
        {
            self.loaded_bytes = self.loaded_bytes.saturating_sub(old_img.rgba.len());
        }
        if let Some(img) = &image {
            let need = img.rgba.len();
            while self.loaded_bytes.saturating_add(need) > self.max_cached_bytes {
                let oldest = self
                    .loaded
                    .iter()
                    .filter(|(_, e)| e.image.is_some())
                    .min_by_key(|(_, e)| e.last_used)
                    .map(|(&k, _)| k);
                let Some(evict_key) = oldest else { break };
                if let Some(evicted) = self.loaded.remove(&evict_key)
                    && let Some(evicted_img) = evicted.image
                {
                    self.loaded_bytes = self.loaded_bytes.saturating_sub(evicted_img.rgba.len());
                }
            }
            self.loaded_bytes += need;
        }
        self.access_clock += 1;
        self.loaded.insert(hash, CacheEntry { image, last_used: self.access_clock });
    }

    fn lookup_sync(&mut self, hash: u64, w: u32, h: u32) -> Option<Arc<HdImage>> {
        if let Some(hit) = self.get_loaded(hash) {
            return hit;
        }
        let path = self.index.get(&hash)?.clone();
        let image = decode_replacement(&path, w, h);
        self.insert_loaded(hash, image.clone());
        image
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("er-texpack-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn checker(w: u32, h: u32) -> Vec<u8> {
        (0..w * h)
            .flat_map(|i| [(i * 7) as u8, (i * 13) as u8, (i * 29) as u8, if i % 3 == 0 { 0x80 } else { 0x40 }])
            .collect()
    }

    #[test]
    fn content_hash_is_stable_and_sensitive_to_pixels_and_size() {
        let px = checker(8, 4);
        let h = content_hash(8, 4, &px);
        // Pinned so dumps and packs keep matching across versions.
        assert_eq!(h, 0xfce6_5f2e_8d63_0a9a, "hash changed: {h:016x}; this breaks existing texture packs");
        assert_ne!(h, content_hash(4, 8, &px));
        let mut other = px.clone();
        other[17] ^= 1;
        assert_ne!(h, content_hash(8, 4, &other));
        assert_ne!(content_hash(1, 1, &[0, 0, 0, 0]), content_hash(1, 1, &[0, 0, 0, 1]));
    }

    #[test]
    fn replacement_names_parse_and_dump_names_round_trip() {
        assert_eq!(parse_name("0123456789abcdef.png"), Some(0x0123_4567_89ab_cdef));
        assert_eq!(parse_name("0123456789ABCDEF_64x32.png"), Some(0x0123_4567_89ab_cdef));
        assert_eq!(parse_name("0123456789abcdef_hd_water.PNG"), Some(0x0123_4567_89ab_cdef));
        assert_eq!(parse_name("0123456789abcdef0.png"), None);
        assert_eq!(parse_name("0123456789abcdeg.png"), None);
        assert_eq!(parse_name("0123456789abcdef.jpg"), None);
        assert_eq!(parse_name("short.png"), None);
        assert_eq!(parse_name(&dump_name(42, 64, 32)), Some(42));
        assert_eq!(dump_name(42, 64, 32), "000000000000002a_64x32.png");
    }

    #[test]
    fn hd_scale_needs_whole_multiples() {
        let img = HdImage { width: 256, height: 64, rgba: Vec::new() };
        assert_eq!(img.scale_for(64, 32), Some((4, 2)));
        assert_eq!(img.scale_for(256, 64), Some((1, 1)));
        assert_eq!(img.scale_for(48, 32), None);
        assert_eq!(img.scale_for(8, 32), None, "32x is past MAX_HD_SCALE");
        assert_eq!(img.scale_for(0, 32), None);
    }

    #[test]
    fn png_round_trip_keeps_ps2_alpha() {
        let px = checker(4, 4);
        let dir = temp_dir("png");
        let path = dir.join("t.png");
        std::fs::write(&path, encode_png(4, 4, &px).unwrap()).unwrap();
        let img = load_png(&path).unwrap();
        assert_eq!((img.width, img.height), (4, 4));
        assert_eq!(img.rgba, px);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn packs_find_overrides_in_subfolders_skip_dumps_and_reject_bad_sizes() {
        let dir = temp_dir("scan");
        let small = checker(4, 2);
        let hash = content_hash(4, 2, &small);
        let hd = checker(16, 8);
        std::fs::create_dir_all(dir.join("pack_a/sub")).unwrap();
        std::fs::create_dir_all(dir.join("dump")).unwrap();
        std::fs::write(dir.join("pack_a/sub").join(format!("{hash:016x}_hd.png")), encode_png(16, 8, &hd).unwrap())
            .unwrap();
        let other = checker(2, 2);
        let other_hash = content_hash(2, 2, &other);
        std::fs::write(dir.join("dump").join(dump_name(other_hash, 2, 2)), encode_png(2, 2, &other).unwrap()).unwrap();
        let bad = checker(3, 3);
        let bad_hash = content_hash(3, 3, &bad);
        std::fs::write(dir.join(format!("{bad_hash:016x}.png")), encode_png(5, 5, &checker(5, 5)).unwrap()).unwrap();

        let found = scan(&dir);
        assert_eq!(found.len(), 2);
        assert!(found.contains_key(&hash) && found.contains_key(&bad_hash));

        let mut packs =
            TexturePacks::new(TexturePackConfig { replace_dir: dir.clone(), replace: true, dump_dir: None });
        assert!(packs.active());
        let got = packs.process(4, 2, &small).expect("replacement");
        assert_eq!((got.width, got.height), (16, 8));
        assert_eq!(got.scale_for(4, 2), Some((4, 4)));
        assert_eq!(got.rgba, hd);
        assert!(packs.process(3, 3, &bad).is_none());
        assert!(packs.process(2, 2, &other).is_none());

        packs.set_replace(false);
        assert!(!packs.active());
        assert!(packs.process(4, 2, &small).is_none());
        packs.set_replace(true);
        assert!(packs.process(4, 2, &small).is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dumping_writes_each_texture_once() {
        let dir = temp_dir("dump");
        let dump = dir.join("out");
        let mut packs = TexturePacks::new(TexturePackConfig {
            replace_dir: dir.join("none"),
            replace: true,
            dump_dir: Some(dump.clone()),
        });
        let px = checker(8, 8);
        for _ in 0..3 {
            assert!(packs.process(8, 8, &px).is_none());
        }
        let path = dump.join(dump_name(content_hash(8, 8, &px), 8, 8));
        drop(packs); // closes the channel; wait for the writer to drain
        for _ in 0..200 {
            if path.is_file() && load_png(&path).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(load_png(&path).unwrap().rgba, px);
        assert_eq!(std::fs::read_dir(&dump).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn png_round_trip_preserves_high_ps2_alpha_above_0x80() {
        let mut px = checker(4, 4);
        // Set AREF=255 cutout pixels and intermediate values > 0x80.
        px[3] = 0xFF;
        px[7] = 0xC0;
        px[11] = 0x81;
        px[15] = 0x00;
        let dir = temp_dir("high-alpha");
        let path = dir.join("cutout.png");
        std::fs::write(&path, encode_png(4, 4, &px).unwrap()).unwrap();
        let img = load_png(&path).unwrap();
        assert_eq!(img.rgba, px);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn lru_eviction_drops_oldest_entries_only() {
        let dir = temp_dir("lru");
        let make_pair = |seed: u8| {
            let small: Vec<u8> = (0..16).flat_map(|i| [seed, i as u8, 0, 0x80]).collect();
            let h = content_hash(4, 4, &small);
            let hd: Vec<u8> = (0..64).flat_map(|i| [seed, i as u8, 1, 0x80]).collect(); // 256 bytes
            std::fs::write(dir.join(format!("{h:016x}.png")), encode_png(8, 8, &hd).unwrap()).unwrap();
            (small, h)
        };
        let (a, ha) = make_pair(1);
        let (b, hb) = make_pair(2);
        let (c, hc) = make_pair(3);

        let mut packs =
            TexturePacks::new(TexturePackConfig { replace_dir: dir.clone(), replace: true, dump_dir: None });
        packs.max_cached_bytes = 512; // Fits 2 entries (256 B each), not 3.

        assert!(packs.process(4, 4, &a).is_some());
        assert!(packs.process(4, 4, &b).is_some());
        // Touch `a` so `b` becomes least recently used.
        assert!(packs.process(4, 4, &a).is_some());
        // Inserting `c` must evict `b` and keep `a` and `c`.
        assert!(packs.process(4, 4, &c).is_some());
        assert!(packs.loaded.contains_key(&ha));
        assert!(!packs.loaded.contains_key(&hb));
        assert!(packs.loaded.contains_key(&hc));
        assert_eq!(packs.loaded_bytes, 512);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nonblocking_lookup_loads_on_background_thread() {
        let dir = temp_dir("async-load");
        let small = checker(4, 4);
        let hash = content_hash(4, 4, &small);
        let hd = checker(8, 8);
        std::fs::write(dir.join(format!("{hash:016x}.png")), encode_png(8, 8, &hd).unwrap()).unwrap();

        let mut packs =
            TexturePacks::new(TexturePackConfig { replace_dir: dir.clone(), replace: true, dump_dir: None });
        assert!(matches!(packs.process_nonblocking(4, 4, &small), LookupState::Pending));

        let mut ready = None;
        for _ in 0..200 {
            if let LookupState::Ready(img) = packs.process_nonblocking(4, 4, &small) {
                ready = Some(img);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let img = ready.expect("background loader finished");
        assert_eq!((img.width, img.height), (8, 8));
        assert_eq!(img.rgba, hd);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
