//! Terminal input -> PC keyboard (scan code, ASCII) pairs for the BIOS keyboard buffer.
use crate::cp437::CodePage;

/// US-layout scan code for a printable ASCII character or control code.
pub fn scan_for_ascii(c: u8) -> u8 {
    const ROW: &[(&[u8], u8)] = &[
        (b"1!", 0x02), (b"2@", 0x03), (b"3#", 0x04), (b"4$", 0x05), (b"5%", 0x06), (b"6^", 0x07),
        (b"7&", 0x08), (b"8*", 0x09), (b"9(", 0x0A), (b"0)", 0x0B), (b"-_", 0x0C), (b"=+", 0x0D),
        (b"qQ", 0x10), (b"wW", 0x11), (b"eE", 0x12), (b"rR", 0x13), (b"tT", 0x14), (b"yY", 0x15),
        (b"uU", 0x16), (b"iI", 0x17), (b"oO", 0x18), (b"pP", 0x19), (b"[{", 0x1A), (b"]}", 0x1B),
        (b"aA", 0x1E), (b"sS", 0x1F), (b"dD", 0x20), (b"fF", 0x21), (b"gG", 0x22), (b"hH", 0x23),
        (b"jJ", 0x24), (b"kK", 0x25), (b"lL", 0x26), (b";:", 0x27), (b"'\"", 0x28), (b"`~", 0x29),
        (b"\\|", 0x2B), (b"zZ", 0x2C), (b"xX", 0x2D), (b"cC", 0x2E), (b"vV", 0x2F), (b"bB", 0x30),
        (b"nN", 0x31), (b"mM", 0x32), (b",<", 0x33), (b".>", 0x34), (b"/?", 0x35), (b" ", 0x39),
    ];
    match c {
        0x08 => 0x0E,
        0x09 => 0x0F,
        0x0D | 0x0A => 0x1C,
        0x1B => 0x01,
        0x01..=0x1A => scan_for_ascii(c + b'a' - 1),
        _ => ROW.iter().find(|(k, _)| k.contains(&c)).map(|r| r.1).unwrap_or(0),
    }
}

/// Incremental decoder of terminal input bytes.
#[derive(Default)]
pub struct KeyDecoder {
    buf: Vec<u8>,
}

/// One decoded key, or a request the front end handles itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Pc(u8, u8),
    /// Ctrl-Break (sent as Ctrl-\ by default, since Ctrl-C is a normal DOS key).
    Break,
}

fn special(n: u32, modifier: u32) -> Option<(u8, u8)> {
    // CSI n ~ or letter forms mapped to (scan, ascii=0); modifier 5 = Ctrl, 3 = Alt, 2 = Shift.
    let ctrl = modifier == 5;
    let alt = modifier == 3;
    let shift = modifier == 2;
    let s = match n {
        // letters encoded as 1000 + char
        1065 => if ctrl { 0x8D } else { 0x48 }, // A up
        1066 => if ctrl { 0x91 } else { 0x50 }, // B down
        1067 => if ctrl { 0x74 } else { 0x4D }, // C right
        1068 => if ctrl { 0x73 } else { 0x4B }, // D left
        1072 | 1 | 7 => if ctrl { 0x77 } else { 0x47 }, // home
        1070 | 4 | 8 => if ctrl { 0x75 } else { 0x4F }, // end
        2 => 0x52,
        3 => 0x53,
        5 => if ctrl { 0x84 } else { 0x49 },
        6 => if ctrl { 0x76 } else { 0x51 },
        1080 | 11 => 0x3B, // F1 (SS3 P)
        1081 | 12 => 0x3C,
        1082 | 13 => 0x3D,
        1083 | 14 => 0x3E,
        15 => 0x3F,
        17 => 0x40,
        18 => 0x41,
        19 => 0x42,
        20 => 0x43,
        21 => 0x44,
        23 => 0x85,
        24 => 0x86,
        _ => return None,
    };
    // Function keys with modifiers use the PC's shifted scan code ranges.
    let s = match s {
        0x3B..=0x44 if shift => s + 0x19,
        0x3B..=0x44 if ctrl => s + 0x23,
        0x3B..=0x44 if alt => s + 0x2D,
        0x85 | 0x86 if shift => s + 2,
        0x85 | 0x86 if ctrl => s + 4,
        0x85 | 0x86 if alt => s + 6,
        _ => s,
    };
    // Grey keys report E0 in the ASCII byte on enhanced keyboards; plain 0 is what DOS 4 expects.
    Some((s, 0))
}

