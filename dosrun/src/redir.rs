//! Host directories as DOS network drives through the MS-DOS 4.00 redirector interface
//! (INT 2Fh AH=11h), the same hook MSCDEX and network redirectors use.
//!
//! Structure offsets come from this repo's own MS-DOS 4.00 build (DOS/MSDOS.MAP and
//! INC/SF.INC, INC/CURDIR.INC, INC/SYSVAR.INC), not from guesswork:
//! * DOS data segment = segment of the INT 21h vector; List of Lists at DOS:0026h,
//!   CDS pointer at LoL+16h, CDS count at LoL+21h, CDS entries 58h bytes.
//! * Swappable data area at DOS:0320h: DTA +0Ch, CurrentPDB +10h, CURDRV +16h,
//!   ATTRIB +24Bh, SATTRIB +24Dh, THISSFT +27Eh, THISCDS +282h, WFP_START +292h,
//!   REN_WFP +294h, EXTOPEN_FLAG +2D4h, EXTOPEN_IO_MODE +2D7h.
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use x86_realmode::{IoBus, Machine, Memory};

pub const SDA: u16 = 0x320;
const SDA_DTA: u16 = 0x0C;
pub const SDA_PSP: u16 = 0x10;
pub const SDA_CURDRV: u16 = 0x16;
const SDA_SATTRIB: u16 = 0x24D;
const SDA_THISCDS: u16 = 0x282;
const SDA_WFP: u16 = 0x292;
const SDA_REN_WFP: u16 = 0x294;
const SDA_EXT_FLAG: u16 = 0x2D4;
const SDA_EXT_MODE: u16 = 0x2D7;
const LOL: u16 = 0x26;
const CDS_SIZE: u16 = 0x58;

// DOS error codes
const E_INVALID_FN: u16 = 1;
const E_NOT_FOUND: u16 = 2;
const E_PATH: u16 = 3;
const E_DENIED: u16 = 5;
const E_HANDLE: u16 = 6;
const E_CURDIR: u16 = 0x10;
const E_NO_MORE: u16 = 0x12;
const E_EXISTS: u16 = 0x50;

#[derive(Clone, Debug)]
pub struct Drive {
    pub root: PathBuf,
    pub read_only: bool,
}

struct OpenFile {
    file: File,
}

/// An 11-byte FCB-style name ("FOO     TXT").
pub type Name83 = [u8; 11];

fn valid83_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"!#$%&'()-@^_`{}~".contains(&c) || c >= 0x80
}

/// The name as DOS would show it if it is already a legal 8.3 name.
pub fn as_83(name: &str) -> Option<Name83> {
    if name == "." || name == ".." {
        let mut n = [b' '; 11];
        n[..name.len()].copy_from_slice(name.as_bytes());
        return Some(n);
    }
    let up = name.to_ascii_uppercase();
    let (base, ext) = match up.rfind('.') {
        Some(0) => return None,
        Some(i) => (&up[..i], &up[i + 1..]),
        None => (&up[..], ""),
    };
    if base.is_empty() || base.len() > 8 || ext.len() > 3 {
        return None;
    }
    if !base.bytes().all(valid83_char) || !ext.bytes().all(valid83_char) {
        return None;
    }
    let mut n = [b' '; 11];
    n[..base.len()].copy_from_slice(base.as_bytes());
    n[8..8 + ext.len()].copy_from_slice(ext.as_bytes());
    Some(n)
}

/// Deterministic 8.3 names for a directory listing (sorted host names). Legal 8.3 names keep
/// their name (case-insensitive collisions get mangled); others become `STEM~N.EXT`.
pub fn mangle_dir(names: &[String]) -> Vec<Name83> {
    let mut out: Vec<Option<Name83>> = vec![None; names.len()];
    let mut used: std::collections::HashSet<Name83> = Default::default();
    for (i, n) in names.iter().enumerate() {
        if let Some(m) = as_83(n) {
            if used.insert(m) {
                out[i] = Some(m);
            }
        }
    }
    for (i, n) in names.iter().enumerate() {
        if out[i].is_some() {
            continue;
        }
        let up = n.to_ascii_uppercase();
        let trimmed = up.trim_start_matches('.');
        let (stem, ext) = match trimmed.rfind('.') {
            Some(p) if p > 0 => (&trimmed[..p], &trimmed[p + 1..]),
            _ => (trimmed, ""),
        };
        let clean = |s: &str, max: usize| -> Vec<u8> {
            s.bytes().filter(|c| *c != b' ' && *c != b'.').map(|c| if valid83_char(c) { c } else { b'_' }).take(max).collect()
        };
        let mut st = clean(stem, 6);
        if st.is_empty() {
            st = b"FILE".to_vec();
        }
        let ex = clean(ext, 3);
        for k in 1..100000u32 {
            let suffix = format!("~{k}");
            let keep = (8 - suffix.len()).min(st.len());
            let mut m = [b' '; 11];
            m[..keep].copy_from_slice(&st[..keep]);
            m[keep..keep + suffix.len()].copy_from_slice(suffix.as_bytes());
            m[8..8 + ex.len()].copy_from_slice(&ex);
            if used.insert(m) {
                out[i] = Some(m);
                break;
            }
        }
    }
    out.into_iter().map(|m| m.unwrap()).collect()
}

