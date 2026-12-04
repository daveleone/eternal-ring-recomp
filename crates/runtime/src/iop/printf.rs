//! The modules' `printf`: conversions take their arguments one word at a time.

use super::memory::Memory;

pub fn format(mem: &Memory, fmt: &str, mut args: impl Iterator<Item = u32>) -> String {
    let mut out = String::new();
    let mut chars = fmt.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let (mut left, mut zero) = (false, false);
        while let Some(&f) = chars.peek() {
            match f {
                '-' => left = true,
                '0' => zero = true,
                '+' | ' ' | '#' => {}
                _ => break,
            }
            chars.next();
        }
        let mut width = 0;
        while let Some(d) = chars.peek().and_then(|c| c.to_digit(10)) {
            width = width * 10 + d as usize;
            chars.next();
        }
        if chars.peek() == Some(&'.') {
            chars.next();
            while chars.peek().is_some_and(|c| c.is_ascii_digit()) {
                chars.next();
            }
        }
        while chars.peek().is_some_and(|&c| c == 'l' || c == 'h') {
            chars.next();
        }
        let mut arg = || args.next().unwrap_or(0);
        let text = match chars.next() {
            Some('d' | 'i') => (arg() as i32).to_string(),
            Some('u') => arg().to_string(),
            Some('x') => format!("{:x}", arg()),
            Some('X') => format!("{:X}", arg()),
            Some('p') => format!("{:08x}", arg()),
            Some('c') => char::from(arg() as u8).to_string(),
            Some('s') => mem.string(arg(), 256),
            Some('%') => "%".into(),
            Some(other) => format!("%{other}"),
            None => break,
        };
        let pad = width.saturating_sub(text.chars().count());
        if left {
            out.push_str(&text);
            out.extend(std::iter::repeat_n(' ', pad));
        } else if zero && !text.starts_with('-') {
            out.extend(std::iter::repeat_n('0', pad));
            out.push_str(&text);
        } else {
            out.extend(std::iter::repeat_n(' ', pad));
            out.push_str(&text);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversions_widths_and_strings() {
        let mut mem = Memory::default();
        mem.write_bytes(0x100, b"libsd\0");
        let s = format(&mem, "%s v%d.%02d %08X [%-4s] %c%%", [0x100, 2, 5, 0xBEEF, 0x100, 'k' as u32].into_iter());
        assert_eq!(s, "libsd v2.05 0000BEEF [libsd] k%");
        assert_eq!(format(&mem, "%d %u %5x|", [u32::MAX, u32::MAX, 0xAB].into_iter()), "-1 4294967295    ab|");
    }
}