impl KeyDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed bytes; returns complete keys. `flush` = no more bytes are coming soon (a lone ESC is
    /// then the Escape key).
    pub fn feed(&mut self, bytes: &[u8], cp: &CodePage, flush: bool) -> Vec<Key> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        loop {
            if self.buf.is_empty() {
                break;
            }
            match self.decode_one(cp, flush) {
                Some((k, used)) => {
                    self.buf.drain(..used);
                    if let Some(k) = k {
                        out.push(k);
                    }
                }
                None => break,
            }
        }
        out
    }

    fn decode_one(&self, cp: &CodePage, flush: bool) -> Option<(Option<Key>, usize)> {
        let b = &self.buf;
        let c = b[0];
        if c == 0x1B {
            if b.len() == 1 {
                return if flush { Some((Some(Key::Pc(0x01, 0x1B)), 1)) } else { None };
            }
            if b[1] == b'[' || b[1] == b'O' {
                // find final byte
                let mut i = 2;
                while i < b.len() && (b[i] == b';' || b[i].is_ascii_digit()) {
                    i += 1;
                }
                if i >= b.len() {
                    return if flush { Some((Some(Key::Pc(0x01, 0x1B)), 1)) } else { None };
                }
                let fin = b[i];
                let params: Vec<u32> = std::str::from_utf8(&b[2..i])
                    .unwrap_or("")
                    .split(';')
                    .map(|p| p.parse().unwrap_or(0))
                    .collect();
                let (n, modifier) = if fin == b'~' {
                    (params.first().copied().unwrap_or(0), params.get(1).copied().unwrap_or(1))
                } else {
                    (1000 + fin as u32, params.get(1).copied().unwrap_or(1))
                };
                let key = special(n, modifier).map(|(s, a)| Key::Pc(s, a));
                return Some((key, i + 1));
            }
            // Alt+key
            let k = b[1];
            let s = scan_for_ascii(k.to_ascii_lowercase());
            return Some((Some(Key::Pc(s, 0)), 2));
        }
        if c == 0x1C {
            return Some((Some(Key::Break), 1));
        }
        if c < 0x80 {
            let (s, a) = match c {
                0x7F => (0x0E, 0x08),
                0x0A => (0x1C, 0x0D),
                0x00 => (0x03, 0x00),
                _ => (scan_for_ascii(c), c),
            };
            return Some((Some(Key::Pc(s, a)), 1));
        }
        // UTF-8 sequence
        let len = if c >= 0xF0 { 4 } else if c >= 0xE0 { 3 } else if c >= 0xC0 { 2 } else { 1 };
        if b.len() < len {
            return if flush { Some((None, b.len())) } else { None };
        }
        let ch = std::str::from_utf8(&b[..len]).ok().and_then(|s| s.chars().next());
        let key = ch.and_then(|ch| cp.encode(ch)).map(|byte| Key::Pc(0, byte));
        Some((key, len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn keys(s: &[u8]) -> Vec<Key> {
        KeyDecoder::new().feed(s, &CodePage::new(437), true)
    }
    #[test]
    fn ascii_and_enter() {
        assert_eq!(keys(b"a\r"), vec![Key::Pc(0x1E, b'a'), Key::Pc(0x1C, 0x0D)]);
        assert_eq!(keys(b"A"), vec![Key::Pc(0x1E, b'A')]);
        assert_eq!(keys(&[0x7F]), vec![Key::Pc(0x0E, 0x08)]);
        assert_eq!(keys(&[0x03]), vec![Key::Pc(0x2E, 0x03)]);
    }
    #[test]
    fn arrows_and_function_keys() {
        assert_eq!(keys(b"\x1b[A\x1b[B\x1b[C\x1b[D"), vec![Key::Pc(0x48, 0), Key::Pc(0x50, 0), Key::Pc(0x4D, 0), Key::Pc(0x4B, 0)]);
        assert_eq!(keys(b"\x1bOP"), vec![Key::Pc(0x3B, 0)]);
        assert_eq!(keys(b"\x1b[24~"), vec![Key::Pc(0x86, 0)]);
        assert_eq!(keys(b"\x1b[3~"), vec![Key::Pc(0x53, 0)]);
        assert_eq!(keys(b"\x1b[1;5D"), vec![Key::Pc(0x73, 0)]);
        assert_eq!(keys(b"\x1b[15;2~"), vec![Key::Pc(0x58, 0)]);
        assert_eq!(keys(b"\x1bx"), vec![Key::Pc(0x2D, 0)]);
    }
    #[test]
    fn lone_escape_waits_for_more() {
        let mut d = KeyDecoder::new();
        let cp = CodePage::new(437);
        assert!(d.feed(b"\x1b", &cp, false).is_empty());
        assert_eq!(d.feed(b"", &cp, true), vec![Key::Pc(0x01, 0x1B)]);
    }
    #[test]
    fn utf8_to_cp437() {
        assert_eq!(keys("é".as_bytes()), vec![Key::Pc(0, 0x82)]);
        assert_eq!(keys("█".as_bytes()), vec![Key::Pc(0, 0xDB)]);
    }
}
