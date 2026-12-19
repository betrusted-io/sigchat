#!/usr/bin/env python3
"""Drive a hosted-mode Xous emulation through the system menu → sigchat →
Link flow, leaving a device-name TextEntry modal up at the end.
The test wrapper (`test_link_qr.sh`) then watches the kernel log
for `Event::LinkUrl` emission to determine PASS/FAIL.

Usage: drive_link.py <window-id-hex> [--press-enter]

With `--press-enter`, sends a single Return keypress and exits —
the wrapper's retry-Enter loop uses this to accept the device-name
modal through the same XSendEvent path as the main flow.

Injects keystrokes by calling libX11's XSendEvent directly via
ctypes (more reliable than xdotool under SSH X11).
"""

import ctypes
import os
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

def press(dpy, win, root, kc, wait, label):
    ev = XEvent()
    ev.key.type = 2
    ev.key.send_event = 1
    ev.key.display = dpy
    ev.key.window = win
    ev.key.root = root
    ev.key.same_screen = 1
    ev.key.keycode = kc
    X11.XSendEvent(dpy, win, 1, 1, ctypes.byref(ev))
    X11.XFlush(dpy)
    time.sleep(0.05)
    ev.key.type = 3
    X11.XSendEvent(dpy, win, 1, 2, ctypes.byref(ev))
    X11.XFlush(dpy)
    print(f"  [{label}] kc={kc}, wait {wait}s")
    sys.stdout.flush()
    time.sleep(wait)

def main():
    if len(sys.argv) not in (2, 3) or (len(sys.argv) == 3 and sys.argv[2] != "--press-enter"):
        print("usage: drive_link.py <window-id-hex> [--press-enter]", file=sys.stderr)
        sys.exit(2)
    win = int(sys.argv[1], 0)

    dpy = X11.XOpenDisplay(DISPLAY.encode())
    if not dpy:
        print(f"ERROR: cannot open display {DISPLAY}", file=sys.stderr)
        sys.exit(1)
    root = X11.XDefaultRootWindow(dpy)

    kc_home = X11.XKeysymToKeycode(dpy, 0xFF50)
    kc_down = X11.XKeysymToKeycode(dpy, 0xFF54)
    kc_return = X11.XKeysymToKeycode(dpy, 0xFF0D)
    kc_f1 = X11.XKeysymToKeycode(dpy, 0xFFBE)

    if len(sys.argv) == 3:
        press(dpy, win, root, kc_return, 0.2, "Enter (retry-accept)")
        return

    print("=== system menu → Switch to App → sigchat ===")
    press(dpy, win, root, kc_home, 1.5, "Home → system menu")
    press(dpy, win, root, kc_down, 0.3, "Down → Switch to App...")
    press(dpy, win, root, kc_return, 2.5, "Enter → app list")
    press(dpy, win, root, kc_down, 0.3, "Down → sigchat")
    press(dpy, win, root, kc_return, 3.0, "Enter → launch sigchat")

    print("=== F1 → Link new account → Okay ===")
    press(dpy, win, root, kc_f1, 1.5, "F1 → account and settings")
    press(dpy, win, root, kc_down, 0.3, "Down → Link new account")
    press(dpy, win, root, kc_return, 0.5, "Enter → record the choice")
    for i in range(5):
        press(dpy, win, root, kc_down, 0.3, f"Down {i + 1}/5 → [ Okay ] row")
    press(dpy, win, root, kc_return, 1.0, "Enter → submit")

    print("done — driver returns; wrapper accepts device-name modal "
          "via retry-Enter loop")

if __name__ == "__main__":
    main()
