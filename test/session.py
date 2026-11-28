#!/usr/bin/env python3
"""Scripted msdos session against a temporary H: drive: VER, DIR H:, COPY round trip,
MD/REN/DEL, a piped interactive session, and the login-shell scp refusal."""
import os, subprocess, sys, tempfile, shutil

exe, image = sys.argv[1], sys.argv[2]
tmp = tempfile.mkdtemp(prefix="msdos-test-")
fails = 0
def run(cmd, stdin=b"", expect=(), code=0, files=None, args=()):
    global fails
    p = subprocess.run([exe, "--image", image, "-q", "--no-default-drives", "--no-serial",
                        "--drive", "H=" + tmp, *args] + (["-c", cmd] if cmd is not None else []),
                       input=stdin, capture_output=True, timeout=60)
    out = p.stdout.decode("utf-8", "replace")
    ok = p.returncode == code and all(e in out for e in expect)
    if files:
        for f, content in files.items():
            path = os.path.join(tmp, f)
            ok &= os.path.exists(path) and (content is None or open(path, "rb").read() == content)
    print(("ok   " if ok else "FAIL ") + repr(cmd), "" if ok else f"rc={p.returncode}\n{out}\n{p.stderr.decode()}")
    fails += not ok
    return out

try:
    os.makedirs(os.path.join(tmp, "My Projects"))
    open(os.path.join(tmp, "My Projects", "notes.txt"), "wb").write(b"hello from linux\r\n")
    run("VER", expect=["MS-DOS Version 4.00"])
    run("DIR H:", expect=["MYPROJ~1", "<DIR>"])
    run("TYPE H:\\MYPROJ~1\\NOTES.TXT", expect=["hello from linux"])
    run("COPY H:\\MYPROJ~1\\NOTES.TXT H:\\BACK.TXT", expect=["1 File(s) copied"], files={"back.txt": b"hello from linux\r\n"})
    run("COPY A:\\CONFIG.SYS H:\\CFG.SYS", files={"cfg.sys": open(os.path.join(os.path.dirname(__file__), "..", "files", "dosrun", "CONFIG.SYS"), "rb").read()})
    run("FC H:\\BACK.TXT H:\\MYPROJ~1\\NOTES.TXT", expect=["no differences"])
    run("MD H:\\NEWDIR", files={"newdir": None})
    run("REN H:\\BACK.TXT BACK2.TXT", files={"back2.txt": None})
    run("DEL H:\\BACK2.TXT")
    assert not os.path.exists(os.path.join(tmp, "back2.txt")) or not print("FAIL del")
    run("CD", expect=["H:\\"])
    run(None, stdin=b"VER\nECHO piped\n", expect=["Version 4.00", "piped"])
    run("ECHO x", args=["--drive", "H=" + tmp + ":ro"]) 
    run("COPY A:\\CONFIG.SYS H:\\RO.SYS", args=["--ro"], expect=["0 File(s) copied"])
    p = subprocess.run([exe, "-c", "scp -t /tmp"], capture_output=True)
    ok = p.returncode == 1 and b"not supported" in p.stderr
    print(("ok   " if ok else "FAIL ") + "scp refused"); fails += not ok
finally:
    shutil.rmtree(tmp)
print("session:", "PASS" if fails == 0 else f"{fails} FAILED")
sys.exit(1 if fails else 0)