/// "FOO.TXT" / "*.*" -> 11-byte template with '?' wildcards.
pub fn pattern_83(s: &str) -> Name83 {
    let mut n = [b' '; 11];
    if s == "." || s == ".." {
        n[..s.len()].copy_from_slice(s.as_bytes());
        return n;
    }
    let (base, ext) = match s.rfind('.') {
        Some(i) => (&s[..i], &s[i + 1..]),
        None => (s, ""),
    };
    let fill = |part: &str, dst: &mut [u8]| {
        let mut i = 0;
        for c in part.bytes() {
            if i >= dst.len() {
                break;
            }
            if c == b'*' {
                while i < dst.len() {
                    dst[i] = b'?';
                    i += 1;
                }
                break;
            }
            dst[i] = c.to_ascii_uppercase();
            i += 1;
        }
    };
    fill(base, &mut n[..8]);
    fill(ext, &mut n[8..]);
    n
}

pub fn matches(pat: &Name83, name: &Name83) -> bool {
    pat.iter().zip(name.iter()).all(|(p, c)| *p == b'?' || p == c)
}

fn name83_to_host(n: &Name83) -> String {
    let base = String::from_utf8_lossy(&n[..8]).trim_end().to_string();
    let ext = String::from_utf8_lossy(&n[8..]).trim_end().to_string();
    let s = if ext.is_empty() { base } else { format!("{base}.{ext}") };
    s.to_ascii_lowercase()
}

/// Listing of a host directory with DOS names: (dos name, host name, is_dir).
pub fn list_dir(dir: &Path, with_dots: bool) -> Vec<(Name83, String)> {
    let mut names: Vec<String> = match fs::read_dir(dir) {
        Ok(rd) => rd.filter_map(|e| e.ok()).filter_map(|e| e.file_name().into_string().ok()).collect(),
        Err(_) => return Vec::new(),
    };
    names.sort();
    let m = mangle_dir(&names);
    let mut v: Vec<(Name83, String)> = Vec::new();
    if with_dots {
        v.push((pattern_83("."), ".".into()));
        v.push((pattern_83(".."), "..".into()));
    }
    v.extend(m.into_iter().zip(names));
    v
}

/// Resolve DOS path components under `root`. Returns (host path, exists).
pub fn resolve(root: &Path, comps: &[&str]) -> Result<(PathBuf, bool), u16> {
    let mut p = root.to_path_buf();
    for (i, c) in comps.iter().enumerate() {
        let last = i + 1 == comps.len();
        let want = as_83(c).unwrap_or_else(|| pattern_83(c));
        let hit = list_dir(&p, false).into_iter().find(|(n, _)| *n == want);
        match hit {
            Some((_, host)) => p.push(host),
            None if last => {
                p.push(name83_to_host(&want));
                return Ok((p, false));
            }
            None => return Err(E_PATH),
        }
    }
    Ok((p, true))
}

fn dos_time(t: i64) -> (u16, u16) {
    unsafe {
        let tt = t as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&tt, &mut tm);
        let year = (tm.tm_year + 1900).clamp(1980, 2107) as u16;
        let date = ((year - 1980) << 9) | (((tm.tm_mon + 1) as u16) << 5) | tm.tm_mday as u16;
        let time = ((tm.tm_hour as u16) << 11) | ((tm.tm_min as u16) << 5) | (tm.tm_sec as u16 / 2);
        (time, date)
    }
}

fn attr_of(path: &Path, md: &fs::Metadata) -> u8 {
    let mut a = 0u8;
    if md.is_dir() {
        a |= 0x10;
    } else {
        a |= 0x20;
    }
    if md.permissions().mode() & 0o222 == 0 {
        a |= 0x01;
    }
    if path.file_name().map(|n| n.to_string_lossy().starts_with('.')).unwrap_or(false) {
        a |= 0x02;
    }
    a
}

/// The redirector state.
pub struct Redir {
    pub drives: [Option<Drive>; 26],
    files: HashMap<u16, OpenFile>,
    next_id: u16,
    dir_ids: Vec<PathBuf>,
    pub dos_seg: u16,
    pub trace: bool,
    cds: (u16, u16),
    /// Number of CDS entries (LASTDRIVE); drives at or past it are not reachable.
    pub ncds: usize,
}

impl Redir {
    pub fn new() -> Redir {
        Redir { drives: Default::default(), files: HashMap::new(), next_id: 1, dir_ids: Vec::new(), dos_seg: 0, cds: (0, 0), ncds: 0, trace: std::env::var_os("MSDOS_TRACE_REDIR").is_some() }
    }

