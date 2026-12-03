//! SYSTEM.CNF: the disc's boot configuration, `KEY = value` lines.

/// The BOOT2 value: the path of the executable the PS2 starts, such as
/// `cdrom0:\SLUS_200.15;1`.
pub fn boot_path(text: &str) -> Option<&str> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "BOOT2").then(|| value.trim())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boot2_line() {
        let cnf = "BOOT2 = cdrom0:\\SLUS_200.15;1\r\nVER = 1.00\r\nVMODE = NTSC\r\n";
        assert_eq!(boot_path(cnf), Some(r"cdrom0:\SLUS_200.15;1"));
        assert_eq!(boot_path("VER = 1.00\n"), None);
        assert_eq!(boot_path(""), None);
    }
}
