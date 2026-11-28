//! Terminal side: raw mode, video RAM shadow-buffer renderer, teletype stream output.
use crate::cp437::{ascii_fallback, CodePage};
use std::io::Write;

/// Puts a tty into raw mode and restores it on drop (also on panic unwind).
pub struct RawMode {
    fd: i32,
    saved: libc::termios,
}

impl RawMode {
    pub fn enable(fd: i32) -> Option<RawMode> {
        unsafe {
            if libc::isatty(fd) != 1 {
                return None;
            }
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut t) != 0 {
                return None;
            }
            let saved = t;
            libc::cfmakeraw(&mut t);
            t.c_oflag |= libc::OPOST | libc::ONLCR;
            t.c_cc[libc::VMIN] = 0;
            t.c_cc[libc::VTIME] = 0;
            libc::tcsetattr(fd, libc::TCSANOW, &t);
            Some(RawMode { fd, saved })
        }
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSANOW, &self.saved);
        }
    }
}

/// Terminal size (cols, rows), default 80x25.
pub fn term_size() -> (u16, u16) {
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_col > 0 && ws.ws_row > 0 {
            return (ws.ws_col, ws.ws_row);
        }
    }
    (80, 25)
}

const ANSI: [u8; 8] = [0, 4, 2, 6, 1, 5, 3, 7];

/// SGR sequence for a PC text attribute.
pub fn sgr(attr: u8, blink_as_bright_bg: bool) -> String {
    let fg = attr & 0x0F;
    let bg = (attr >> 4) & 0x07;
    let blink = attr & 0x80 != 0;
    let mut s = String::from("\x1b[0");
    if fg & 8 != 0 {
        s += &format!(";{}", 90 + ANSI[(fg & 7) as usize]);
    } else {
        s += &format!(";{}", 30 + ANSI[fg as usize]);
    }
    if blink && blink_as_bright_bg {
        s += &format!(";{}", 100 + ANSI[bg as usize]);
    } else {
        s += &format!(";{}", 40 + ANSI[bg as usize]);
        if blink {
            s += ";5";
        }
    }
    s.push('m');
    s
}

/// Full-screen renderer: keeps a shadow copy of the 80x25 text page and sends only changes.
pub struct Screen {
    shadow: Vec<u16>,
    pub cp: CodePage,
    pub utf8: bool,
    pub blink_bright: bool,
    cursor: (u8, u8),
    cursor_visible: bool,
    size: (u16, u16),
    force: bool,
}

impl Screen {
    pub fn new(cp: CodePage, utf8: bool) -> Screen {
        Screen { shadow: vec![0xFFFF; 80 * 25], cp, utf8, blink_bright: false, cursor: (255, 255), cursor_visible: true, size: term_size(), force: true }
    }
    pub fn resized(&mut self) {
        self.size = term_size();
        self.force = true;
    }
    fn glyph(&self, b: u8) -> char {
        let g = self.cp.glyph(b);
        if self.utf8 { g } else { ascii_fallback(g) }
    }
    /// Diff `cells` (char|attr<<8, 80x25) against the shadow and write the changes.
    pub fn render(&mut self, cells: &[u16], cursor: (u8, u8), cursor_visible: bool, out: &mut impl Write) {
        let (cols, rows) = self.size;
        let ox = if cols > 80 { (cols - 80) / 2 } else { 0 };
        let oy = 0u16;
        let vis_cols = cols.min(80) as usize;
        let vis_rows = rows.min(25) as usize;
        let mut s = String::new();
        if self.force {
            s += "\x1b[0m\x1b[2J";
            self.shadow.iter_mut().for_each(|c| *c = 0xFFFF);
            self.force = false;
        }
        let mut cur_attr: Option<u8> = None;
        let mut pos: Option<(usize, usize)> = None;
        for r in 0..vis_rows {
            for c in 0..vis_cols {
                let i = r * 80 + c;
                let cell = cells[i];
                if self.shadow[i] == cell {
                    continue;
                }
                self.shadow[i] = cell;
                if pos != Some((r, c)) {
                    s += &format!("\x1b[{};{}H", r as u16 + 1 + oy, c as u16 + 1 + ox);
                }
                let attr = (cell >> 8) as u8;
                if cur_attr != Some(attr) {
                    s += &sgr(attr, self.blink_bright);
                    cur_attr = Some(attr);
                }
                s.push(self.glyph(cell as u8));
                pos = Some((r, c + 1));
            }
        }
        let moved = cursor != self.cursor || !s.is_empty();
        if moved || cursor_visible != self.cursor_visible {
            if cur_attr.is_some() {
                s += "\x1b[0m";
            }
            let (cr, cc) = (cursor.0.min(24) as u16, cursor.1.min(79) as u16);
            s += &format!("\x1b[{};{}H", cr + 1 + oy, cc + 1 + ox);
            s += if cursor_visible { "\x1b[?25h" } else { "\x1b[?25l" };
            self.cursor = cursor;
            self.cursor_visible = cursor_visible;
        }
        if !s.is_empty() {
            let _ = out.write_all(s.as_bytes());
            let _ = out.flush();
        }
    }
    /// Leave the screen usable for the next program (after logout / exit).
    pub fn finish(&mut self, out: &mut impl Write) {
        let rows = self.size.1.min(25);
        let _ = write!(out, "\x1b[0m\x1b[?25h\x1b[{};1H\r\n", rows);
        let _ = out.flush();
    }
}

/// Teletype stream: DOS console bytes to UTF-8 with control semantics (for pipes, ssh without a
/// tty, and `-c`).
pub struct Stream {
    pub cp: CodePage,
    pub utf8: bool,
    pending: Vec<u8>,
}

impl Stream {
    pub fn new(cp: CodePage, utf8: bool) -> Stream {
        Stream { cp, utf8, pending: Vec::new() }
    }
    pub fn put(&mut self, b: u8) {
        match b {
            0x0D => {} // CR: DOS sends CR LF; emit LF only (terminal adds CR via ONLCR / pipes want LF)
            0x0A => self.pending.push(b'\n'),
            0x07 | 0x08 | 0x09 => self.pending.push(b),
            0x00 => {}
            _ => {
                let g = self.cp.glyph(b);
                let g = if self.utf8 { g } else { ascii_fallback(g) };
                let mut tmp = [0u8; 4];
                self.pending.extend_from_slice(g.encode_utf8(&mut tmp).as_bytes());
            }
        }
    }
    pub fn flush(&mut self, out: &mut impl Write) {
        if !self.pending.is_empty() {
            let _ = out.write_all(&self.pending);
            let _ = out.flush();
            self.pending.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sgr_colors() {
        assert_eq!(sgr(0x07, false), "\x1b[0;37;40m");
        assert_eq!(sgr(0x1F, false), "\x1b[0;97;44m");
        assert_eq!(sgr(0x9E, false), "\x1b[0;93;44;5m");
        assert_eq!(sgr(0x9E, true), "\x1b[0;93;104m");
    }
    #[test]
    fn stream_translates() {
        let mut s = Stream::new(CodePage::new(437), true);
        for b in b"A\xC9\xCD\r\n" {
            s.put(*b);
        }
        let mut v = Vec::new();
        s.flush(&mut v);
        assert_eq!(String::from_utf8(v).unwrap(), "A╔═\n");
    }
}
