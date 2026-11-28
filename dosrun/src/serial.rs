//! Host serial ports (USB adapters) as COM1-COM4 through x86-realmode's 16550 model.
//! Ports are opened lazily, on the guest's first access, so starting `msdos` does not toggle
//! DTR (which resets many microcontroller boards).
use std::fs;
use std::path::{Path, PathBuf};
use x86_realmode::uart::{LineConfig, ModemStatus, SerialBackend};

/// Standard BIOS port bases and IRQ vectors (COM1/3 IRQ4 = INT 0Ch, COM2/4 IRQ3 = INT 0Bh).
pub const COM_BASES: [u16; 4] = [0x3F8, 0x2F8, 0x3E8, 0x2E8];
pub const COM_VECTORS: [u8; 4] = [0x0C, 0x0B, 0x0C, 0x0B];

/// USB serial devices, stable order: ttyACM before ttyUSB, then by number. Each with its
/// /dev/serial/by-id alias when present.
pub fn enumerate() -> Vec<(PathBuf, Option<String>)> {
    let mut devs: Vec<(u8, u32, PathBuf)> = Vec::new();
    if let Ok(rd) = fs::read_dir("/dev") {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            for (k, prefix) in [(0u8, "ttyACM"), (1u8, "ttyUSB")] {
                if let Some(num) = n.strip_prefix(prefix).and_then(|s| s.parse::<u32>().ok()) {
                    devs.push((k, num, e.path()));
                }
            }
        }
    }
    devs.sort();
    let mut by_id: Vec<(PathBuf, String)> = Vec::new();
    if let Ok(rd) = fs::read_dir("/dev/serial/by-id") {
        for e in rd.flatten() {
            if let Ok(t) = fs::canonicalize(e.path()) {
                by_id.push((t, e.file_name().to_string_lossy().into_owned()));
            }
        }
    }
    devs.into_iter()
        .map(|(_, _, p)| {
            let alias = by_id.iter().find(|(t, _)| *t == p).map(|(_, n)| n.clone());
            (p, alias)
        })
        .collect()
}

/// A tty device behind a UART.
pub struct TtySerial {
    pub path: PathBuf,
    fd: i32,
    failed: bool,
    cfg: Option<LineConfig>,
    lines: (bool, bool),
}

fn baud_const(b: u32) -> libc::speed_t {
    match b {
        0..=75 => libc::B75,
        76..=110 => libc::B110,
        111..=150 => libc::B150,
        151..=300 => libc::B300,
        301..=600 => libc::B600,
        601..=1200 => libc::B1200,
        1201..=2400 => libc::B2400,
        2401..=4800 => libc::B4800,
        4801..=9600 => libc::B9600,
        9601..=19200 => libc::B19200,
        19201..=38400 => libc::B38400,
        38401..=57600 => libc::B57600,
        _ => libc::B115200,
    }
}

impl TtySerial {
    pub fn new(path: &Path) -> TtySerial {
        TtySerial { path: path.to_path_buf(), fd: -1, failed: false, cfg: None, lines: (false, false) }
    }

    fn ensure_open(&mut self) -> bool {
        if self.fd >= 0 {
            return true;
        }
        if self.failed {
            return false;
        }
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(self.path.as_os_str().as_bytes()).unwrap_or_default();
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK) };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("\r\nmsdos: cannot open {}: {} (is your user in the 'dialout' group?)\r", self.path.display(), err);
            self.failed = true;
            return false;
        }
        self.fd = fd;
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut t) == 0 {
                libc::cfmakeraw(&mut t);
                t.c_cflag |= libc::CLOCAL | libc::CREAD;
                t.c_cflag &= !libc::CRTSCTS;
                libc::cfsetspeed(&mut t, libc::B9600);
                libc::tcsetattr(fd, libc::TCSANOW, &t);
            }
        }
        if let Some(c) = self.cfg {
            self.apply(c);
        }
        let (d, r) = self.lines;
        self.apply_lines(d, r);
        true
    }

    fn apply(&mut self, c: LineConfig) {
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(self.fd, &mut t) != 0 {
                return;
            }
            t.c_cflag &= !(libc::CSIZE | libc::PARENB | libc::PARODD | libc::CSTOPB);
            t.c_cflag |= match c.data_bits {
                5 => libc::CS5,
                6 => libc::CS6,
                7 => libc::CS7,
                _ => libc::CS8,
            };
            match c.parity {
                b'O' => t.c_cflag |= libc::PARENB | libc::PARODD,
                b'E' => t.c_cflag |= libc::PARENB,
                _ => {}
            }
            if c.stop_bits == 2 {
                t.c_cflag |= libc::CSTOPB;
            }
            libc::cfsetspeed(&mut t, baud_const(c.baud));
            libc::tcsetattr(self.fd, libc::TCSANOW, &t);
        }
    }

    fn apply_lines(&mut self, dtr: bool, rts: bool) {
        unsafe {
            let mut bits: libc::c_int = libc::TIOCM_DTR;
            libc::ioctl(self.fd, if dtr { libc::TIOCMBIS } else { libc::TIOCMBIC }, &mut bits);
            let mut bits: libc::c_int = libc::TIOCM_RTS;
            libc::ioctl(self.fd, if rts { libc::TIOCMBIS } else { libc::TIOCMBIC }, &mut bits);
        }
    }
}

impl Drop for TtySerial {
    fn drop(&mut self) {
        if self.fd >= 0 {
            unsafe { libc::close(self.fd) };
        }
    }
}

impl SerialBackend for TtySerial {
    fn write_byte(&mut self, b: u8) {
        if self.ensure_open() {
            unsafe {
                let mut tries = 0;
                while libc::write(self.fd, &b as *const u8 as *const libc::c_void, 1) != 1 && tries < 100 {
                    libc::usleep(1000);
                    tries += 1;
                }
            }
        }
    }
    fn read_byte(&mut self) -> Option<u8> {
        if self.fd < 0 {
            return None;
        }
        let mut b = 0u8;
        let n = unsafe { libc::read(self.fd, &mut b as *mut u8 as *mut libc::c_void, 1) };
        if n == 1 {
            Some(b)
        } else {
            None
        }
    }
    fn configure(&mut self, cfg: LineConfig) {
        self.cfg = Some(cfg);
        if self.ensure_open() {
            self.apply(cfg);
        }
    }
    fn set_control(&mut self, dtr: bool, rts: bool) {
        self.lines = (dtr, rts);
        if self.ensure_open() {
            self.apply_lines(dtr, rts);
        }
    }
    fn set_break(&mut self, on: bool) {
        if self.ensure_open() {
            unsafe {
                libc::ioctl(self.fd, if on { libc::TIOCSBRK } else { libc::TIOCCBRK });
            }
        }
    }
    fn modem_status(&mut self) -> ModemStatus {
        if !self.ensure_open() {
            return ModemStatus::default();
        }
        let mut bits: libc::c_int = 0;
        unsafe {
            libc::ioctl(self.fd, libc::TIOCMGET, &mut bits);
        }
        ModemStatus {
            cts: bits & libc::TIOCM_CTS != 0,
            dsr: bits & libc::TIOCM_DSR != 0,
            ri: bits & libc::TIOCM_RI != 0,
            dcd: bits & libc::TIOCM_CAR != 0,
        }
    }
}
