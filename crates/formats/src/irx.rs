//! IRX: PS2 I/O processor (IOP) modules, relocatable MIPS R3000 ELF files.
//!
//! A module is one segment linked at address 0, with relocations to move it
//! where it is loaded and an `.iopmod` header naming it. It calls other
//! modules through stub tables in its code: a magic word, the library's
//! name, then `jr ra; addiu zero, zero, index` per function, which the
//! loader replaces with jumps once it knows where each function is.

use crate::elf::{Elf, program_headers, slice, u16_at, u32_at};
use anyhow::{Context, Result, bail, ensure};

const PT_IOPMOD: u32 = 0x7000_0080;
const SHT_REL: u32 = 9;
const IMPORT_MAGIC: u32 = 0x41E0_0000;
const JR_RA: u32 = 0x03E0_0008;

#[derive(Debug, Clone)]
pub struct Irx {
    pub name: String,
    pub version: u16,
    /// Module addresses, as linked at 0.
    pub entry: u32,
    pub gp: u32,
    image: Vec<u8>,
    mem_size: u32,
    relocations: Vec<(u32, Reloc)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reloc {
    Word,
    Jump,
    High,
    Low,
}

/// A library a module calls into, and its stubs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Import {
    pub library: String,
    pub version: u16,
    /// Each stub's address in the loaded module, and the function's index.
    pub stubs: Vec<(u32, u16)>,
}

impl Irx {
    pub fn parse(d: &[u8]) -> Result<Irx> {
        let elf = Elf::parse(d)?;
        ensure!(u16_at(d, 16)? == 0xFF80, "not an IRX module");
        ensure!(elf.segments.len() == 1 && elf.segments[0].vaddr == 0, "expected one segment, linked at 0");
        let segment = &elf.segments[0];

        ensure!(segment.mem_size <= 2 * 1024 * 1024, "module exceeds IOP RAM");
        let info = program_headers(d)?.find(|ph| u32_at(ph, 0).ok() == Some(PT_IOPMOD)).context("no .iopmod header")?;
        let header = slice(d, u32_at(info, 4)?, u32_at(info, 16)?).context("invalid .iopmod extent")?;
        let tail = header.get(26..).context("truncated .iopmod header")?;
        let end = tail.iter().take(1024).position(|&b| b == 0).context("unterminated .iopmod name")?;
        let name = String::from_utf8_lossy(&tail[..end]).into_owned();

        let mut relocation_budget = 2 * 1024 * 1024usize / 4;
        let mut relocations = Vec::new();
        for s in elf.sections.iter().filter(|s| s.kind == SHT_REL) {
            let table = slice(d, s.offset, s.size)?;
            ensure!(table.len().is_multiple_of(8), "partial IRX relocation");
            relocation_budget = relocation_budget.checked_sub(table.len() / 8).context("too many IRX relocations")?;
            for r in table.as_chunks::<8>().0 {
                let (offset, info) = (u32_at(r, 0)?, u32_at(r, 4)?);
                let kind = match info & 0xFF {
                    2 => Reloc::Word,
                    4 => Reloc::Jump,
                    5 => Reloc::High,
                    6 => Reloc::Low,
                    0 => continue,
                    t => bail!("relocation type {t} at 0x{offset:X}"),
                };
                ensure!(
                    offset.is_multiple_of(4)
                        && offset.checked_add(4).is_some_and(|end| end as usize <= segment.data.len()),
                    "relocation at 0x{offset:X} is outside the module"
                );
                relocations.push((offset, kind));
            }
        }
        Ok(Irx {
            name,
            version: u16_at(header, 24)?,
            entry: u32_at(header, 4)?,
            gp: u32_at(header, 8)?,
            image: segment.data.clone(),
            mem_size: segment.mem_size,
            relocations,
        })
    }

    /// Bytes the module takes up once loaded, .bss included.
    pub fn size(&self) -> u32 {
        self.mem_size.max(self.image.len() as u32)
    }

