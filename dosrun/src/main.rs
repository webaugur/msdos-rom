//! `msdos`: run the MS-DOS 4.00 built by this repo in the terminal, on x86-realmode's HLE BIOS.
//! See ../README.md (section "msdos CLI") for usage.
mod cp437;
mod keys;
mod redir;
mod serial;
mod term;

use cp437::{terminal_is_utf8, CodePage};
use keys::{Key, KeyDecoder};
use redir::Redir;
use serial::{TtySerial, COM_BASES, COM_VECTORS};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{Duration, Instant};
use term::{RawMode, Screen, Stream};
use x86_realmode::bios::layout::{BDA_SEG, STOP_EXIT};
use x86_realmode::bios::{load_option_rom, PcBus, Bios, BiosConfig, BiosHost, DiskBackend, ImageDisk, RtcTime};
use x86_realmode::uart::{int14, Uart16550};
use x86_realmode::{BusyWait, Cpu, CpuModel, FlatMemory, HookAction, Hooks, IntAction, IoBus, Machine, Stop};

const EXIT_TAG: u32 = 0xD05E_0000;
/// Reserved block above DOS memory (mem_kb = 639): environment at +0, command tail at +300h.
const RESV_SEG: u16 = 0x9FC0;

static SIG_WINCH: AtomicBool = AtomicBool::new(false);
static SIG_TERM: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_signal(sig: libc::c_int) {
    if sig == libc::SIGWINCH {
        SIG_WINCH.store(true, Ordering::SeqCst);
    } else {
        SIG_TERM.store(sig, Ordering::SeqCst);
    }
}

type Uarts = Rc<RefCell<Vec<Option<Uart16550<TtySerial>>>>>;

/// I/O bus: the four COM port windows; everything else floats.
struct PortIo {
    uarts: Uarts,
}

impl IoBus for PortIo {
    fn in8(&mut self, port: u16) -> u8 {
        for (i, b) in COM_BASES.iter().enumerate() {
            if (*b..*b + 8).contains(&port) {
                if let Some(u) = self.uarts.borrow_mut()[i].as_mut() {
                    return u.read(port - b);
                }
            }
        }
        0xFF
    }
    fn out8(&mut self, port: u16, v: u8) {
        for (i, b) in COM_BASES.iter().enumerate() {
            if (*b..*b + 8).contains(&port) {
                if let Some(u) = self.uarts.borrow_mut()[i].as_mut() {
                    u.write(port - b, v);
                }
            }
        }
    }
}

/// Motherboard devices (PIT, PIC, PPI, CGA/MDA status, DMA) with the COM ports behind them.
/// The 8253 is kept in step with wall-clock time at every timer port access, so PIT-timed
/// benchmarks (TOPBENCH's ZTIMER) measure real elapsed time of the emulated code.
struct Bus {
    pc: PcBus<PortIo>,
    t0: Instant,
    synced: u64,
}

impl Bus {
    /// Advance the PIT to "now"; `minus` input ticks are left for the model's own read step.
    fn sync(&mut self, minus: u64) {
        let total = (self.t0.elapsed().as_nanos() * 1_193_182 / 1_000_000_000) as u64;
        let delta = total.saturating_sub(self.synced);
        if delta > minus {
            self.pc.pit.advance((delta - minus).min(u32::MAX as u64) as u32);
        }
        self.synced += delta.max(minus);
    }
}

impl IoBus for Bus {
    fn in8(&mut self, port: u16) -> u8 {
        if (0x40..=0x42).contains(&port) {
            self.sync(0);
        }
        self.pc.in8(port)
    }
    fn out8(&mut self, port: u16, v: u8) {
        if port == 0x43 {
            // a counter-latch command makes the model step READ_STEP ticks itself
            let latch = v & 0x30 == 0 && v >> 6 != 3;
            self.sync(if latch { x86_realmode::bios::Pit8253::READ_STEP as u64 } else { 0 });
        }
        self.pc.out8(port, v)
    }
}

struct Host {
    keys: VecDeque<(u8, u8)>,
    stream: Option<Stream>,
    floppy: Option<ImageDisk>,
    uarts: Uarts,
}

impl BiosHost for Host {
    fn put_char(&mut self, c: u8) {
        if let Some(s) = self.stream.as_mut() {
            s.put(c);
        }
    }
    fn poll_key(&mut self) -> Option<(u8, u8)> {
        None // keys are moved into the BDA buffer by `feed_keys`, only while it has room
    }
    fn rtc(&mut self) -> Option<RtcTime> {
        let tm = local_tm();
        Some(RtcTime { year: (tm.tm_year + 1900) as u16, month: (tm.tm_mon + 1) as u8, day: tm.tm_mday as u8, hour: tm.tm_hour as u8, minute: tm.tm_min as u8, second: tm.tm_sec as u8 })
    }
    fn ticks_now(&mut self) -> u32 {
        let tm = local_tm();
        let secs = tm.tm_hour as u64 * 3600 + tm.tm_min as u64 * 60 + tm.tm_sec as u64;
        (secs * 1_193_180 / 65536) as u32
    }
    fn disk(&mut self, drive: u8) -> Option<&mut dyn DiskBackend> {
        if drive == 0 {
            self.floppy.as_mut().map(|d| d as &mut dyn DiskBackend)
        } else {
            None
        }
    }
    fn serial(&mut self, cpu: &mut Cpu, port: u8) -> bool {
        match self.uarts.borrow_mut().get_mut(port as usize).and_then(|u| u.as_mut()) {
            Some(u) => int14(cpu, u),
            None => false,
        }
    }
}