    pub fn map(&mut self, letter: char, root: PathBuf, read_only: bool) {
        let i = (letter.to_ascii_uppercase() as u8 - b'A') as usize;
        self.drives[i] = Some(Drive { root, read_only });
    }

    /// Locate DOS and mark our drives as network drives in the CDS. Call once DOS is up
    /// (e.g. when SYSINIT starts the shell). Returns false if the kernel layout is unexpected.
    pub fn attach<M: Memory, I: IoBus>(&mut self, m: &mut Machine<M, I>) -> bool {
        let seg = m.read16(0, 0x21 * 4 + 2);
        let mut nul = [0u8; 8];
        for (i, b) in nul.iter_mut().enumerate() {
            *b = m.read8(seg, 0x48 + 0x0A + i as u16);
        }
        if &nul != b"NUL     " {
            return false;
        }
        self.dos_seg = seg;
        let cds_off = m.read16(seg, LOL + 0x16);
        let cds_seg = m.read16(seg, LOL + 0x18);
        let ncds = m.read8(seg, LOL + 0x21) as usize;
        self.cds = (cds_seg, cds_off);
        self.ncds = ncds;
        for d in 0..26usize.min(ncds) {
            if self.drives[d].is_none() {
                continue;
            }
            let e = cds_off + d as u16 * CDS_SIZE;
            for i in 0..CDS_SIZE {
                m.write8(cds_seg, e + i, 0);
            }
            let text = [b'A' + d as u8, b':', b'\\', 0];
            for (i, b) in text.iter().enumerate() {
                m.write8(cds_seg, e + i as u16, *b);
            }
            m.write16(cds_seg, e + 0x43, 0xC000); // isnet | inuse
            m.write16(cds_seg, e + 0x49, 0xFFFF);
            m.write16(cds_seg, e + 0x4F, 2); // end of root "X:\"
        }
        true
    }

    pub fn mapped_count(&self) -> usize {
        self.drives.iter().filter(|d| d.is_some()).count()
    }

    fn sda16(&self, m: &mut Machine<impl Memory, impl IoBus>, off: u16) -> u16 {
        m.read16(self.dos_seg, SDA + off)
    }

    fn asciiz(m: &mut Machine<impl Memory, impl IoBus>, seg: u16, off: u16) -> String {
        let mut v = Vec::new();
        for i in 0..128u16 {
            let b = m.read8(seg, off.wrapping_add(i));
            if b == 0 {
                break;
            }
            v.push(b);
        }
        String::from_utf8_lossy(&v).into_owned()
    }

    fn wfp(&self, m: &mut Machine<impl Memory, impl IoBus>, which: u16) -> String {
        let off = self.sda16(m, which);
        Self::asciiz(m, self.dos_seg, off)
    }

    /// Parse "H:\A\B" -> (drive index, components).
    fn split(&self, path: &str) -> Option<(usize, Vec<String>)> {
        let b = path.as_bytes();
        if b.len() < 2 || b[1] != b':' {
            return None;
        }
        let d = (b[0].to_ascii_uppercase().wrapping_sub(b'A')) as usize;
        if d >= 26 || self.drives[d].is_none() {
            return None;
        }
        let comps = path[2..].split(['\\', '/']).filter(|c| !c.is_empty()).map(|s| s.to_string()).collect();
        Some((d, comps))
    }

    fn host_for(&self, path: &str) -> Result<(usize, PathBuf, bool), u16> {
        let (d, comps) = self.split(path).ok_or(E_PATH)?;
        let root = &self.drives[d].as_ref().unwrap().root;
        let refs: Vec<&str> = comps.iter().map(|s| s.as_str()).collect();
        let (p, exists) = resolve(root, &refs)?;
        Ok((d, p, exists))
    }

    fn ro(&self, d: usize) -> bool {
        self.drives[d].as_ref().map(|x| x.read_only).unwrap_or(true)
    }

    fn fail<M: Memory, I: IoBus>(m: &mut Machine<M, I>, err: u16) {
        m.cpu.set_ax(err);
        m.cpu.set_cf(true);
    }

    fn ok<M: Memory, I: IoBus>(m: &mut Machine<M, I>) {
        m.cpu.set_cf(false);
    }

    /// Is this redirector call for one of our drives? (Decided from the path or SFT.)
    fn sft_ours<M: Memory, I: IoBus>(&self, m: &mut Machine<M, I>) -> Option<(u16, u16, u16)> {
        let es = m.cpu.es();
        let di = m.cpu.di();
        let flags = m.read16(es, di + 5);
        if flags & 0x8000 == 0 {
            return None;
        }
        let d = (flags & 0x3F) as usize;
        if d >= 26 || self.drives[d].is_none() {
            return None;
        }
        let id = m.read16(es, di + 0x19);
        Some((es, di, id))
    }

