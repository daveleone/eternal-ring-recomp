//! ELF32 little-endian MIPS reader for the PS2 main executable.
//!
//! Also extracts the `.DVP.overlay..*` sections: VU1 microprograms that the PS2
//! toolchain links into the executable along with their VU memory address.

use anyhow::{Context, Result, ensure};

#[derive(Debug, Clone)]
pub struct Segment {
    pub vaddr: u32,
    pub data: Vec<u8>,
    /// Size in memory; the part past `data.len()` is zero-filled (.bss).
    pub mem_size: u32,
    pub executable: bool,
}

#[derive(Debug, Clone)]
pub struct Section {
    pub name: String,
    pub addr: u32,
    pub offset: u32,
    pub size: u32,
    pub kind: u32,
}

/// A VU microprogram linked into the ELF.
#[derive(Debug, Clone)]
pub struct VuOverlay {
    pub name: String,
    /// Byte address in VU micro memory where the program is uploaded.
    pub vu_addr: u32,
    pub code: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct Elf {
    pub entry: u32,
    pub segments: Vec<Segment>,
    pub sections: Vec<Section>,
}

pub(crate) fn u16_at(d: &[u8], o: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(d.get(o..).and_then(|b| b.get(..2)).context("ELF truncated")?.try_into()?))
}
pub(crate) fn u32_at(d: &[u8], o: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(d.get(o..).and_then(|b| b.get(..4)).context("ELF truncated")?.try_into()?))
}
pub(crate) fn slice(d: &[u8], off: u32, len: u32) -> Result<&[u8]> {
    d.get(off as usize..off.checked_add(len).context("ELF file range overflow")? as usize)
        .context("ELF section/segment out of bounds")
}

fn headers(d: &[u8], offset: usize, layout: usize, minimum: u32) -> Result<std::slice::ChunksExact<'_, u8>> {
    let start = u32_at(d, offset)?;
    let stride = u32::from(u16_at(d, layout)?);
    let count = u32::from(u16_at(d, layout.checked_add(2).context("invalid header layout")?)?);
    if count == 0 {
        return Ok(d[..0].chunks_exact(minimum as usize));
    }
    ensure!(start >= 52 && stride >= minimum, "invalid ELF table offset or entry size");
    let len = stride.checked_mul(count).context("ELF header table too large")?;
    Ok(slice(d, start, len)?.chunks_exact(stride as usize))
}

pub(crate) fn program_headers(d: &[u8]) -> Result<std::slice::ChunksExact<'_, u8>> {
    headers(d, 28, 42, 32).context("invalid program headers")
}

// Bound expansion from repeated references to the same file bytes.
const MAX_IMAGE: u32 = 64 * 1024 * 1024;

