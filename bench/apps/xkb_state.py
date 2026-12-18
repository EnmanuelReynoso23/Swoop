"""Set and print the X keyboard's active group and Caps Lock: prints `group caps`.

    python3 xkb_state.py [--group N] [--caps 0|1]

Used by bench/typing_apps.sh to put the keyboard in a known state and confirm it.
"""
import argparse
import ctypes

x11 = ctypes.CDLL("libX11.so.6")
x11.XOpenDisplay.restype = ctypes.c_void_p


class XkbState(ctypes.Structure):
    _fields_ = [
        ("group", ctypes.c_ubyte),
        ("locked_group", ctypes.c_ubyte),
        ("base_group", ctypes.c_ushort),
        ("latched_group", ctypes.c_ushort),
        ("mods", ctypes.c_ubyte),
        ("base_mods", ctypes.c_ubyte),
        ("latched_mods", ctypes.c_ubyte),
        ("locked_mods", ctypes.c_ubyte),
        ("compat_state", ctypes.c_ubyte),
        ("grab_mods", ctypes.c_ubyte),
        ("compat_grab_mods", ctypes.c_ubyte),
        ("lookup_mods", ctypes.c_ubyte),
        ("compat_lookup_mods", ctypes.c_ubyte),
        ("ptr_buttons", ctypes.c_ushort),
    ]


USE_CORE_KBD = 0x100
LOCK = 2

args = argparse.ArgumentParser()
args.add_argument("--group", type=int)
args.add_argument("--caps", type=int, choices=[0, 1])
args = args.parse_args()

display = x11.XOpenDisplay(None)
if not display:
    raise SystemExit("cannot open display")
dpy = ctypes.c_void_p(display)
if args.caps is not None:
    x11.XkbLockModifiers(dpy, USE_CORE_KBD, LOCK, LOCK if args.caps else 0)
if args.group is not None:
    x11.XkbLockGroup(dpy, USE_CORE_KBD, args.group)
x11.XSync(dpy, 0)
state = XkbState()
x11.XkbGetState(ctypes.c_void_p(display), 0x100, ctypes.byref(state))
print(state.group, int(bool(state.locked_mods & 2)))