    fn fill_sft<M: Memory, I: IoBus>(&mut self, m: &mut Machine<M, I>, d: usize, path: &Path, file: File, mode: u8) {
        let (es, di) = (m.cpu.es(), m.cpu.di());
        let md = file.metadata().ok();
        let size = md.as_ref().map(|x| x.len()).unwrap_or(0).min(u32::MAX as u64) as u32;
        let (t, dt) = dos_time(md.as_ref().map(|x| x.mtime()).unwrap_or(0));
        let attr = md.as_ref().map(|x| attr_of(path, x)).unwrap_or(0x20);
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.files.insert(id, OpenFile { file });
        let oldmode = m.read16(es, di + 2);
        m.write16(es, di + 2, (oldmode & 0xFF00) | mode as u16);
        m.write8(es, di + 4, attr);
        m.write16(es, di + 5, 0x8040 | d as u16);
        m.write32(es, di + 7, 0);
        m.write16(es, di + 0x0B, id);
        m.write16(es, di + 0x0D, t);
        m.write16(es, di + 0x0F, dt);
        m.write32(es, di + 0x11, size);
        m.write32(es, di + 0x15, 0);
        m.write16(es, di + 0x19, id);
        let n83 = path.file_name().and_then(|n| n.to_str()).and_then(as_83).unwrap_or(*b"           ");
        for (i, b) in n83.iter().enumerate() {
            m.write8(es, di + 0x20 + i as u16, *b);
        }
    }

    fn open_host(path: &Path, mode: u8, ro: bool) -> Result<File, u16> {
        let access = mode & 3;
        if access != 0 && ro {
            return Err(E_DENIED);
        }
        if path.is_dir() {
            return Err(E_DENIED);
        }
        let mut o = OpenOptions::new();
        o.read(access != 1).write(access != 0);
        if access == 1 {
            o.write(true);
        }
        o.open(path).map_err(|e| if e.kind() == std::io::ErrorKind::PermissionDenied { E_DENIED } else { E_NOT_FOUND })
    }

    /// Handle INT 2Fh with AH=11h. Returns false to let the call chain on (not ours).
    pub fn int2f<M: Memory, I: IoBus>(&mut self, m: &mut Machine<M, I>) -> bool {
        if self.dos_seg == 0 || self.mapped_count() == 0 {
            return false;
        }
        let al = m.cpu.al();
        if self.trace {
            eprintln!("[redir] 11{:02X} wfp={:?}", al, self.wfp(m, SDA_WFP));
        }
        match al {
            0x00 => {
                m.cpu.set_al(0xFF);
                true
            }
            // path based
            0x01 | 0x03 | 0x05 | 0x0E | 0x0F | 0x11 | 0x13 | 0x16 | 0x17 | 0x1B | 0x2E => {
                let path = self.wfp(m, SDA_WFP);
                if self.split(&path).is_none() {
                    return false;
                }
                let r = match al {
                    0x01 => self.rmdir(m, &path),
                    0x03 => self.mkdir(m, &path),
                    0x05 => self.chdir(&path),
                    0x0E => self.setattr(m, &path),
                    0x0F => self.getattr(m, &path),
                    0x11 => self.rename(m, &path),
                    0x13 => self.delete(&path),
                    0x16 => self.open(m, &path),
                    0x17 => self.create(m, &path, 2),
                    0x1B => self.findfirst(m, &path),
                    _ => self.extopen(m, &path),
                };
                if self.trace {
                    eprintln!("[redir]   -> {:?}", r);
                }
                match r {
                    Ok(()) => Self::ok(m),
                    Err(e) => Self::fail(m, e),
                }
                true
            }
            0x0C => {
                // disk info: ES:DI -> CDS
                let es = m.cpu.es();
                let di = m.cpu.di();
                let letter = m.read8(es, di);
                let d = (letter.to_ascii_uppercase().wrapping_sub(b'A')) as usize;
                if d >= 26 || self.drives[d].is_none() {
                    return false;
                }
                let (total, free) = disk_space(&self.drives[d].as_ref().unwrap().root);
                let clus = 32768u64;
                m.cpu.set_ax(0x0040); // AL = 64 sectors/cluster, AH = media id 0
                m.cpu.set_bx((total / clus).min(65535) as u16);
                m.cpu.set_cx(512);
                m.cpu.set_dx((free / clus).min(65535) as u16);
                Self::ok(m);
                true
            }
            0x1C => {
                // find next: DTA holds our 21-byte search block
                let (dseg, doff) = self.dta(m);
                let b0 = m.read8(dseg, doff);
                let d = (b0 & 0x3F) as usize;
                if b0 & 0x80 == 0 || d >= 26 || self.drives[d].is_none() {
                    return false;
                }
                match self.findnext(m) {
                    Ok(()) => Self::ok(m),
                    Err(e) => Self::fail(m, e),
                }
                true
            }
            0x06 | 0x07 | 0x08 | 0x09 | 0x0A | 0x0B | 0x21 => {
                let Some((es, di, id)) = self.sft_ours(m) else { return false };
                let r = match al {
                    0x06 => {
                        let rc = m.read16(es, di);
                        if rc > 0 {
                            m.write16(es, di, rc - 1);
                        }
                        if rc <= 1 {
                            self.files.remove(&id);
                        }
                        Ok(())
                    }
                    0x07 => {
                        if let Some(f) = self.files.get_mut(&id) {
                            let _ = f.file.flush();
                        }
                        Ok(())
                    }
                    0x08 => self.read(m, es, di, id),
                    0x09 => self.write(m, es, di, id),
                    0x21 => {
                        // seek from end: CX:DX signed offset
                        let off = ((m.cpu.cx() as u32) << 16 | m.cpu.dx() as u32) as i32 as i64;
                        let size = m.read32(es, di + 0x11) as i64;
                        let pos = (size + off).max(0) as u32;
                        m.write32(es, di + 0x15, pos);
                        m.cpu.set_dx((pos >> 16) as u16);
                        m.cpu.set_ax(pos as u16);
                        Ok(())
                    }
                    _ => Ok(()), // lock/unlock
                };
                match r {
                    Ok(()) => Self::ok(m),
                    Err(e) => Self::fail(m, e),
                }
                true
            }
            0x2D => {
                // Get/set extended attributes by handle (INT 21h 5702-5704, DOS 4 HANDLE.ASM):
                // host files have none. For a get, store an empty list (count word 0).
                if self.sft_ours(m).is_none() {
                    return false;
                }
                let ds = self.dos_seg;
                let (di, es, cx) = (m.read16(ds, SDA + 0x2D9), m.read16(ds, SDA + 0x2DB), m.read16(ds, SDA + 0x2DF));
                if m.cpu.bl() != 4 && cx >= 2 {
                    m.write16(es, di, 0);
                }
                Self::ok(m);
                true
            }
            0x1D | 0x22 => {
                Self::ok(m);
                true
            }
            _ => false,
        }
    }

