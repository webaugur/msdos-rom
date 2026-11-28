#!/usr/bin/env python3
"""Build a bootable MS-DOS 4.00 FAT12 floppy image from scratch (no mtools needed).

Files are laid out in the order given, contiguously, starting at cluster 2, so
IO.SYS and MSDOS.SYS end up as the first two root entries and contiguous, which
the DOS 4.00 boot sector requires.  The boot code comes from the MSBOOT.BIN
produced by the MS-DOS build (offset 0x7C00 inside it); the BPB is ours.

Copyright (c) 2026 David L Norris. MIT license (see LICENSE).
"""
import argparse, os, struct, sys, time

GEOMS = {  # name: (cyl, heads, spt, media, spc, root_entries, fat_sectors)
    "160": (40, 1, 8, 0xFE, 1, 64, 1),
    "180": (40, 1, 9, 0xFC, 1, 64, 2),
    "320": (40, 2, 8, 0xFF, 2, 112, 1),
    "360": (40, 2, 9, 0xFD, 2, 112, 2),
    "720": (80, 2, 9, 0xF9, 2, 112, 3),
    "1440": (80, 2, 18, 0xF0, 1, 224, 9),
}

def dos_datetime(t):
    lt = time.gmtime(t)
    d = ((lt.tm_year - 1980) << 9) | (lt.tm_mon << 5) | lt.tm_mday
    tm = (lt.tm_hour << 11) | (lt.tm_min << 5) | (lt.tm_sec // 2)
    return tm, d

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--boot", required=True, help="MSBOOT.BIN from the DOS build")
    ap.add_argument("--geometry", default="360", choices=GEOMS)
    ap.add_argument("--spc", type=int, help="override sectors per cluster")
    ap.add_argument("--root-entries", type=int, help="override root dir entries (x16)")
    ap.add_argument("--fats", type=int, default=2)
    ap.add_argument("--total-sectors", type=int,
                    help="filesystem size in sectors (default: whole geometry); "
                         "smaller values make a compact disk that still uses the CHS geometry")
    ap.add_argument("--free-kb", type=int, default=None,
                    help="size the filesystem to the files plus this much free space")
    ap.add_argument("--label", default="MSDOS400")
    ap.add_argument("--epoch", type=int, default=int(os.environ.get("SOURCE_DATE_EPOCH", "591667200")),
                    help="timestamp for directory entries (default 1988-10-06, reproducible)")
    ap.add_argument("--serial", type=lambda s: int(s, 0), default=0x19881006)
    ap.add_argument("--trim", action="store_true", help="omit trailing never-used sectors")
    ap.add_argument("--romdisk-free-kb", type=int, default=None,
                    help="standard layout, but keep only the files plus this much free space: clusters "
                         "past that are marked bad (FF7) and the image is truncated there. DOS 4 ignores "
                         "non-standard BPBs on diskettes, so this is how a small ROM/RAM disk stays honest.")
    ap.add_argument("--used-out", help="write number of meaningful sectors to this file")
    ap.add_argument("-o", "--out", required=True)
    ap.add_argument("files", nargs="+", help="host files; prefix with '+' to mark hidden/system/readonly")
    a = ap.parse_args()

    cyl, heads, spt, media, spc, rootents, fatsz = GEOMS[a.geometry]
    spc = a.spc or spc
    rootents = a.root_entries or rootents
    geom_total = cyl * heads * spt
    files = []
    for f in a.files:
        sysattr = f.startswith("+")
        path = f[1:] if sysattr else f
        data = open(path, "rb").read()
        name = os.path.basename(path).upper()
        base, _, ext = name.partition(".")
        assert len(base) <= 8 and len(ext) <= 3, name
        files.append((base.ljust(8) + ext.ljust(3), data, 0x07 if sysattr else 0x20))
    assert len(files) + 1 <= rootents
    csize = spc * 512
    clusters_needed = sum((len(d) + csize - 1) // csize for _, d, _ in files)
    root_secs = (rootents * 32 + 511) // 512

    def layout(total):
        # FAT12 size for this many sectors (iterate: fat size affects data area)
        fs = 1
        while True:
            data_secs = total - 1 - a.fats * fs - root_secs
            ncl = data_secs // spc
            need = ((ncl + 2) * 3 + 1) // 2
            if (need + 511) // 512 <= fs:
                return fs, ncl
            fs += 1

    if a.free_kb is not None:
        total = 1 + root_secs + clusters_needed * spc + a.free_kb * 2
        total += a.fats * layout(total)[0]
        while layout(total)[1] < clusters_needed + a.free_kb * 2 // spc:
            total += 1
    else:
        total = a.total_sectors or geom_total
    assert total <= geom_total, "filesystem larger than geometry"
    fatsz, ncl = layout(total)
    data_start = 1 + a.fats * fatsz + root_secs
    ncl = (total - data_start) // spc
    assert clusters_needed <= ncl, f"files need {clusters_needed} clusters, disk has {ncl}"

    img = bytearray(total * 512)
    boot = open(a.boot, "rb").read()
    bs = boot[0x7C00:0x7E00] if len(boot) >= 0x7E00 else boot[:512]
    bs = bytearray(bs)
    assert bs[510:512] == b"\x55\xaa", "boot sector signature missing"
    bpb = struct.pack("<8sHBHBHHBHHHII", b"MSDOS4.0", 512, spc, 1, a.fats, rootents,
                      total if total < 65536 else 0, media, fatsz, spt, heads, 0, 0)
    ebpb = struct.pack("<BBBI11s8s", 0, 0, 0x29, a.serial, a.label.upper().ljust(11)[:11].encode(), b"FAT12   ")
    bs[3:3 + len(bpb)] = bpb
    bs[36:62] = ebpb
    img[0:512] = bs

    fat = bytearray(fatsz * 512)
    def setfat(n, v):
        o = n * 3 // 2
        if n & 1:
            fat[o] = (fat[o] & 0x0F) | ((v << 4) & 0xF0); fat[o + 1] = (v >> 4) & 0xFF
        else:
            fat[o] = v & 0xFF; fat[o + 1] = (fat[o + 1] & 0xF0) | ((v >> 8) & 0x0F)
    setfat(0, 0xF00 | media); setfat(1, 0xFFF)
    root = bytearray(root_secs * 512)
    tm, dt = dos_datetime(a.epoch)
    # volume label entry last so IO.SYS/MSDOS.SYS stay entries 0 and 1
    cl = 2
    for i, (n83, data, attr) in enumerate(files):
        nclu = (len(data) + csize - 1) // csize
        first = cl if data else 0
        for k in range(nclu):
            setfat(cl + k, cl + k + 1 if k < nclu - 1 else 0xFFF)
        off = (data_start + (cl - 2) * spc) * 512
        img[off:off + len(data)] = data
        root[i * 32:(i + 1) * 32] = struct.pack("<11sB10sHHHI", n83.encode(), attr, b"\0" * 10, tm, dt, first, len(data))
        cl += nclu
    i = len(files)
    root[i * 32:(i + 1) * 32] = struct.pack("<11sB10sHHHI", a.label.upper().ljust(11)[:11].encode(), 0x08, b"\0" * 10, tm, dt, 0, 0)
    for k in range(a.fats):
        o = (1 + k * fatsz) * 512
        img[o:o + len(fat)] = fat
    o = (1 + a.fats * fatsz) * 512
    img[o:o + len(root)] = root
    used = data_start + (cl - 2) * spc
    if a.romdisk_free_kb is not None:
        keep_cl = (cl - 2) + (a.romdisk_free_kb * 2 + spc - 1) // spc
        keep_cl = min(keep_cl, ncl)
        for k in range(2 + keep_cl, 2 + ncl):
            setfat(k, 0xFF7)
        for k in range(a.fats):
            o = (1 + k * fatsz) * 512
            img[o:o + len(fat)] = fat
        used = data_start + keep_cl * spc
        img = img[:used * 512]
    elif a.trim:
        img = img[:used * 512]
    open(a.out, "wb").write(img)
    if a.used_out:
        open(a.used_out, "w").write(f"{used}\n")
    print(f"{a.out}: {total} sectors fs ({a.geometry}K CHS {cyl}/{heads}/{spt}), spc={spc} root={rootents} "
          f"fat={fatsz}x{a.fats} data@{data_start}, {cl-2}/{ncl} clusters used, {used} sectors meaningful, "
          f"{len(img)} bytes written", file=sys.stderr)

if __name__ == "__main__":
    main()
