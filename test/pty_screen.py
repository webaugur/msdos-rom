#!/usr/bin/env python3
"""Drive msdos on a pseudo-terminal and print the 80x25 screen.

usage: pty_screen.py [--step 'WAIT_TEXT|KEYS|SECONDS']... -- msdos-args...
KEYS uses \\r for Enter and \\e for Escape. Each step waits for WAIT_TEXT (may be empty) up
to SECONDS, then types KEYS. The final screen is printed."""
import os, pty, sys, time, select, struct, fcntl, termios
import pyte

steps, args = [], []
argv = sys.argv[1:]
while argv:
    a = argv.pop(0)
    if a == "--step":
        steps.append(argv.pop(0))
    elif a == "--":
        args = argv
        break
pid, fd = pty.fork()
if pid == 0:
    os.environ["TERM"] = "xterm"
    os.environ["LANG"] = "C.UTF-8"
    os.execv(args[0], ["-msdos"] + args[1:])
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 25, 80, 0, 0))
scr = pyte.Screen(80, 25)
stm = pyte.ByteStream(scr)
def pump(t):
    end = time.time() + t
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.05)
        if r:
            try:
                stm.feed(os.read(fd, 65536))
            except OSError:
                return False
    return True
def show():
    return "\n".join(l.rstrip() for l in scr.display)
for st in steps:
    wait, keys, secs = st.split("|")
    end = time.time() + float(secs)
    while time.time() < end:
        if not pump(0.1):
            break
        if wait and wait in show():
            break
    keys = keys.replace("\\r", "\r").replace("\\e", "\x1b")
    if "\x1b" in keys:
        os.write(fd, keys.encode("latin-1"))  # escape sequences in one write
        pump(0.1)
    else:
        for k in keys:
            os.write(fd, k.encode("latin-1"))
            pump(0.03)
pump(1)
print(show())
try:
    os.kill(pid, 15)
except ProcessLookupError:
    pass
os.waitpid(pid, 0)