    fn dta(&self, m: &mut Machine<impl Memory, impl IoBus>) -> (u16, u16) {
        let off = self.sda16(m, SDA_DTA);
        let seg = self.sda16(m, SDA_DTA + 2);
        (seg, off)
    }

    fn rmdir<M: Memory, I: IoBus>(&mut self, m: &mut Machine<M, I>, path: &str) -> Result<(), u16> {
        let (d, p, exists) = self.host_for(path)?;
        if self.ro(d) {
            return Err(E_DENIED);
        }
        if !exists || !p.is_dir() {
            return Err(E_PATH);
        }
        // refuse to remove the current directory of the drive (as FAT DOS does)
        let (cs, co) = self.cds;
        if cs != 0 {
            let cur = Self::asciiz(m, cs, co + d as u16 * CDS_SIZE);
            if cur.eq_ignore_ascii_case(path) {
                return Err(E_CURDIR);
            }
        }
        fs::remove_dir(&p).map_err(|_| E_DENIED)
    }

    fn mkdir<M: Memory, I: IoBus>(&mut self, _m: &mut Machine<M, I>, path: &str) -> Result<(), u16> {
        let (d, p, exists) = self.host_for(path)?;
        if self.ro(d) {
            return Err(E_DENIED);
        }
        if exists {
            return Err(E_DENIED);
        }
        fs::create_dir(&p).map_err(|_| E_PATH)
    }

    fn chdir(&mut self, path: &str) -> Result<(), u16> {
        let (_, p, exists) = self.host_for(path)?;
        if exists && p.is_dir() {
            Ok(())
        } else {
            Err(E_PATH)
        }
    }

    fn getattr<M: Memory, I: IoBus>(&mut self, m: &mut Machine<M, I>, path: &str) -> Result<(), u16> {
        let (_, p, exists) = self.host_for(path)?;
        if !exists {
            return Err(E_NOT_FOUND);
        }
        let md = fs::metadata(&p).map_err(|_| E_NOT_FOUND)?;
        let (t, dt) = dos_time(md.mtime());
        let size = md.len().min(u32::MAX as u64) as u32;
        m.cpu.set_ax(attr_of(&p, &md) as u16);
        m.cpu.set_bx((size >> 16) as u16);
        m.cpu.set_di(size as u16);
        m.cpu.set_cx(t);
        m.cpu.set_dx(dt);
        Ok(())
    }

    fn setattr<M: Memory, I: IoBus>(&mut self, m: &mut Machine<M, I>, path: &str) -> Result<(), u16> {
        let (d, p, exists) = self.host_for(path)?;
        if !exists {
            return Err(E_NOT_FOUND);
        }
        if self.ro(d) {
            return Err(E_DENIED);
        }
        let attr = m.read16(m.cpu.ss(), m.cpu.sp()) as u8;
        if let Ok(md) = fs::metadata(&p) {
            let mut perm = md.permissions();
            let mode = perm.mode();
            perm.set_mode(if attr & 1 != 0 { mode & !0o222 } else { mode | 0o200 });
            let _ = fs::set_permissions(&p, perm);
        }
        Ok(())
    }

