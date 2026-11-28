//! Code page tables: DOS byte <-> Unicode, with an ASCII fallback for terminals that cannot
//! show box drawing (non-UTF-8 locale, Linux VT without a Unicode font).

/// CP437 glyphs for all 256 byte values, as drawn by the PC's video hardware (00-1F are the
/// smileys/arrows glyphs; used for direct video RAM and INT 10h AH=09/0A).
pub const CP437: [char; 256] = [
    ' ', '☺', '☻', '♥', '♦', '♣', '♠', '•', '◘', '○', '◙', '♂', '♀', '♪', '♫', '☼',
    '►', '◄', '↕', '‼', '¶', '§', '▬', '↨', '↑', '↓', '→', '←', '∟', '↔', '▲', '▼',
    ' ', '!', '"', '#', '$', '%', '&', '\'', '(', ')', '*', '+', ',', '-', '.', '/',
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', ':', ';', '<', '=', '>', '?',
    '@', 'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L', 'M', 'N', 'O',
    'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z', '[', '\\', ']', '^', '_',
    '`', 'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o',
    'p', 'q', 'r', 's', 't', 'u', 'v', 'w', 'x', 'y', 'z', '{', '|', '}', '~', '⌂',
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å',
    'É', 'æ', 'Æ', 'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ',
    'á', 'í', 'ó', 'ú', 'ñ', 'Ñ', 'ª', 'º', '¿', '⌐', '¬', '½', '¼', '¡', '«', '»',
    '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕', '╣', '║', '╗', '╝', '╜', '╛', '┐',
    '└', '┴', '┬', '├', '─', '┼', '╞', '╟', '╚', '╔', '╩', '╦', '╠', '═', '╬', '╧',
    '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█', '▄', '▌', '▐', '▀',
    'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩',
    '≡', '±', '≥', '≤', '⌠', '⌡', '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²', '■', ' ',
];

/// CP850 upper half (80-FF); the lower half is the same as CP437.
pub const CP850_HI: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å',
    'É', 'æ', 'Æ', 'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', 'ø', '£', 'Ø', '×', 'ƒ',
    'á', 'í', 'ó', 'ú', 'ñ', 'Ñ', 'ª', 'º', '¿', '®', '¬', '½', '¼', '¡', '«', '»',
    '░', '▒', '▓', '│', '┤', 'Á', 'Â', 'À', '©', '╣', '║', '╗', '╝', '¢', '¥', '┐',
    '└', '┴', '┬', '├', '─', '┼', 'ã', 'Ã', '╚', '╔', '╩', '╦', '╠', '═', '╬', '¤',
    'ð', 'Ð', 'Ê', 'Ë', 'È', 'ı', 'Í', 'Î', 'Ï', '┘', '┌', '█', '▄', '¦', 'Ì', '▀',
    'Ó', 'ß', 'Ô', 'Ò', 'õ', 'Õ', 'µ', 'þ', 'Þ', 'Ú', 'Û', 'Ù', 'ý', 'Ý', '¯', '´',
    '\u{AD}', '±', '‗', '¾', '¶', '§', '÷', '¸', '°', '¨', '·', '¹', '³', '²', '■', ' ',
];

/// A code page as a 256-entry table.
#[derive(Clone)]
pub struct CodePage {
    pub id: u16,
    table: [char; 256],
}

impl CodePage {
    pub fn new(id: u16) -> CodePage {
        let mut table = CP437;
        if id == 850 {
            table[128..].copy_from_slice(&CP850_HI);
        }
        CodePage { id: if id == 850 { 850 } else { 437 }, table }
    }
    /// Glyph for a byte (video RAM semantics).
    pub fn glyph(&self, b: u8) -> char {
        self.table[b as usize]
    }
    /// Byte for a Unicode char typed by the user, if the code page has it.
    pub fn encode(&self, c: char) -> Option<u8> {
        if (c as u32) < 0x80 {
            return Some(c as u8);
        }
        self.table.iter().skip(0x80).position(|&g| g == c).map(|i| (i + 0x80) as u8)
    }
}

