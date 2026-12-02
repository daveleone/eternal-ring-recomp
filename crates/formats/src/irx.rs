//! IRX: PS2 I/O processor (IOP) modules, a MIPS R3000 ELF variant.
//!
//! Only used for analysis for now (which libraries a module imports, which
//! symbol names it kept). The audio path will later run the original sound
//! modules on an IOP interpreter, which needs a full loader here.

/// Printable strings of at least `min_len` characters, like `strings(1)`.
pub fn strings(data: &[u8], min_len: usize) -> Vec<String> {
    data.split(|b| !(0x20..0x7f).contains(b))
        .filter(|s| s.len() >= min_len)
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

/// Names of IOP libraries this module imports (best effort, from its strings).
pub fn imported_libraries(data: &[u8]) -> Vec<String> {
    const KNOWN: &[&str] = &[
        "cdvdman", "dmacman", "heaplib", "intrman", "ioman", "libsd", "loadcore", "modhsyn", "modmidi", "sifcmd",
        "sifman", "sio2man", "stdio", "sysclib", "sysmem", "thbase", "thevent", "thmsgbx", "thsemap", "timrman",
        "vblank",
    ];
    let mut libs: Vec<String> = strings(data, 4).into_iter().filter(|s| KNOWN.contains(&s.as_str())).collect();
    libs.sort();
    libs.dedup();
    libs
}