    fn rename<M: Memory, I: IoBus>(&mut self, m: &mut Machine<M, I>, path: &str) -> Result<(), u16> {
        let to = self.wfp(m, SDA_REN_WFP);
        let (d, from, exists) = self.host_for(path)?;
        if !exists {
            return Err(E_NOT_FOUND);
        }
        if self.ro(d) {
            return Err(E_DENIED);
        }
        let (d2, top, texists) = self.host_for(&to)?;
        if d2 != d {
            return Err(0x11); // not same device
        }
        if texists {
            return Err(E_DENIED);
        }
        fs::rename(from, top).map_err(|_| E_DENIED)
    }

    fn delete(&mut self, path: &str) -> Result<(), u16> {
        let (d, comps) = self.split(path).ok_or(E_PATH)?;
        if self.ro(d) {
            return Err(E_DENIED);
        }
        let root = self.drives[d].as_ref().unwrap().root.clone();
        let (last, dirs) = comps.split_last().ok_or(E_NOT_FOUND)?;
        let refs: Vec<&str> = dirs.iter().map(|s| s.as_str()).collect();
        let (dir, ok) = if refs.is_empty() { (root, true) } else { resolve(&root, &refs)? };
        if !ok {
            return Err(E_PATH);
        }
        let pat = pattern_83(last);
        let mut n = 0;
        for (name, host) in list_dir(&dir, false) {
            if matches(&pat, &name) {
                let p = dir.join(&host);
                if p.is_file() {
                    fs::remove_file(&p).map_err(|_| E_DENIED)?;
                    n += 1;
                }
            }
        }
        if n == 0 {
            Err(E_NOT_FOUND)
        } else {
            Ok(())
        }
    }

    fn open<M: Memory, I: IoBus>(&mut self, m: &mut Machine<M, I>, path: &str) -> Result<(), u16> {
        let mode = m.read16(m.cpu.ss(), m.cpu.sp()) as u8;
        let (d, p, exists) = self.host_for(path)?;
        if !exists {
            return Err(E_NOT_FOUND);
        }
        let f = Self::open_host(&p, mode, self.ro(d))?;
        self.fill_sft(m, d, &p, f, mode);
        Ok(())
    }