fn local_tm() -> libc::tm {
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    }
}

#[derive(Default)]
struct Opts {
    command: Option<String>,
    quiet: bool,
    verbose: bool,
    image: Option<PathBuf>,
    roms: Vec<PathBuf>,
    drives: Vec<(char, PathBuf, bool)>,
    no_default_drives: bool,
    all_ro: bool,
    coms: Vec<(usize, Option<PathBuf>)>,
    no_serial: bool,
    stream: bool,
    codepage: u16,
    ascii: bool,
    blink_bright: bool,
    blink: bool,
    extra_path: Vec<String>,
    motd: Vec<String>,
    start_drive: Option<char>,
}

const USAGE: &str = "usage: msdos [options] [-c COMMAND]
  -c CMD            run one DOS command (COMMAND /C) and exit with its status
  -q                quiet: no banner or drive/port mapping
  -v                print the mapping even with -c or without a terminal
  --image FILE      DOS boot floppy image (default: search share/msdos/msdos.img)
  --rom FILE...     boot from option ROM chunk(s) instead of a floppy image
  --drive X=DIR[:ro] map host DIR as drive X: (repeatable; X=none removes it)
  --no-default-drives   do not map H: (home) and D: (~/Documents)
  --ro              map every host drive read-only
  --com N=DEV       COMn = DEV (e.g. --com 1=/dev/ttyUSB1); --com N=none disables
  --no-serial       no COM ports
  --path DIR        append DIR to the DOS PATH (e.g. --path T:\\)
  --motd TEXT       extra banner line (repeatable)
  --cd X            start in drive X: (default H: when mapped, else A:)
  --stream          line-mode output even on a terminal
  --codepage N      437 (default) or 850
  --ascii           ASCII-only output (for terminals without Unicode fonts)
  --blink           let attribute bit 7 blink (SGR 5) when DOS enables blinking
  --blink-bright    show attribute bit 7 as a bright background (default)
Login shell: argv0 '-msdos' or 'msdos -c CMD' (as used by sshd) are supported.";

