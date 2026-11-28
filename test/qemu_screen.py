#!/usr/bin/env python3
"""Boot something in headless QEMU, optionally type commands, and print the text screen.

Reads the CGA/VGA text buffer at B800:0000 through the QEMU monitor, so the
result is plain text that tests can grep.  Usage:
  qemu_screen.py [--wait S] [--type "VER"] [--expect "A>"] -- <qemu args...>
Copyright (c) 2026 David L Norris. MIT license.
"""
import argparse, os, re, socket, subprocess, sys, tempfile, time

KEYS = {" ": "spc", "\n": "ret", ".": "dot", ":": "shift-semicolon", "\\": "backslash",
        "/": "slash", "-": "minus", ">": "shift-dot", "*": "shift-8", "=": "equal"}

def mon(sock, cmd):
    sock.sendall((cmd + "\n").encode())
    time.sleep(0.15)
    out = b""
    sock.settimeout(0.5)
    try:
        while True:
            d = sock.recv(65536)
            if not d:
                break
            out += d
    except socket.timeout:
        pass
    return out.decode(errors="replace")

def screen(sock):
    raw = mon(sock, "xp /4000bx 0xb8000")
    vals = [int(v, 16) for v in re.findall(r"0x([0-9a-f]{2})\b", raw.split("\n", 1)[1] if "\n" in raw else raw)]
    chars = vals[0::2]
    lines = []
    for r in range(25):
        row = chars[r * 80:(r + 1) * 80]
        lines.append("".join(chr(c) if 32 <= c < 127 else " " for c in row).rstrip())
    while lines and not lines[-1]:
        lines.pop()
    return "\n".join(lines)

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--wait", type=float, default=8)
    ap.add_argument("--type", action="append", default=[])
    ap.add_argument("--expect", action="append", default=[])
    ap.add_argument("--png", help="also save a screendump (PPM->PNG if PIL present)")
    ap.add_argument("qemu", nargs=argparse.REMAINDER)
    a = ap.parse_args()
    args = [x for x in a.qemu if x != "--"]
    d = tempfile.mkdtemp()
    ms = os.path.join(d, "mon")
    p = subprocess.Popen(["qemu-system-i386", "-display", "none", "-monitor", f"unix:{ms},server,nowait"] + args)
    for _ in range(50):
        if os.path.exists(ms):
            break
        time.sleep(0.1)
    s = socket.socket(socket.AF_UNIX); s.connect(ms); mon(s, "")
    time.sleep(a.wait)
    for t in a.type:
        for ch in t + "\n":
            k = KEYS.get(ch, ch.lower())
            if ch.isupper():
                k = ch.lower()
            mon(s, f"sendkey {k}")
        time.sleep(2)
    txt = screen(s)
    if a.png:
        mon(s, f"screendump {a.png}.ppm")
        time.sleep(0.5)
        try:
            from PIL import Image
            Image.open(a.png + ".ppm").save(a.png); os.remove(a.png + ".ppm")
        except Exception:
            pass
    mon(s, "quit")
    p.wait(timeout=10)
    print(txt)
    missing = [e for e in a.expect if e not in txt]
    if missing:
        print(f"FAIL: missing {missing}", file=sys.stderr); sys.exit(1)
    print("PASS" if a.expect else "", file=sys.stderr)

if __name__ == "__main__":
    main()