    fn create<M: Memory, I: IoBus>(&mut self, m: &mut Machine<M, I>, path: &str, mode: u8) -> Result<(), u16> {
        let (d, p, _) = self.host_for(path)?;
        if self.ro(d) {
            return Err(E_DENIED);
        }
        if p.is_dir() {
            return Err(E_DENIED);
        }
        let f = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&p).map_err(|_| E_DENIED)?;
        self.fill_sft(m, d, &p, f, mode);
        Ok(())
    }

    fn extopen<M: Memory, I: IoBus>(&mut self, m: &mut Machine<M, I>, path: &str) -> Result<(), u16> {
        // DOS 4 OPEN.ASM: issued from $Open2 with the create attribute on the stack; the action
        // byte is in EXTOPEN_FLAG and the access mode is already in the SFT.
        let action = m.read16(self.dos_seg, SDA + SDA_EXT_FLAG) & 0xFF;
        let mode = m.read8(m.cpu.es(), m.cpu.di() + 2);
        if self.trace {
            eprintln!("[redir]   extopen action={action:02x} mode={mode:02x} io={:04x}", m.read16(self.dos_seg, SDA + SDA_EXT_MODE));
        }
        let (d, p, exists) = self.host_for(path)?;
        let result = if exists {
            match action & 0x0F {
                1 => {
                    let f = Self::open_host(&p, mode, self.ro(d))?;
                    self.fill_sft(m, d, &p, f, mode);
                    1
                }
                2 => {
                    self.create(m, path, mode)?;
                    3
                }
                _ => return Err(E_EXISTS),
            }
        } else if action & 0xF0 == 0x10 {
            self.create(m, path, mode)?;
            2
        } else {
            return Err(E_NOT_FOUND);
        };
        m.cpu.set_cx(result);
        Ok(())
    }

    fn read<M: Memory, I: IoBus>(&mut self, m: &mut Machine<M, I>, es: u16, di: u16, id: u16) -> Result<(), u16> {
        let n = m.cpu.cx() as usize;
        let pos = m.read32(es, di + 0x15);
        let f = self.files.get_mut(&id).ok_or(E_HANDLE)?;
        f.file.seek(SeekFrom::Start(pos as u64)).map_err(|_| E_DENIED)?;
        let mut buf = vec![0u8; n];
        let mut got = 0;
        while got < n {
            match f.file.read(&mut buf[got..]) {
                Ok(0) => break,
                Ok(k) => got += k,
                Err(_) => return Err(E_DENIED),
            }
        }
        let (dseg, doff) = self.dta(m);
        for (i, b) in buf[..got].iter().enumerate() {
            m.write8(dseg, doff.wrapping_add(i as u16), *b);
        }
        m.write32(es, di + 0x15, pos + got as u32);
        m.cpu.set_cx(got as u16);
        Ok(())
    }

    fn write<M: Memory, I: IoBus>(&mut self, m: &mut Machine<M, I>, es: u16, di: u16, id: u16) -> Result<(), u16> {
        let n = m.cpu.cx() as usize;
        let pos = m.read32(es, di + 0x15);
        let flags = m.read16(es, di + 5);
        if self.ro((flags & 0x3F) as usize) {
            return Err(E_DENIED);
        }
        let (dseg, doff) = self.dta(m);
        let buf: Vec<u8> = (0..n).map(|i| m.read8(dseg, doff.wrapping_add(i as u16))).collect();
        let f = self.files.get_mut(&id).ok_or(E_HANDLE)?;
        if n == 0 {
            f.file.set_len(pos as u64).map_err(|_| E_DENIED)?;
        } else {
            f.file.seek(SeekFrom::Start(pos as u64)).map_err(|_| E_DENIED)?;
            f.file.write_all(&buf).map_err(|_| E_DENIED)?;
        }
        let newpos = pos + n as u32;
        m.write32(es, di + 0x15, newpos);
        let size = f.file.metadata().map(|x| x.len() as u32).unwrap_or(newpos);
        m.write32(es, di + 0x11, size);
        m.write16(es, di + 5, flags & !0x40);
        m.cpu.set_cx(n as u16);
        Ok(())
    }

    fn dir_id(&mut self, p: &Path) -> u16 {
        if let Some(i) = self.dir_ids.iter().position(|x| x == p) {
            return i as u16;
        }
        if self.dir_ids.len() >= 4096 {
            self.dir_ids.clear();
        }
        self.dir_ids.push(p.to_path_buf());
        (self.dir_ids.len() - 1) as u16
    }

    fn findfirst<M: Memory, I: IoBus>(&mut self, m: &mut Machine<M, I>, path: &str) -> Result<(), u16> {
        let (d, comps) = self.split(path).ok_or(E_PATH)?;
        let root = self.drives[d].as_ref().unwrap().root.clone();
        let (last, dirs) = match comps.split_last() {
            Some((l, ds)) => (l.clone(), ds.to_vec()),
            None => ("????????.???".to_string(), vec![]),
        };
        let refs: Vec<&str> = dirs.iter().map(|s| s.as_str()).collect();
        let (dir, ok) = if refs.is_empty() { (root.clone(), true) } else { resolve(&root, &refs)? };
        if !ok || !dir.is_dir() {
            return Err(E_PATH);
        }
        let sattr = m.read8(self.dos_seg, SDA + SDA_SATTRIB);
        if self.trace {
            eprintln!("[redir]   findfirst dir={} pat={:?} sattr={sattr:02x}", dir.display(), last);
        }
        let id = self.dir_id(&dir);
        let pat = pattern_83(&last);
        let (dseg, doff) = self.dta(m);
        m.write8(dseg, doff, 0x80 | d as u8);
        for (i, b) in pat.iter().enumerate() {
            m.write8(dseg, doff + 1 + i as u16, *b);
        }
        m.write8(dseg, doff + 12, sattr);
        m.write16(dseg, doff + 13, 0);
        m.write16(dseg, doff + 15, id);
        m.write32(dseg, doff + 17, 0);
        // volume label request
        if sattr == 0x08 {
            let mut n = [b' '; 11];
            let label = format!("LINUX_{}", (b'A' + d as u8) as char);
            n[..label.len()].copy_from_slice(label.as_bytes());
            self.put_dirent(m, dseg, doff, &n, 0x08, 0, 0, 0);
            m.write16(dseg, doff + 13, 0xFFFF);
            return Ok(());
        }
        // FAT DOS reports "no more files" (12h) for a find-first without a match; COMMAND's DIR
        // relies on it (TCMD1A.ASM device check).
        self.findnext(m)
    }

    #[allow(clippy::too_many_arguments)]
    fn put_dirent<M: Memory, I: IoBus>(&self, m: &mut Machine<M, I>, seg: u16, off: u16, n: &Name83, attr: u8, time: u16, date: u16, size: u32) {
        let e = off + 21;
        for (i, b) in n.iter().enumerate() {
            m.write8(seg, e + i as u16, *b);
        }
        m.write8(seg, e + 11, attr);
        for i in 12..22 {
            m.write8(seg, e + i, 0);
        }
        m.write16(seg, e + 22, time);
        m.write16(seg, e + 24, date);
        m.write16(seg, e + 26, 0);
        m.write32(seg, e + 28, size);
    }

    fn findnext<M: Memory, I: IoBus>(&mut self, m: &mut Machine<M, I>) -> Result<(), u16> {
        let (dseg, doff) = self.dta(m);
        let d = (m.read8(dseg, doff) & 0x3F) as usize;
        let mut pat = [0u8; 11];
        for (i, b) in pat.iter_mut().enumerate() {
            *b = m.read8(dseg, doff + 1 + i as u16);
        }
        let sattr = m.read8(dseg, doff + 12);
        let idx = m.read16(dseg, doff + 13);
        if idx == 0xFFFF {
            return Err(E_NO_MORE);
        }
        let id = m.read16(dseg, doff + 15) as usize;
        let dir = self.dir_ids.get(id).cloned().ok_or(E_NO_MORE)?;
        let root = &self.drives[d].as_ref().ok_or(E_NO_MORE)?.root;
        let is_root = dir == *root;
        let list = list_dir(&dir, !is_root);
        let mut i = idx as usize;
        while i < list.len() {
            let (name, host) = &list[i];
            i += 1;
            if !matches(&pat, name) {
                continue;
            }
            let p = dir.join(host);
            let md = match fs::metadata(&p) {
                Ok(x) => x,
                Err(_) => continue,
            };
            let mut attr = attr_of(&p, &md);
            if host == "." || host == ".." {
                attr = 0x10;
            }
            // hidden/system/dir entries need the matching search bits
            if attr & 0x16 & !sattr != 0 {
                continue;
            }
            let (t, dt) = dos_time(md.mtime());
            let size = if md.is_dir() { 0 } else { md.len().min(u32::MAX as u64) as u32 };
            self.put_dirent(m, dseg, doff, name, attr, t, dt, size);
            m.write16(dseg, doff + 13, i as u16);
            return Ok(());
        }
        Err(E_NO_MORE)
    }
}

