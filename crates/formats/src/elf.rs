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

fn u16_at(d: &[u8], o: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(d.get(o..o + 2).context("ELF truncated")?.try_into()?))
}
fn u32_at(d: &[u8], o: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(d.get(o..o + 4).context("ELF truncated")?.try_into()?))
}
fn slice(d: &[u8], off: u32, len: u32) -> Result<&[u8]> {
    d.get(off as usize..off as usize + len as usize).context("ELF section/segment out of bounds")
}

impl Elf {
    pub fn parse(d: &[u8]) -> Result<Self> {
        ensure!(d.len() >= 52 && &d[..4] == b"\x7fELF", "not an ELF file");
        ensure!(d[4] == 1 && d[5] == 1, "expected 32-bit little-endian ELF");
        ensure!(u16_at(d, 18)? == 8, "expected a MIPS executable");
        let entry = u32_at(d, 24)?;
        let (phoff, shoff) = (u32_at(d, 28)? as usize, u32_at(d, 32)? as usize);
        let (phentsize, phnum) = (u16_at(d, 42)? as usize, u16_at(d, 44)? as usize);
        let (shentsize, shnum, shstrndx) = (u16_at(d, 46)? as usize, u16_at(d, 48)? as usize, u16_at(d, 50)? as usize);

        let mut segments = Vec::new();
        for i in 0..phnum {
            let b = phoff + i * phentsize;
            if u32_at(d, b)? != 1 {
                continue; // PT_LOAD only
            }
            let (off, vaddr, filesz, memsz, flags) =
                (u32_at(d, b + 4)?, u32_at(d, b + 8)?, u32_at(d, b + 16)?, u32_at(d, b + 20)?, u32_at(d, b + 24)?);
            segments.push(Segment {
                vaddr,
                data: slice(d, off, filesz)?.to_vec(),
                mem_size: memsz,
                executable: flags & 1 != 0,
            });
        }

        let mut sections = Vec::new();
        if shnum > 0 {
            let strtab_off = u32_at(d, shoff + shstrndx * shentsize + 16)? as usize;
            for i in 0..shnum {
                let b = shoff + i * shentsize;
                let name_off = strtab_off + u32_at(d, b)? as usize;
                let rest = d.get(name_off..).context("section name out of bounds")?;
                let end = rest.iter().position(|&c| c == 0).context("unterminated section name")?;
                sections.push(Section {
                    name: String::from_utf8_lossy(&rest[..end]).into_owned(),
                    kind: u32_at(d, b + 4)?,
                    addr: u32_at(d, b + 12)?,
                    offset: u32_at(d, b + 16)?,
                    size: u32_at(d, b + 20)?,
                });
            }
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
        for s in self.sections.iter().filter(|s| s.name.starts_with(".DVP.overlay..")) {
            let addr_str = s.name[".DVP.overlay..".len()..].split('.').next().unwrap_or_default();
            let vu_addr = u32::from_str_radix(addr_str.trim_start_matches("0x"), 16)
                .with_context(|| format!("bad VU overlay name {}", s.name))?;
            out.push(VuOverlay { name: s.name.clone(), vu_addr, code: slice(file, s.offset, s.size)?.to_vec() });
        }
        Ok(out)
    }
}