fn parse_args() -> Result<Opts, String> {
    let mut o = Opts { codepage: 437, ..Default::default() };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    let need = |i: &mut usize| -> Result<String, String> {
        *i += 1;
        args.get(*i).cloned().ok_or_else(|| format!("missing value for {}", args[*i - 1]))
    };
    while i < args.len() {
        let a = args[i].clone();
        match a.as_str() {
            "-c" => {
                // POSIX shells: everything after -c is the command (sshd passes one string).
                let rest = args[i + 1..].join(" ");
                o.command = Some(rest);
                break;
            }
            "-l" | "--login" | "-i" => {}
            "-q" | "--quiet" => o.quiet = true,
            "-v" | "--verbose" => o.verbose = true,
            "--image" => o.image = Some(need(&mut i)?.into()),
            "--rom" => {
                while i + 1 < args.len() && !args[i + 1].starts_with('-') {
                    i += 1;
                    o.roms.push(args[i].clone().into());
                }
            }
            "--drive" => {
                let v = need(&mut i)?;
                let (l, p) = v.split_once('=').ok_or("--drive wants X=DIR")?;
                let letter = l.chars().next().ok_or("bad drive letter")?.to_ascii_uppercase();
                if !('C'..='Z').contains(&letter) {
                    return Err(format!("drive letter {letter}: must be C-Z"));
                }
                let (p, ro) = match p.strip_suffix(":ro") {
                    Some(p) => (p, true),
                    None => (p, false),
                };
                o.drives.retain(|d| d.0 != letter);
                o.drives.push((letter, p.into(), ro));
            }
            "--no-default-drives" => o.no_default_drives = true,
            "--ro" | "--read-only" => o.all_ro = true,
            "--com" => {
                let v = need(&mut i)?;
                let (n, p) = v.split_once('=').ok_or("--com wants N=DEV")?;
                let n: usize = n.trim_start_matches("COM").trim_start_matches("com").parse().map_err(|_| "bad COM number")?;
                if !(1..=4).contains(&n) {
                    return Err("COM number must be 1-4".into());
                }
                o.coms.push((n - 1, if p == "none" { None } else { Some(p.into()) }));
            }
            "--no-serial" => o.no_serial = true,
            "--stream" => o.stream = true,
            "--codepage" => o.codepage = need(&mut i)?.parse().map_err(|_| "bad code page")?,
            "--ascii" => o.ascii = true,
            "--blink-bright" => o.blink_bright = true,
            "--blink" => o.blink = true,
            "--path" => o.extra_path.push(need(&mut i)?),
            "--motd" => o.motd.push(need(&mut i)?),
            "--cd" => o.start_drive = need(&mut i)?.chars().next().map(|c| c.to_ascii_uppercase()),
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "--version" => {
                println!("msdos {} (MS-DOS 4.00 from microsoft/MS-DOS, x86-realmode HLE BIOS)", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            _ => return Err(format!("unknown option {a}\n{USAGE}")),
        }
        i += 1;
    }
    Ok(o)
}

fn find_image(o: &Opts) -> Result<PathBuf, String> {
    if let Some(p) = &o.image {
        return Ok(p.clone());
    }
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Some(x) = std::env::var_os("MSDOS_IMAGE") {
        cands.push(x.into());
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match std::env::var_os("XDG_DATA_HOME") {
        Some(x) => cands.push(PathBuf::from(x).join("msdos/msdos.img")),
        None => {
            if let Some(h) = &home {
                cands.push(h.join(".local/share/msdos/msdos.img"));
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(prefix) = exe.parent().and_then(|p| p.parent()) {
            cands.push(prefix.join("share/msdos/msdos.img"));
        }
    }
    cands.push("/usr/local/share/msdos/msdos.img".into());
    cands.push("/usr/share/msdos/msdos.img".into());
    cands.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../images/msdos.img"));
    cands.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../out/msdos.img"));
    for c in &cands {
        if c.is_file() {
            return Ok(c.clone());
        }
    }
    Err(format!(
        "msdos: no DOS image found; looked in:\n{}\nbuild it with `make image` (or pass --image FILE)",
        cands.iter().map(|c| format!("  {}", c.display())).collect::<Vec<_>>().join("\n")
    ))
}

/// Glue between the machine and the BIOS, redirector and shell control.
struct Glue {
    bios: Bios<Host>,
    redir: Redir,
    shell_started: bool,
    exec_psp: Option<u16>,
    shell_psp: Option<u16>,
    last_child_code: u8,
    tail: Vec<u8>,
    env: Vec<u8>,
    start_drive: Option<u8>,
    banner: Vec<String>,
    logo: Vec<String>,
    screen_banner: bool,
    idle_polls: u32,
    input: Input,
    tick: Duration,
    last_tick: Instant,
}

struct Input {
    fd: i32,
    decoder: KeyDecoder,
    cp: CodePage,
    eof: bool,
    esc_at: Option<Instant>,
    breaks: u32,
    enabled: bool,
}

impl Input {
    /// Read whatever is available within `timeout_ms`; decoded keys go to `out`.
    fn pump(&mut self, timeout_ms: i32, out: &mut VecDeque<(u8, u8)>) {
        if self.eof || !self.enabled {
            if timeout_ms > 0 {
                std::thread::sleep(Duration::from_millis(timeout_ms as u64));
            }
            return;
        }
        let mut pfd = libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 };
        let r = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        let mut flush = false;
        if r > 0 {
            let mut buf = [0u8; 256];
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n <= 0 {
                if n == 0 || pfd.revents & (libc::POLLHUP | libc::POLLERR) != 0 {
                    self.eof = true;
                    flush = true;
                }
            } else {
                let ks = self.decoder.feed(&buf[..n as usize], &self.cp, false);
                self.push(ks, out);
                if buf[..n as usize].contains(&0x1B) {
                    self.esc_at = Some(Instant::now());
                }
            }
        } else if self.esc_at.map(|t| t.elapsed() > Duration::from_millis(40)).unwrap_or(false) {
            flush = true;
        }
        if flush {
            self.esc_at = None;
            let ks = self.decoder.feed(b"", &self.cp, true);
            self.push(ks, out);
        }
    }
    fn push(&mut self, ks: Vec<Key>, out: &mut VecDeque<(u8, u8)>) {
        for k in ks {
            match k {
                Key::Pc(s, a) => out.push_back((s, a)),
                Key::Break => self.breaks += 1,
            }
        }
    }
}

impl Glue {
    /// Timer: the 8253 runs on wall-clock time, so PIT-based benchmarks (TOPBENCH, ZTIMER)
    /// measure real elapsed time; IRQ 0 follows channel 0's programmed period.
    fn service_timer(&mut self, m: &mut Machine<FlatMemory, Bus>) {
        m.io.sync(0);
        let period = match (m.io.pc.pit.is_running(0), m.io.pc.pit.reload(0)) {
            (true, 0) | (false, _) => 65536u64,
            (true, n) => n as u64,
        };
        self.tick = Duration::from_nanos(period * 1_000_000_000 / 1_193_182);
        while self.last_tick.elapsed() >= self.tick {
            self.last_tick += self.tick;
            if m.io.pc.pic.imr & 1 == 0 {
                self.bios.tick(m);
            }
            if self.last_tick.elapsed() > self.tick * 20 {
                self.last_tick = Instant::now();
            }
        }
    }

    fn setup_shell(&mut self, m: &mut Machine<FlatMemory, Bus>) {
        self.shell_started = true;
        let dbg = std::env::var_os("MSDOS_DEBUG").is_some();
        if dbg {
            let (ds, dx) = (m.cpu.ds(), m.cpu.dx());
            let name: Vec<u8> = (0..64).map(|i| m.read8(ds, dx + i)).take_while(|b| *b != 0).collect();
            let (es, bx) = (m.cpu.es(), m.cpu.bx());
            let (to, ts) = (m.read16(es, bx + 2), m.read16(es, bx + 4));
            let tl = m.read8(ts, to);
            let t: Vec<u8> = (0..tl as u16 + 1).map(|i| m.read8(ts, to + 1 + i)).collect();
            eprintln!("[msdos] EXEC {:?} env={:04x} tail={:?} cmd_drive_cfg={:?}", String::from_utf8_lossy(&name), m.read16(es, bx), String::from_utf8_lossy(&t), self.start_drive);
            if std::env::var_os("MSDOS_NOPATCH").is_some() {
                return;
            }
        }
        if self.redir.mapped_count() > 0 {
            if !self.redir.attach(m) {
                self.banner.push("msdos: warning: unexpected DOS kernel layout; host drives unavailable".into());
            } else if let Some(i) = self.redir.drives.iter().enumerate().rev().find(|(_, d)| d.is_some()).map(|(i, _)| i) {
                if i >= self.redir.ncds {
                    let msg = format!("msdos: this DOS image has LASTDRIVE={}; host drives past it are unavailable", (b'A' + self.redir.ncds as u8 - 1) as char);
                    self.banner.push(msg.clone());
                    if !self.screen_banner {
                        eprintln!("{msg}");
                    }
                }
            }
        }
        // Environment and command tail in the reserved block; patch SYSINIT's EXEC block.
        for (i, b) in self.env.iter().enumerate() {
            m.write8(RESV_SEG, i as u16, *b);
        }
        for (i, b) in self.tail.iter().enumerate() {
            m.write8(RESV_SEG, 0x300 + i as u16, *b);
        }
        let (es, bx) = (m.cpu.es(), m.cpu.bx());
        m.write16(es, bx, RESV_SEG);
        m.write16(es, bx + 2, 0x300);
        m.write16(es, bx + 4, RESV_SEG);
        self.exec_psp = Some(self.cur_psp(m));
        if self.screen_banner {
            write_banner_to_screen(m, &self.logo, &self.banner);
        }
    }
    fn cur_psp(&self, m: &mut Machine<FlatMemory, Bus>) -> u16 {
        let seg = m.read16(0, 0x21 * 4 + 2);
        m.read16(seg, redir::SDA + redir::SDA_PSP)
    }
}

/// Parse a logo.txt line: cells written as \x02 + attr hex + char hex.
fn logo_cells(line: &str) -> Vec<(u8, u8)> {
    line.split('\u{2}').filter(|c| c.len() >= 4).map(|c| (u8::from_str_radix(&c[0..2], 16).unwrap_or(7), u8::from_str_radix(&c[2..4], 16).unwrap_or(b' '))).collect()
}

/// Clear the text screen and draw the banner: the wizard on the left, text to its right
/// (or below it when the logo is absent).
fn write_banner_to_screen(m: &mut Machine<FlatMemory, Bus>, logo: &[String], text: &[String]) {
    let seg = if m.read8(BDA_SEG, 0x49) == 7 { 0xB000 } else { 0xB800 };
    for i in 0..2000u16 {
        m.write16(seg, i * 2, 0x0720);
    }
    let cp = CodePage::new(437);
    let mut logo_w = 0u16;
    for (row, l) in logo.iter().enumerate().take(20) {
        for (col, (attr, ch)) in logo_cells(l).into_iter().enumerate().take(40) {
            m.write16(seg, (row as u16 * 80 + col as u16) * 2, (attr as u16) << 8 | ch as u16);
            logo_w = logo_w.max(col as u16 + 1);
        }
    }
    let (x0, y0) = if logo_w > 0 { (logo_w + 2, 3u16) } else { (0, 0) };
    let mut row = y0;
    for l in text {
        let (attr, t) = match l.strip_prefix('\u{1}') {
            Some(rest) => (0x0Bu16, rest),
            None => (0x07u16, l.as_str()),
        };
        // wrap long lines into the space right of the logo
        let chars: Vec<u8> = t.chars().map(|c| cp.encode(c).unwrap_or(b'?')).collect();
        let width = (80 - x0) as usize;
        for chunk in chars.chunks(width.max(1)).take(3) {
            if row >= 24 {
                break;
            }
            for (i, c) in chunk.iter().enumerate() {
                m.write16(seg, (row * 80 + x0 + i as u16) * 2, attr << 8 | *c as u16);
            }
            row += 1;
        }
        if chars.is_empty() {
            row += 1;
        }
    }
    let end = (logo.len() as u16).max(row).min(23) + 1;
    m.write16(BDA_SEG, 0x50, end << 8);
}

/// The logo as ANSI colour text for line-mode terminals.
fn logo_ansi(logo: &[String], cp: &CodePage, utf8: bool) -> String {
    let mut s = String::new();
    for l in logo {
        let mut last = None;
        for (attr, ch) in logo_cells(l) {
            if last != Some(attr) {
                s += &term::sgr(attr, false);
                last = Some(attr);
            }
            let g = cp.glyph(ch);
            s.push(if utf8 { g } else { cp437::ascii_fallback(g) });
        }
        s += "\x1b[0m\n";
    }
    s
}

impl Hooks<FlatMemory, Bus> for Glue {
    fn interrupt(&mut self, m: &mut Machine<FlatMemory, Bus>, v: u8) -> IntAction {
        match v {
            0x10 if m.cpu.ax() == 0x1003 => {
                // toggle intensity/blinking: record it in the BDA CRT mode-select byte
                let b = m.read8(BDA_SEG, 0x65);
                let b = if m.cpu.bl() & 1 != 0 { b | 0x20 } else { b & !0x20 };
                m.write8(BDA_SEG, 0x65, b);
                IntAction::Handled
            }
            0x2F if m.cpu.ah() == 0x11 => {
                if self.redir.int2f(m) {
                    IntAction::Handled
                } else {
                    IntAction::Chain
                }
            }
            0x21 => {
                let ax = m.cpu.ax();
                if !self.shell_started {
                    if ax == 0x4B00 {
                        self.setup_shell(m);
                    }
                    return IntAction::Chain;
                }
                if self.shell_psp.is_none() {
                    let p = self.cur_psp(m);
                    if Some(p) != self.exec_psp {
                        self.shell_psp = Some(p);
                        // Default drive switches once COMMAND.COM runs (SYSINIT loads it from A:).
                        if let (Some(d), true) = (self.start_drive, self.redir.dos_seg != 0 && (self.start_drive.unwrap_or(0) as usize) < self.redir.ncds) {
                            m.write8(self.redir.dos_seg, redir::SDA + redir::SDA_CURDRV, d);
                        }
                    }
                }
                if m.cpu.ah() == 0x4C {
                    let p = self.cur_psp(m);
                    if Some(p) == self.shell_psp {
                        let code = if m.cpu.al() != 0 { m.cpu.al() } else { self.last_child_code };
                        return IntAction::Stop(EXIT_TAG | code as u32);
                    }
                    self.last_child_code = m.cpu.al();
                }
                IntAction::Chain
            }
            0x16 => {
                let ah = m.cpu.ah();
                if ah == 0x01 || ah == 0x11 {
                    let head = m.read16(BDA_SEG, 0x1A);
                    let tail = m.read16(BDA_SEG, 0x1C);
                    if head == tail && self.bios.host.keys.is_empty() {
                        self.idle_polls += 1;
                        if self.idle_polls > 200 {
                            self.input.pump(5, &mut self.bios.host.keys);
                            feed_keys(self, m);
                            self.service_timer(m);
                        }
                    } else {
                        self.idle_polls = 0;
                    }
                }
                IntAction::Chain
            }
            _ => IntAction::Chain,
        }
    }
    fn trap(&mut self, m: &mut Machine<FlatMemory, Bus>, cs: u16, ip: u16) -> HookAction {
        self.bios.handle_trap(m, cs, ip)
    }
    fn busy_wait(&mut self, _m: &mut Machine<FlatMemory, Bus>, _cs: u16, _ip: u16, _n: u32) -> BusyWait {
        BusyWait::Skip
    }
}

/// sshd runs `shell -c "scp -t ..."` / sftp-server / rsync for file transfer; DOS cannot.
fn refuse_file_transfer(cmd: &str) -> bool {
    let first = cmd.split_whitespace().next().unwrap_or("");
    let base = first.rsplit('/').next().unwrap_or(first);
    matches!(base, "scp" | "sftp-server" | "rsync" | "internal-sftp" | "git-upload-pack" | "git-receive-pack" | "git-upload-archive")
}

fn main() {
    let argv0 = std::env::args().next().unwrap_or_default();
    let login = argv0.starts_with('-');
    let o = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("msdos: {e}");
            std::process::exit(2);
        }
    };
    std::process::exit(run(o, login));
}

fn run(o: Opts, _login: bool) -> i32 {
    if let Some(c) = &o.command {
        if refuse_file_transfer(c) {
            eprintln!("msdos: this account's shell is MS-DOS 4.00; file transfer ({}) is not supported.\nmsdos: use a different account or shell for scp/sftp/rsync.", c.split_whitespace().next().unwrap_or(""));
            return 1;
        }
    }
    let stdin_tty = unsafe { libc::isatty(0) == 1 };
    let stdout_tty = unsafe { libc::isatty(1) == 1 };
    let stderr_tty = unsafe { libc::isatty(2) == 1 };
    let term = std::env::var("TERM").unwrap_or_default();
    let dumb = term.is_empty() || term == "dumb";
    let full_screen = o.command.is_none() && stdout_tty && stdin_tty && !o.stream && !dumb;
    let utf8 = !o.ascii && terminal_is_utf8();
    let cp = CodePage::new(o.codepage);

    // Drives
    let mut redir = Redir::new();
    let home = std::env::var_os("HOME").map(PathBuf::from).or_else(|| unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if pw.is_null() {
            None
        } else {
            Some(PathBuf::from(std::ffi::CStr::from_ptr((*pw).pw_dir).to_string_lossy().into_owned()))
        }
    });
    let mut drives: Vec<(char, PathBuf, bool)> = Vec::new();
    if !o.no_default_drives {
        if let Some(h) = &home {
            drives.push(('H', h.clone(), false));
            let docs = h.join("Documents");
            if docs.is_dir() {
                drives.push(('D', docs, false));
            }
        }
    }
    for d in &o.drives {
        drives.retain(|x| x.0 != d.0);
        if d.1.as_os_str() != "none" {
            drives.push(d.clone());
        }
    }
    drives.sort_by_key(|d| d.0);
    let mut mapping: Vec<String> = Vec::new();
    for (l, p, ro) in &drives {
        if !p.is_dir() {
            mapping.push(format!("{l}:  (skipped: {} is not a directory)", p.display()));
            continue;
        }
        let ro = *ro || o.all_ro;
        redir.map(*l, p.clone(), ro);
        mapping.push(format!("{l}:  {}{}", p.display(), if ro { "  (read-only)" } else { "" }));
    }

    // Serial
    let mut ports: Vec<Option<(PathBuf, Option<String>)>> = vec![None; 4];
    if !o.no_serial {
        for (i, d) in serial::enumerate().into_iter().take(4).enumerate() {
            ports[i] = Some(d);
        }
        for (n, p) in &o.coms {
            ports[*n] = p.as_ref().map(|p| (p.clone(), None));
        }
    } else {
        for (n, p) in &o.coms {
            ports[*n] = p.as_ref().map(|p| (p.clone(), None));
        }
    }
    let uarts: Uarts = Rc::new(RefCell::new((0..4).map(|_| None).collect()));
    let mut com_cfg = [0u16; 4];
    for (i, p) in ports.iter().enumerate() {
        if let Some((path, alias)) = p {
            uarts.borrow_mut()[i] = Some(Uart16550::new(TtySerial::new(path)));
            com_cfg[i] = COM_BASES[i];
            mapping.push(format!("COM{}: {}{}", i + 1, path.display(), alias.as_ref().map(|a| format!("  ({a})")).unwrap_or_default()));
        }
    }

    // Image
    let image = if o.roms.is_empty() {
        match find_image(&o) {
            Ok(p) => Some(p),
            Err(e) => {
                eprintln!("{e}");
                return 3;
            }
        }
    } else {
        None
    };
    let floppy = match &image {
        Some(p) => match std::fs::read(p).ok().and_then(ImageDisk::new) {
            Some(d) => Some(d),
            None => {
                eprintln!("msdos: cannot read DOS image {}", p.display());
                return 3;
            }
        },
        None => None,
    };

    // DOS environment and command tail
    let mut path = String::from("A:\\");
    for p in &o.extra_path {
        path.push(';');
        path.push_str(p);
    }
    let mut env = Vec::new();
    for v in ["COMSPEC=A:\\COMMAND.COM".to_string(), format!("PATH={path}"), "PROMPT=$P$G".to_string()] {
        env.extend_from_slice(v.as_bytes());
        env.push(0);
    }
    env.push(0);
    let tail_text = match &o.command {
        Some(c) => {
            let enc: Vec<u8> = c.chars().map(|ch| cp.encode(ch).unwrap_or(b'?')).collect();
            let mut t = b" /C ".to_vec();
            t.extend_from_slice(&enc);
            t
        }
        None => Vec::new(),
    };
    if tail_text.len() > 126 {
        eprintln!("msdos: command too long for COMMAND /C (max {} characters)", 126 - 4);
        return 2;
    }
    let mut tail = vec![tail_text.len() as u8];
    tail.extend_from_slice(&tail_text);
    tail.push(0x0D);

    let start_drive = match o.start_drive {
        Some('A') => None,
        Some(c) => drives.iter().any(|d| d.0 == c).then(|| c as u8 - b'A'),
        None => drives.iter().any(|d| d.0 == 'H').then_some(7),
    };

    // Banner
    let interactive = o.command.is_none();
    let show_banner = !o.quiet && interactive && stdout_tty;
    let mut banner: Vec<String> = Vec::new();
    if show_banner {
        banner.push(format!("\u{1}msdos {}: MS-DOS 4.00 from Microsoft's MIT source", env!("CARGO_PKG_VERSION")));
        banner.push("on the x86-realmode Rust BIOS".into());
        banner.push(String::new());
        for l in &o.motd {
            banner.push(l.clone());
        }
        banner.extend(mapping.iter().cloned());
        banner.push(String::new());
        banner.push("Type EXIT to leave.".into());
    } else if !o.quiet && (o.verbose || (stderr_tty && interactive)) {
        for l in &mapping {
            eprintln!("{l}");
        }
    }

    // Signals
    unsafe {
        for s in [libc::SIGWINCH, libc::SIGHUP, libc::SIGTERM, libc::SIGQUIT] {
            libc::signal(s, on_signal as *const () as libc::sighandler_t);
        }
        if !stdin_tty {
            libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        }
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }

    let raw = if stdin_tty { RawMode::enable(0) } else { None };
    let mut stdout = std::io::stdout();
    let mut screen = if full_screen {
        let mut s = Screen::new(cp.clone(), utf8);
        let _ = o.blink_bright;
        Some(s)
    } else {
        None
    };
    let stream = if full_screen { None } else { Some(Stream::new(cp.clone(), utf8)) };
    if !full_screen && show_banner {
        let _ = write!(stdout, "{}", logo_ansi(&logo_lines(), &cp, utf8));
        for l in &banner {
            let _ = writeln!(stdout, "{}", l.trim_start_matches('\u{1}'));
        }
    }

    let host = Host { keys: VecDeque::new(), stream, floppy, uarts: uarts.clone() };
    let cfg = BiosConfig { com: com_cfg, mem_kb: 639, floppies: if image.is_some() { 1 } else { 0 }, ..BiosConfig::default() };
    let mut glue = Glue {
        bios: Bios::new(host, cfg),
        redir,
        shell_started: false,
        exec_psp: None,
        shell_psp: None,
        last_child_code: 0,
        tail,
        env,
        start_drive,
        banner,
        logo: if show_banner { logo_lines() } else { Vec::new() },
        screen_banner: full_screen && show_banner,
        idle_polls: 0,
        tick: Duration::from_nanos(54_925_400),
        last_tick: Instant::now(),
        input: Input { fd: 0, decoder: KeyDecoder::new(), cp: cp.clone(), eof: false, esc_at: None, breaks: 0, enabled: true },
    };

    let mut m = Machine::new(CpuModel::I8086, FlatMemory::new(), Bus { pc: PcBus::new(PortIo { uarts: uarts.clone() }), t0: Instant::now(), synced: 0 });
    m.io.pc.configure(&glue.bios.cfg);
    // What a PC BIOS POST leaves in the 8259 mask: timer, keyboard, cascade/FDC enabled.
    m.io.pc.pic.imr = 0xB8;
    for (i, r) in o.roms.iter().enumerate() {
        let img = match std::fs::read(r) {
            Ok(x) => x,
            Err(e) => {
                eprintln!("msdos: {}: {e}", r.display());
                return 3;
            }
        };
        let seg = 0xC800 + (i * img.len() / 16) as u16;
        if let Err(e) = load_option_rom(&mut m, &img, Some(seg)) {
            eprintln!("msdos: {}: {e:?}", r.display());
            return 3;
        }
    }
    glue.bios.boot_hle(&mut m, 0);

    let mut last_render = Instant::now() - Duration::from_secs(1);
    let mut halted_eof_since: Option<Instant> = None;
    let mut sent_exit = false;
    let debug = std::env::var_os("MSDOS_DEBUG").is_some();
    let mut last_dbg = Instant::now();
    let code: i32 = loop {
        let stop = m.run(&mut glue, 20_000);
        let mut waiting = glue.idle_polls > 200;
        match stop {
            Stop::InstructionLimit => {}
            Stop::Halted => {
                let wait = glue.tick.saturating_sub(glue.last_tick.elapsed()).as_millis() as i32;
                let flush_ms = if full_screen && last_render.elapsed() > Duration::from_millis(15) { 0 } else { wait.max(1) };
                if let Some(s) = screen.as_mut() {
                    render(&mut m, s, &mut stdout, o.blink, false);
                    last_render = Instant::now();
                }
                if let Some(s) = glue.bios.host.stream.as_mut() {
                    s.flush(&mut stdout);
                }
                glue.input.pump(flush_ms.max(1).min(wait.max(1)), &mut glue.bios.host.keys);
                waiting = true;
            }
            Stop::Host(c) if c & 0xFFFF_0000 == EXIT_TAG => break (c & 0xFF) as i32,
            Stop::Host(c) if c == STOP_EXIT => break 0,
            other => {
                if let Some(mut s) = screen.take() { s.finish(&mut stdout); }
                if let Some(s) = glue.bios.host.stream.as_mut() {
                    s.flush(&mut stdout);
                }
                eprintln!("\r\nmsdos: emulation stopped: {other:?} at {:04X}:{:04X}\r", m.cpu.cs(), m.cpu.ip);
                break 70;
            }
        }
        glue.service_timer(&mut m);
        // input
        glue.input.pump(0, &mut glue.bios.host.keys);
        if glue.input.breaks > 0 {
            glue.input.breaks = 0;
            let f = m.read8(BDA_SEG, 0x71);
            m.write8(BDA_SEG, 0x71, f | 0x80);
            glue.bios.host.keys.push_back((0, 0));
            m.raise_irq(0x1B);
        }
        feed_keys(&mut glue, &mut m);
        // stdin closed while DOS waits for a key: leave the shell (interactive) or give up (-c)
        if waiting && glue.input.eof && glue.bios.host.keys.is_empty() {
            if o.command.is_none() {
                if !sent_exit {
                    for c in b"\rEXIT\r" {
                        glue.bios.host.keys.push_back((keys::scan_for_ascii(*c), *c));
                    }
                    sent_exit = true;
                }
            } else if !sent_exit {
                // DOS end-of-file on the console is Ctrl-Z (lets FIND, MORE, SORT finish)
                glue.bios.host.keys.push_back((0x2C, 0x1A));
                glue.bios.host.keys.push_back((0x1C, 0x0D));
                sent_exit = true;
            } else {
                let t = *halted_eof_since.get_or_insert_with(Instant::now);
                if t.elapsed() > Duration::from_secs(2) {
                    if let Some(s) = glue.bios.host.stream.as_mut() {
                        s.flush(&mut stdout);
                    }
                    eprintln!("\nmsdos: DOS is waiting for keyboard input but stdin is closed; giving up");
                    break 124;
                }
            }
        }
        // serial
        for (i, u) in uarts.borrow_mut().iter_mut().enumerate() {
            if let Some(u) = u {
                u.poll();
                if u.irq_pending() && m.io.pc.pic.imr & (1 << (COM_VECTORS[i] - 8)) == 0 {
                    m.raise_irq(COM_VECTORS[i]);
                }
            }
        }
        // output
        if last_render.elapsed() > Duration::from_millis(20) {
            if let Some(s) = screen.as_mut() {
                if SIG_WINCH.swap(false, Ordering::SeqCst) {
                    s.resized();
                }
                render(&mut m, s, &mut stdout, o.blink, false);
            }
            if let Some(s) = glue.bios.host.stream.as_mut() {
                s.flush(&mut stdout);
            }
            last_render = Instant::now();
        }
        if debug && last_dbg.elapsed() > Duration::from_secs(1) {
            last_dbg = Instant::now();
            eprintln!("[msdos] {:04X}:{:04X} instr={} halted={} idle={} ax={:04X} bx={:04X} cx={:04X} dx={:04X} ds={:04X} es={:04X}", m.cpu.cs(), m.cpu.ip, m.instructions, m.is_halted(), glue.idle_polls, m.cpu.ax(), m.cpu.bx(), m.cpu.cx(), m.cpu.dx(), m.cpu.ds(), m.cpu.es());
            let (cs, ip) = (m.cpu.cs(), m.cpu.ip);
            let bytes: Vec<String> = (0..48u16).map(|i| format!("{:02X}", m.read8(cs, ip.wrapping_sub(24).wrapping_add(i)))).collect();
            eprintln!("[msdos]   code@-24: {}", bytes.join(" "));
        }
        let sig = SIG_TERM.load(Ordering::SeqCst);
        if sig != 0 {
            break 128 + sig;
        }
    };
    if let Some(s) = screen.as_mut() {
        render(&mut m, s, &mut stdout, o.blink, true);
        s.finish(&mut stdout);
    }
    if let Some(s) = glue.bios.host.stream.as_mut() {
        s.flush(&mut stdout);
    }
    drop(raw);
    code
}

/// Move queued host keys into the BIOS keyboard buffer while it has room (15 keys).
fn feed_keys(glue: &mut Glue, m: &mut Machine<FlatMemory, Bus>) {
    let mut fed = false;
    while let Some(&(s, a)) = glue.bios.host.keys.front() {
        let head = m.read16(BDA_SEG, 0x1A);
        let tail = m.read16(BDA_SEG, 0x1C);
        let (start, end) = (m.read16(BDA_SEG, 0x80), m.read16(BDA_SEG, 0x82));
        let mut next = tail + 2;
        if next >= end {
            next = start;
        }
        if next == head {
            break;
        }
        glue.bios.host.keys.pop_front();
        m.write16(BDA_SEG, tail, (s as u16) << 8 | a as u16);
        m.write16(BDA_SEG, 0x1C, next);
        fed = true;
    }
    if fed {
        m.raise_irq(0x09);
    }
}

fn render(m: &mut Machine<FlatMemory, Bus>, s: &mut Screen, out: &mut impl Write, allow_blink: bool, flush: bool) {
    let mode = m.read8(BDA_SEG, 0x49);
    let seg = if mode == 7 { 0xB000 } else { 0xB800 };
    let page_off = m.read16(BDA_SEG, 0x4E);
    let page = m.read8(BDA_SEG, 0x62) as u16 & 7;
    let mut cells = vec![0u16; 2000];
    for (i, c) in cells.iter_mut().enumerate() {
        *c = m.read16(seg, page_off.wrapping_add(i as u16 * 2));
    }
    let cur = m.read16(BDA_SEG, 0x50 + page * 2);
    let shape = m.read16(BDA_SEG, 0x60);
    let visible = (shape >> 8) & 0x20 == 0;
    // BDA 0065h bit 5 = CGA blink enable (INT 10h AX=1003h). Blink is opt-in (--blink).
    s.blink_bright = !(allow_blink && m.read8(BDA_SEG, 0x65) & 0x20 != 0);
    let now = Instant::now();
    s.offer(&cells, ((cur >> 8) as u8, cur as u8), visible, now, out);
    if flush {
        s.flush_pending(now, out);
    }
}

/// Banner logo (generated by tools/mklogo.py into src/logo.txt, cells as \u{2}AACC).
fn logo_lines() -> Vec<String> {
    let src = include_str!("logo.txt");
    src.lines().filter(|l| !l.starts_with('#')).map(|l| l.to_string()).collect()
}
