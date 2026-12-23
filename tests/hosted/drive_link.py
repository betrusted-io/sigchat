#!/usr/bin/env python3
"""Drive a hosted-mode Xous emulation through the system menu → sigchat →
Link flow and accept the default device name, so that sigchat asks for a
link address. Each step waits for the line in the kernel log that shows
the previous one arrived; a line that does not come ends the driver with
an error that names the step.

Usage: drive_link.py <window-id-hex> <kernel-log>

Injects keystrokes by calling libX11's XSendEvent directly via
ctypes (more reliable than xdotool under SSH X11).
"""

import ctypes
import os
import re
import sys
import time

DISPLAY = os.environ.get("DISPLAY", "localhost:10.0")

X11 = ctypes.cdll.LoadLibrary("libX11.so.6")
c_ulong, c_int, c_uint = ctypes.c_ulong, ctypes.c_int, ctypes.c_uint
X11.XOpenDisplay.restype = ctypes.c_void_p
X11.XOpenDisplay.argtypes = [ctypes.c_char_p]
X11.XSync.argtypes = [ctypes.c_void_p, c_int]
X11.XDefaultRootWindow.restype = c_ulong
X11.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
X11.XKeysymToKeycode.restype = c_uint
X11.XKeysymToKeycode.argtypes = [ctypes.c_void_p, c_ulong]
X11.XFlush.argtypes = [ctypes.c_void_p]
X11.XSendEvent.restype = c_int
X11.XSendEvent.argtypes = [ctypes.c_void_p, c_ulong, c_int, c_ulong, ctypes.c_void_p]

class XEvent(ctypes.Union):
    class XKeyEvent(ctypes.Structure):
        _fields_ = [
            ("type", c_int), ("serial", c_ulong), ("send_event", c_int),
            ("display", ctypes.c_void_p), ("window", c_ulong), ("root", c_ulong),
            ("subwindow", c_ulong), ("time", c_ulong),
            ("x", c_int), ("y", c_int), ("x_root", c_int), ("y_root", c_int),
            ("state", c_uint), ("keycode", c_uint), ("same_screen", c_int),
        ]
    _fields_ = [("key", XKeyEvent), ("pad", ctypes.c_char * 192)]

def wait_for(log, pattern, start, timeout, what):
    deadline = time.monotonic() + timeout
    while True:
        with open(log, "rb") as f:
            f.seek(start)
            m = re.search(pattern, f.read())
        if m:
            return start + m.end()
        if time.monotonic() > deadline:
            sys.exit(f"ERROR: {what}: not seen in the kernel log within {timeout}s")
        time.sleep(0.1)

def press(dpy, win, root, log, keysym, label):
    start = os.path.getsize(log)
    ev = XEvent()
    ev.key.type = 2
    ev.key.send_event = 1
    ev.key.display = dpy
    ev.key.window = win
    ev.key.root = root
    ev.key.same_screen = 1
    ev.key.keycode = X11.XKeysymToKeycode(dpy, keysym)
    X11.XSendEvent(dpy, win, 1, 1, ctypes.byref(ev))
    X11.XFlush(dpy)
    time.sleep(0.05)
    ev.key.type = 3
    X11.XSendEvent(dpy, win, 1, 2, ctypes.byref(ev))
    X11.XFlush(dpy)
    print(f"  [{label}]")
    return wait_for(log, rb"keyboard: injecting key", start, 10, f"key '{label}'")

def main():
    sys.stdout.reconfigure(line_buffering=True)
    if len(sys.argv) != 3:
        print("usage: drive_link.py <window-id-hex> <kernel-log>", file=sys.stderr)
        sys.exit(2)
    win = int(sys.argv[1], 0)
    log = sys.argv[2]

    dpy = X11.XOpenDisplay(DISPLAY.encode())
    if not dpy:
        print(f"ERROR: cannot open display {DISPLAY}", file=sys.stderr)
        sys.exit(1)
    root = X11.XDefaultRootWindow(dpy)

    home, down, enter, f1 = 0xFF50, 0xFF54, 0xFF0D, 0xFFBE

    def key(keysym, label):
        return press(dpy, win, root, log, keysym, label)

    print("=== system menu → Switch to App → sigchat ===")
    wait_for(log, rb"chat::ui: (read dialogue|Dialogue created)", 0, 60, "sigchat's boot screen")
    pos = key(home, "Home → system menu")
    wait_for(log, rb"allow_mainmenu: true", pos, 10, "system menu")
    time.sleep(1.5)
    key(down, "Down → Switch to App...")
    key(enter, "Enter → app list")
    time.sleep(2.5)
    key(down, "Down → sigchat")
    pos = key(enter, "Enter → launch sigchat")
    wait_for(log, rb"sigchat: got Chat UI Event", pos, 30, "sigchat in the foreground")

    print("=== F1 → Link new account → Okay ===")
    pos = key(f1, "F1 → account and settings")
    pos = wait_for(log, rb"chat::ui: Event F1", pos, 30, "F1 in sigchat")
    wait_for(log, rb"ChatOp::GamChangeFocus", pos, 30, "account and settings dialog")
    key(down, "Down → Link new account")
    key(enter, "Enter → record the choice")
    for i in range(5):
        key(down, f"Down {i + 1}/5 → [ Okay ] row")
    pos = key(enter, "Enter → submit")

    print("=== device name → accept the default ===")
    pos = wait_for(log, rb"modals: setting growable to", pos, 30, "device name dialog")
    wait_for(log, rb"ChatOp::GamChangeFocus", pos, 30, "device name dialog in the foreground")
    pos = key(enter, "Enter → accept the device name")
    wait_for(log, rb"worker: Cmd::LinkDevice received", pos, 30, "link request")
    print("done: sigchat is asking for a link address")

if __name__ == "__main__":
    main()