impl Default for Redir {
    fn default() -> Self {
        Self::new()
    }
}

fn disk_space(p: &Path) -> (u64, u64) {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap_or_default();
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut s) == 0 {
            let bs = s.f_frsize as u64;
            return (s.f_blocks as u64 * bs, s.f_bavail as u64 * bs);
        }
    }
    (0, 0)
}

/// Silence "unused" for constants kept for documentation.
#[allow(dead_code)]
const _UNUSED: [u16; 2] = [E_INVALID_FN, SDA_THISCDS];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_names() {
        assert_eq!(&as_83("readme.txt").unwrap(), b"README  TXT");
        assert!(as_83("long_filename.txt").is_none());
        assert!(as_83(".bashrc").is_none());
        assert!(as_83("a.b.c").is_none());
    }
    #[test]
    fn mangling_is_deterministic() {
        let names: Vec<String> = ["Documents", "README.md", "long name file.text", "long name file2.text", "a.txt", "A.TXT"].iter().map(|s| s.to_string()).collect();
        let m = mangle_dir(&names);
        let s: Vec<String> = m.iter().map(|n| String::from_utf8_lossy(n).into_owned()).collect();
        assert_eq!(s[0], "DOCUME~1   ");
        assert_eq!(s[1], "README  MD ");
        assert_eq!(s[2], "LONGNA~1TEX");
        assert_eq!(s[3], "LONGNA~2TEX");
        assert_eq!(s[4], "A       TXT");
        assert_eq!(s[5], "A~1     TXT");
        assert_eq!(m, mangle_dir(&names));
    }
    #[test]
    fn patterns() {
        assert_eq!(&pattern_83("*.*"), b"???????????");
        assert_eq!(&pattern_83("FOO*.T?T"), b"FOO?????T?T");
        assert!(matches(&pattern_83("*.TXT"), &as_83("readme.txt").unwrap()));
        assert!(!matches(&pattern_83("*.TXT"), &as_83("readme.doc").unwrap()));
    }
    #[test]
    fn resolve_against_temp_dir() {
        let dir = std::env::temp_dir().join(format!("dosrun-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("My Projects/src")).unwrap();
        fs::write(dir.join("My Projects/src/main.c"), b"int main;").unwrap();
        fs::write(dir.join("Notes.TXT"), b"x").unwrap();
        let (p, ok) = resolve(&dir, &["MYPROJ~1", "SRC", "MAIN.C"]).unwrap();
        assert!(ok);
        assert_eq!(p, dir.join("My Projects/src/main.c"));
        let (p, ok) = resolve(&dir, &["NOTES.TXT"]).unwrap();
        assert!(ok && p.ends_with("Notes.TXT"));
        let (p, ok) = resolve(&dir, &["NEW.DAT"]).unwrap();
        assert!(!ok && p.ends_with("new.dat"));
        assert_eq!(resolve(&dir, &["NOPE", "X"]), Err(E_PATH));
        fs::remove_dir_all(&dir).unwrap();
    }
}