/// ASCII stand-in for a glyph (used when the terminal cannot show it).
pub fn ascii_fallback(c: char) -> char {
    if c.is_ascii() {
        return c;
    }
    match c {
        '│' | '║' | '┤' | '╡' | '╢' | '╣' | '├' | '╞' | '╟' | '╠' => '|',
        '─' | '═' | '▬' => '-',
        '┐' | '└' | '┴' | '┬' | '┼' | '╖' | '╕' | '╗' | '╝' | '╜' | '╛' | '╚' | '╔' | '╩' | '╦'
        | '╬' | '╧' | '╨' | '╤' | '╥' | '╙' | '╘' | '╒' | '╓' | '╫' | '╪' | '┘' | '┌' => '+',
        '░' | '▒' => '#',
        '▓' | '█' | '▄' | '▀' | '▌' | '▐' | '■' => '#',
        '☺' | '☻' => 'o',
        '•' | '∙' | '·' | '◘' | '○' | '◙' => '*',
        '►' | '→' => '>',
        '◄' | '←' => '<',
        '↑' | '▲' => '^',
        '↓' | '▼' => 'v',
        '↕' | '↨' | '↔' => '|',
        'ü' | 'ù' | 'û' | 'ú' | 'µ' => 'u',
        'é' | 'ê' | 'ë' | 'è' | 'ε' => 'e',
        'â' | 'ä' | 'à' | 'å' | 'á' | 'ª' | 'α' => 'a',
        'ç' | '¢' => 'c',
        'Ç' => 'C',
        'ï' | 'î' | 'ì' | 'í' => 'i',
        'Ä' | 'Å' => 'A',
        'É' => 'E',
        'ô' | 'ö' | 'ò' | 'ó' | 'º' | '°' => 'o',
        'Ö' => 'O',
        'Ü' => 'U',
        'ñ' => 'n',
        'Ñ' => 'N',
        'ß' => 'B',
        '÷' => '/',
        '±' => '+',
        '≥' => '>',
        '≤' => '<',
        '≡' => '=',
        '«' => '<',
        '»' => '>',
        _ => '?',
    }
}

/// True when the terminal can be assumed to render UTF-8 box drawing.
pub fn terminal_is_utf8() -> bool {
    if std::env::var_os("MSDOS_ASCII").is_some() {
        return false;
    }
    let lang = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .unwrap_or_default()
        .to_ascii_lowercase();
    let utf8 = lang.contains("utf-8") || lang.contains("utf8");
    // A Linux VT ("linux") usually lacks most CP437 glyphs unless a Unicode console font is set;
    // honour UTF-8 locales there too, but allow MSDOS_ASCII to force the fallback.
    utf8
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cp437_roundtrip_upper_half() {
        let cp = CodePage::new(437);
        for b in 0x80..=0xFEu8 {
            assert_eq!(cp.encode(cp.glyph(b)), Some(b), "byte {b:02X}");
        }
        assert_eq!(cp.glyph(0xC9), '╔');
        assert_eq!(cp.glyph(0xDB), '█');
        assert_eq!(cp.glyph(0x01), '☺');
        assert_eq!(cp.encode('é'), Some(0x82));
    }
    #[test]
    fn cp850_differs() {
        let cp = CodePage::new(850);
        assert_eq!(cp.glyph(0x9B), 'ø');
        assert_eq!(cp.encode('ø'), Some(0x9B));
        assert_eq!(cp.glyph(0x41), 'A');
    }
    #[test]
    fn ascii_fallback_boxes() {
        assert_eq!(ascii_fallback('╔'), '+');
        assert_eq!(ascii_fallback('║'), '|');
        assert_eq!(ascii_fallback('═'), '-');
        assert_eq!(ascii_fallback('x'), 'x');
    }
}