    /// The module as loaded at `base`, which must be a multiple of 64 KB:
    /// then a high half only gets the base's high half, whatever its low half.
    pub fn load(&self, base: u32) -> Vec<u8> {
        assert_eq!(base & 0xFFFF, 0, "IRX modules load at 64 KB boundaries");
        let mut out = self.image.clone();
        out.resize(self.size() as usize, 0);
        for &(at, kind) in &self.relocations {
            let a = at as usize;
            let w = u32::from_le_bytes(out[a..a + 4].try_into().unwrap());
            let w = match kind {
                Reloc::Word => w.wrapping_add(base),
                Reloc::Jump => (w & 0xFC00_0000) | ((w & 0x03FF_FFFF) + (base >> 2)) & 0x03FF_FFFF,
                Reloc::High => (w & 0xFFFF_0000) | (w as u16).wrapping_add((base >> 16) as u16) as u32,
                Reloc::Low => w,
            };
            out[a..a + 4].copy_from_slice(&w.to_le_bytes());
        }
        out
    }

    /// The stub tables in the module's code, at module addresses.
    pub fn imports(&self) -> Vec<Import> {
        let words: Vec<u32> = self.image.as_chunks::<4>().0.iter().map(|&w| u32::from_le_bytes(w)).collect();
        let mut imports = Vec::new();
        let mut k = 0;
        while k + 5 <= words.len() {
            if words[k] != IMPORT_MAGIC || words[k + 1] != 0 {
                k += 1;
                continue;
            }
            let name: Vec<u8> = words[k + 3..k + 5].iter().flat_map(|w| w.to_le_bytes()).collect();
            let library = name.iter().take_while(|&&c| c != 0).map(|&c| c as char).collect();
            let mut stubs = Vec::new();
            let mut s = k + 5;
            while s + 2 <= words.len() && words[s] == JR_RA && words[s + 1] >> 16 == 0x2400 {
                stubs.push((4 * s as u32, words[s + 1] as u16));
                s += 2;
            }
            imports.push(Import { library, version: words[k + 2] as u16, stubs });
            k = s;
        }
        imports
    }
}

/// IRX files made up for tests.
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    use super::*;

    /// A minimal IRX: `code` linked at 0, with `relocations` as (offset, type).
    pub fn build(name: &str, code: &[u32], bss: u32, relocations: &[(u32, u8)]) -> Vec<u8> {
        let text: Vec<u8> = code.iter().flat_map(|w| w.to_le_bytes()).collect();
        let rel: Vec<u8> =
            relocations.iter().flat_map(|&(o, t)| [o.to_le_bytes(), u32::from(t).to_le_bytes()]).flatten().collect();
        let mut iopmod = vec![0; 26];
        iopmod[4..8].copy_from_slice(&8u32.to_le_bytes()); // entry
        iopmod[8..12].copy_from_slice(&0x8010u32.to_le_bytes()); // gp
        iopmod[24..26].copy_from_slice(&0x0102u16.to_le_bytes());
        iopmod.extend(name.bytes().chain([0]));
        let shstrtab = b"\0.text\0.rel.text\0.shstrtab\0".to_vec();

        let (ph, iopmod_at) = (52usize, 52 + 2 * 32);
        let text_at = (iopmod_at + iopmod.len()).next_multiple_of(16);
        let rel_at = text_at + text.len();
        let str_at = rel_at + rel.len();
        let sh = (str_at + shstrtab.len()).next_multiple_of(4);
        let mut d = vec![0u8; sh + 4 * 40];
        let mut put = |at: usize, v: u32| d[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put(0, 0x464C_457F);
        put(4, 0x0001_0101);
        put(16, 0x0008_FF80);
        put(28, ph as u32);
        put(32, sh as u32);
        put(40, 52);
        put(42, 32 | 2 << 16);
        put(46, 40 | 4 << 16);
        put(50, 3);
        put(ph, PT_IOPMOD);
        put(ph + 4, iopmod_at as u32);
        put(ph + 16, iopmod.len() as u32);
        put(ph + 32, 1);
        put(ph + 36, text_at as u32);
        put(ph + 48, text.len() as u32);
        put(ph + 52, text.len() as u32 + bss);
        for (k, (name, kind, at, size)) in
            [(1, 1, text_at, text.len()), (7, SHT_REL, rel_at, rel.len()), (17, 3, str_at, shstrtab.len())]
                .into_iter()
                .enumerate()
        {
            let b = sh + 40 * (k + 1);
            put(b, name);
            put(b + 4, kind);
            put(b + 16, at as u32);
            put(b + 20, size as u32);
        }
        d[iopmod_at..iopmod_at + iopmod.len()].copy_from_slice(&iopmod);
        d[text_at..text_at + text.len()].copy_from_slice(&text);
        d[rel_at..rel_at + rel.len()].copy_from_slice(&rel);
        d[str_at..str_at + shstrtab.len()].copy_from_slice(&shstrtab);
        d
    }
}