impl Elf {
    pub fn parse(d: &[u8]) -> Result<Self> {
        ensure!(d.len() >= 52 && &d[..4] == b"\x7fELF", "not an ELF file");
        ensure!(d[4] == 1 && d[5] == 1, "expected 32-bit little-endian ELF");
        ensure!(u16_at(d, 18)? == 8, "expected a MIPS executable");
        ensure!(u16_at(d, 40)? == 52, "invalid ELF32 header size");
        let entry = u32_at(d, 24)?;
        let mut segments = Vec::new();
        let mut budget = MAX_IMAGE;
        for ph in program_headers(d)? {
            if u32_at(ph, 0)? != 1 {
                continue;
            }
            let vaddr = u32_at(ph, 8)?;
            let filesz = u32_at(ph, 16)?;
            let mem_size = u32_at(ph, 20)?;
            ensure!(filesz <= mem_size, "ELF segment exceeds its memory size");
            vaddr.checked_add(mem_size).context("ELF segment address overflow")?;
            budget = budget.checked_sub(mem_size).context("ELF load image too large")?;
            segments.push(Segment {
                vaddr,
                mem_size,
                data: slice(d, u32_at(ph, 4)?, filesz)?.to_vec(),
                executable: u32_at(ph, 24)? & 1 != 0,
            });
        }

        let table = headers(d, 32, 46, 40).context("invalid section headers")?;
        let index = usize::from(u16_at(d, 50)?);
        let strings = if index == 0 {
            &b"\0"[..]
        } else {
            let sh = table.clone().nth(index).context("invalid section string table index")?;
            ensure!(u32_at(sh, 4)? == 3, "expected section string table");
            slice(d, u32_at(sh, 16)?, u32_at(sh, 20)?)?
        };
        let mut sections = Vec::new();
        let mut names_left = 4 * 1024 * 1024usize;
        for sh in table {
            let rest = strings.get(u32_at(sh, 0)? as usize..).context("section name out of bounds")?;
            let end = rest.iter().take(4096).position(|&c| c == 0).context("unterminated or oversized section name")?;
            names_left = names_left.checked_sub(end).context("too many section name bytes")?;
            let kind = u32_at(sh, 4)?;
            let addr = u32_at(sh, 12)?;
            let offset = u32_at(sh, 16)?;
            let size = u32_at(sh, 20)?;
            addr.checked_add(size).context("ELF section address overflow")?;
            if kind != 8 {
                // SHT_NOBITS has no file payload.
                slice(d, offset, size)?;
            }
            sections.push(Section {
                name: String::from_utf8_lossy(&rest[..end]).into_owned(),
                kind,
                addr,
                offset,
                size,
            });
        }
        Ok(Elf { entry, segments, sections })
    }

    pub fn section(&self, name: &str) -> Option<&Section> {
        self.sections.iter().find(|s| s.name == name)
    }

    /// VU microprograms. Section names look like `.DVP.overlay..0x2000.625463.19.0`,
    /// where `0x2000` is the upload address in VU micro memory.
    pub fn vu_overlays(&self, file: &[u8]) -> Result<Vec<VuOverlay>> {
        let mut out = Vec::new();
        let mut budget = MAX_IMAGE;
        for s in self.sections.iter().filter(|s| s.name.starts_with(".DVP.overlay..")) {
            let addr_str = s.name[".DVP.overlay..".len()..].split('.').next().unwrap_or_default();
            let vu_addr = u32::from_str_radix(addr_str.trim_start_matches("0x"), 16)
                .with_context(|| format!("bad VU overlay name {}", s.name))?;
            vu_addr.checked_add(s.size).context("overlay address overflow")?;
            budget = budget.checked_sub(s.size).context("overlays too large")?;
            out.push(VuOverlay { name: s.name.clone(), vu_addr, code: slice(file, s.offset, s.size)?.to_vec() });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::irx::testing::build;

    #[test]
    fn parses_load_image_and_section_names() {
        let d = build("test", &[42], 8, &[]);
        let elf = Elf::parse(&d).unwrap();
        assert_eq!(elf.segments[0].data, 42u32.to_le_bytes());
        assert_eq!(elf.segments[0].mem_size, 12);
        assert_eq!(elf.section(".text").unwrap().size, 4);
        for n in 0..d.len() {
            assert!(Elf::parse(&d[..n]).is_err(), "length {n}");
        }
    }

    #[test]
    fn rejects_bad_tables_segments_and_names() {
        let d = build("test", &[42], 8, &[]);
        let sh = u32_at(&d, 32).unwrap() as usize;
        for (at, value) in [
            (0, 0),
            (4, 0),
            (16, 0),
            (40, 0),
            (28, u32::MAX),
            (32, u32::MAX),
            (42, 2 << 16 | 31),
            (46, 4 << 16 | 39),
            (42, u32::MAX),
            (46, u32::MAX),
            (50, 4),
            (88, u32::MAX),
            (92, u32::MAX),
            (100, 13),
            (104, u32::MAX),
            (sh + 40, 27),
            (sh + 136, u32::MAX),
            (sh + 140, 6),
        ] {
            let mut bad = d.clone();
            bad[at..at + 4].copy_from_slice(&value.to_le_bytes());
            assert!(Elf::parse(&bad).is_err(), "offset {at}");
        }
    }
}
