#!/usr/bin/env python3
"""Run msdos as a login shell (argv0 '-msdos') on a pseudo-terminal, type VER, DIR and EXIT,
check the screen output and the exit status."""
import os, pty, sys, time, select, struct, fcntl, termios, re
import pyte  # pip install pyte (terminal emulator used to read the screen)

exe = sys.argv[1]
image = sys.argv[2]
pid, fd = pty.fork()
if pid == 0:
    os.environ["TERM"] = "xterm-256color"
    os.environ["LANG"] = "C.UTF-8"
    os.execv(exe, ["-msdos", "--image", image, "-q"] + sys.argv[3:])
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 25, 80, 0, 0))
out = b""
scr = pyte.Screen(80, 25)
stm = pyte.ByteStream(scr)
def text():
    return "\n".join(scr.display)
def pump(t):
    global out
    end = time.time() + t
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.05)
        if r:
            try:
                d = os.read(fd, 65536)
                out += d
                stm.feed(d)
            except OSError:
                return
def wait_for(s, t=20):
    end = time.time() + t
    while time.time() < end:
        pump(0.1)
        if s.decode() in text():
            return True
    return False
ok = wait_for(b">")
os.write(fd, b"VER\r")
ok &= wait_for(b"Version 4.00")
os.write(fd, b"DIR A:\\COMMAND.COM\r")
ok &= wait_for(b"37556")
os.write(fd, b"EXIT\r")
pump(2)
_, status = os.waitpid(pid, 0)
print("\n".join(l.rstrip() for l in scr.display).rstrip())
code = os.waitstatus_to_exitcode(status)
print("exit status", code, "screen ok" if ok else "SCREEN MISMATCH")
sys.exit(0 if ok and code == 0 else 1)
