#!/usr/bin/env python3
"""Pack a floppy image into one or more option-ROM chunks for rom/romdisk.asm.

  mkrom.py --code romdisk.bin --image disk.img --chunk 65536 [--lzma] -o out/name
writes out/name.bin (all chunks concatenated, e.g. for a 27C010) and, when there
is more than one chunk, out/name-0.bin, out/name-1.bin ... (one per EPROM).
Every chunk carries its own 55 AA header and checksum, so each EPROM is a valid
option ROM on its own; romdisk.asm finds the others by magic + build id.

Copyright (c) 2026 David L Norris. MIT license (see LICENSE).
"""
import argparse, lzma, struct, sys, zlib

HDR = 0x40
H_ID, H_INDEX, H_COUNT, H_DOFF, H_DEND, H_FLAGS, H_CSUM = 0x0E, 0x12, 0x13, 0x14, 0x16, 0x18, 0x19
H_PSIZE, H_ISIZE, H_ISECT, H_IKB = 0x1A, 0x1E, 0x22, 0x24

def lzma_raw(data):
    filt = [{"id": lzma.FILTER_LZMA1, "preset": 9 | lzma.PRESET_EXTREME, "lc": 3, "lp": 0, "pb": 0,
             "nice_len": 273, "mf": lzma.MF_BT4, "depth": 0, "dict_size": 1 << 20}]
    return lzma.compress(data, format=lzma.FORMAT_RAW, filters=filt)

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--code", required=True)
    ap.add_argument("--image", required=True)
    ap.add_argument("--chunk", type=int, default=65536, choices=[8192, 16384, 32768, 65536])
    ap.add_argument("--lzma", action="store_true")
    ap.add_argument("--max-chunks", type=int, default=8)
    ap.add_argument("-o", "--out", required=True)
    a = ap.parse_args()
    code = open(a.code, "rb").read()
    img = open(a.image, "rb").read()
    assert len(img) % 512 == 0
    payload = lzma_raw(img) if a.lzma else img
    S = a.chunk
    chunks, pos, idx = [], 0, 0
    while pos < len(payload) or idx == 0:
        if idx == 0:
            c = bytearray(S); c[:len(code)] = code
            off = len(code) if a.lzma else (len(code) + 511) & ~511
        else:
            c = bytearray(S); c[0:2] = b"\x55\xaa"; c[3] = 0xCB  # retf
            c[6:14] = b"MSDOSROM"
            off = HDR if a.lzma else 512
        room = S - off
        if not a.lzma:
            room -= room % 512
        part = payload[pos:pos + room]
        c[off:off + len(part)] = part
        pos += len(part)
        chunks.append((c, off, off + room))
        idx += 1
        if idx > a.max_chunks:
            sys.exit(f"payload {len(payload)} bytes does not fit in {a.max_chunks} x {S} byte chunks")
    bid = struct.pack("<I", zlib.crc32(payload) ^ zlib.crc32(code))
    n = len(chunks)
    for i, (c, off, end) in enumerate(chunks):
        c[2] = S // 512
        c[H_ID:H_ID + 4] = bid
        c[H_INDEX] = i; c[H_COUNT] = n
        struct.pack_into("<HHB", c, H_DOFF, off, end & 0xFFFF, 1 if a.lzma else 0)
        struct.pack_into("<IIHH", c, H_PSIZE, len(payload), len(img), len(img) // 512, (len(img) + 1023) // 1024)
        c[H_CSUM] = 0
        c[H_CSUM] = (-sum(c)) & 0xFF
        assert sum(c) & 0xFF == 0
    open(a.out + ".bin", "wb").write(b"".join(c for c, _, _ in chunks))
    if n > 1:
        for i, (c, _, _) in enumerate(chunks):
            open(f"{a.out}-{i}.bin", "wb").write(c)
    free = chunks[-1][2] - (chunks[-1][1] + len(payload) - sum(e - o for _, o, e in chunks[:-1]))
    print(f"{a.out}: {n} x {S // 1024} KB, code {len(code)} B, payload {len(payload)} B "
          f"({'LZMA' if a.lzma else 'raw'} of {len(img)} B image), {free} B spare", file=sys.stderr)

if __name__ == "__main__":
    main()