#[cfg(test)]
mod tests {
    use super::testing::build;
    use super::*;

    fn words(b: &[u8]) -> Vec<u32> {
        b.as_chunks::<4>().0.iter().map(|&w| u32::from_le_bytes(w)).collect()
    }

    #[test]
    fn a_module_moves_where_it_is_loaded() {
        let code = [
            0x3C04_0000, // lui a0, 0 (high half of 0x8020)
            0x2484_8020, // addiu a0, a0, 0x8020
            0x0C00_0004, // jal 0x10
            0x0000_0000,
            0x0000_0014, // .word 0x14
        ];
        let d = build("test_module", &code, 0x20, &[(0, 5), (4, 6), (8, 4), (16, 2)]);
        let irx = Irx::parse(&d).unwrap();
        assert_eq!((irx.name.as_str(), irx.version, irx.entry, irx.gp), ("test_module", 0x0102, 8, 0x8010));
        assert_eq!(irx.size(), 0x34);
        let loaded = irx.load(0x0003_0000);
        assert_eq!(loaded.len(), 0x34);
        assert_eq!(words(&loaded)[..5], [0x3C04_0003, 0x2484_8020, 0x0C00_C004, 0, 0x0003_0014]);
    }

    #[test]
    fn stub_tables_name_their_library_and_functions() {
        let code = [
            0,
            IMPORT_MAGIC,
            0,
            0x0101,
            0x7274_6E69,
            0x006E_616D, // "intrman"
            JR_RA,
            0x2400_0004,
            JR_RA,
            0x2400_0011,
            0,
            0,
        ];
        let irx = Irx::parse(&build("m", &code, 0, &[])).unwrap();
        assert_eq!(
            irx.imports(),
            [Import { library: "intrman".into(), version: 0x0101, stubs: vec![(0x18, 4), (0x20, 17)] }]
        );
    }

    #[test]
    fn not_an_irx() {
        let mut d = build("m", &[0], 0, &[]);
        d[16] = 2;
        assert!(Irx::parse(&d).is_err());
    }

    #[test]
    fn rejects_invalid_module_ranges_and_relocations() {
        let d = build("m", &[0], 0, &[(0, 2)]);
        let sh = u32_at(&d, 32).unwrap() as usize;
        for (at, value) in [(56, u32::MAX), (68, 25), (68, 27), (104, 0x200001), (sh + 96, u32::MAX), (sh + 100, 7)] {
            let mut bad = d.clone();
            bad[at..at + 4].copy_from_slice(&value.to_le_bytes());
            assert!(Irx::parse(&bad).is_err(), "offset {at}");
        }
        for offset in [1, 8, u32::MAX - 3, u32::MAX] {
            assert!(Irx::parse(&build("m", &[0, 0], 0, &[(offset, 2)])).is_err());
        }
    }
}
