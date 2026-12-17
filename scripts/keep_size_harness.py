"""Measures what picking a window from the fan does to its size and place.

Opens test windows in a separate process (StackFan ignores its own windows),
stacked at odd, nested sizes, then runs `stackfan.exe --pick` / `--restore-place`
/ `--stack` against them. Every placement is measured here, independently of
StackFan: GetWindowPlacement, the DWM visible frame, the z-order and the
foreground window. A WinEvent hook records every move or resize of the test
windows, so changes made after StackFan exits (FancyZones, the app itself)
show up separately from StackFan's.

    python scripts/keep_size_harness.py path\\to\\stackfan.exe [--out results.json]

The test windows briefly appear on screen and take the focus. StackFan's log
for these runs goes to a temporary folder, not %LOCALAPPDATA%\\StackFan.
"""

import ctypes
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
from ctypes import wintypes as wt

user32 = ctypes.WinDLL("user32", use_last_error=True)
dwmapi = ctypes.WinDLL("dwmapi")
shcore = ctypes.WinDLL("shcore")

LRESULT = ctypes.c_ssize_t
WNDPROC = ctypes.WINFUNCTYPE(LRESULT, wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM)
WINEVENTPROC = ctypes.WINFUNCTYPE(None, wt.HANDLE, wt.DWORD, wt.HWND, wt.LONG, wt.LONG, wt.DWORD, wt.DWORD)
MONITORENUMPROC = ctypes.WINFUNCTYPE(wt.BOOL, wt.HMONITOR, wt.HDC, ctypes.POINTER(wt.RECT), wt.LPARAM)
WNDENUMPROC = ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)

user32.DefWindowProcW.restype = LRESULT
user32.DefWindowProcW.argtypes = [wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM]
user32.CreateWindowExW.restype = wt.HWND
user32.CreateWindowExW.argtypes = [wt.DWORD, wt.LPCWSTR, wt.LPCWSTR, wt.DWORD, ctypes.c_int, ctypes.c_int,
                                   ctypes.c_int, ctypes.c_int, wt.HWND, wt.HMENU, wt.HINSTANCE, wt.LPVOID]
user32.SetWindowPos.argtypes = [wt.HWND, wt.HWND, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, wt.UINT]
user32.SetWinEventHook.restype = wt.HANDLE
user32.SetWinEventHook.argtypes = [wt.DWORD, wt.DWORD, wt.HMODULE, WINEVENTPROC, wt.DWORD, wt.DWORD, wt.DWORD]
user32.SetPropW.argtypes = [wt.HWND, wt.LPCWSTR, wt.HANDLE]
user32.GetPropW.restype = wt.HANDLE
user32.GetPropW.argtypes = [wt.HWND, wt.LPCWSTR]
user32.SetProcessDpiAwarenessContext.argtypes = [wt.HANDLE]
user32.GetForegroundWindow.restype = wt.HWND
user32.ShowWindow.argtypes = [wt.HWND, ctypes.c_int]
shcore.GetDpiForMonitor.argtypes = [wt.HMONITOR, ctypes.c_int, ctypes.POINTER(wt.UINT), ctypes.POINTER(wt.UINT)]

WS_OVERLAPPEDWINDOW = 0x00CF0000
SW_SHOWNOACTIVATE, SW_MAXIMIZE = 4, 3
SWP_NOZORDER, SWP_NOACTIVATE = 0x4, 0x10
EVENT_OBJECT_LOCATIONCHANGE = 0x800B
DWMWA_EXTENDED_FRAME_BOUNDS = 9
PER_MONITOR_AWARE_V2 = ctypes.c_void_p(-4)


class WINDOWPLACEMENT(ctypes.Structure):
    _fields_ = [("length", wt.UINT), ("flags", wt.UINT), ("showCmd", wt.UINT), ("ptMinPosition", wt.POINT),
                ("ptMaxPosition", wt.POINT), ("rcNormalPosition", wt.RECT)]


def rect(r):
    return [r.left, r.top, r.right, r.bottom]


def frame(hwnd):
    r = wt.RECT()
    dwmapi.DwmGetWindowAttribute(wt.HWND(hwnd), DWMWA_EXTENDED_FRAME_BOUNDS, ctypes.byref(r), ctypes.sizeof(r))
    return rect(r)


def window_rect(hwnd):
    r = wt.RECT()
    user32.GetWindowRect(wt.HWND(hwnd), ctypes.byref(r))
    return rect(r)


def set_frame(hwnd, f):
    """Moves a window so its visible frame is exactly `f`."""
    for _ in range(2):
        wr, wf = window_rect(hwnd), frame(hwnd)
        dl, dt, dr, db = wf[0] - wr[0], wf[1] - wr[1], wr[2] - wf[2], wr[3] - wf[3]
        user32.SetWindowPos(hwnd, None, f[0] - dl, f[1] - dt, f[2] - f[0] + dl + dr, f[3] - f[1] + dt + db,
                            SWP_NOZORDER | SWP_NOACTIVATE)


# ---- child: owns the test windows -----------------------------------------

def child(specs):
    user32.SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)
    proc = WNDPROC(lambda h, m, w, l: user32.DefWindowProcW(h, m, w, l))

    class WNDCLASSW(ctypes.Structure):
        _fields_ = [("style", wt.UINT), ("lpfnWndProc", WNDPROC), ("cbClsExtra", ctypes.c_int),
                    ("cbWndExtra", ctypes.c_int), ("hInstance", wt.HINSTANCE), ("hIcon", wt.HICON),
                    ("hCursor", wt.HANDLE), ("hbrBackground", wt.HBRUSH), ("lpszMenuName", wt.LPCWSTR),
                    ("lpszClassName", wt.LPCWSTR)]

    wc = WNDCLASSW(lpfnWndProc=proc, lpszClassName="KeepSizeHarness", hbrBackground=wt.HBRUSH(6))
    user32.RegisterClassW(ctypes.byref(wc))
    out = {}
    # Bottom first, so the last spec ends up on top.
    for s in specs:
        f = s["frame"]
        h = user32.CreateWindowExW(0, "KeepSizeHarness", "KS-" + s["name"], WS_OVERLAPPEDWINDOW, f[0], f[1],
                                   f[2] - f[0], f[3] - f[1], None, None, None, None)
        user32.ShowWindow(h, SW_SHOWNOACTIVATE)
        set_frame(h, f)
        if s.get("maximized"):
            user32.ShowWindow(h, SW_MAXIMIZE)
        out[s["name"]] = h
    print(json.dumps(out), flush=True)
    msg = wt.MSG()
    while user32.GetMessageW(ctypes.byref(msg), None, 0, 0) > 0:
        user32.TranslateMessage(ctypes.byref(msg))
        user32.DispatchMessageW(ctypes.byref(msg))


# ---- parent: drives StackFan and measures ---------------------------------

class Trace:
    """Every move/resize of the child's windows, with the frame at that moment."""

    def __init__(self, pid, names):
        self.events, self.names = [], names
        self.ready = threading.Event()
        threading.Thread(target=self._run, args=(pid,), daemon=True).start()
        self.ready.wait()

    def _run(self, pid):
        def cb(_hook, _event, hwnd, id_object, _id_child, _thread, _time):
            if id_object == 0 and hwnd in self.names:
                self.events.append((time.perf_counter(), self.names[hwnd], frame(hwnd)))

        self._cb = WINEVENTPROC(cb)
        user32.SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, None, self._cb, pid, 0, 0)
        self.ready.set()
        msg = wt.MSG()
        while user32.GetMessageW(ctypes.byref(msg), None, 0, 0) > 0:
            user32.DispatchMessageW(ctypes.byref(msg))


def monitors():
    out = []

    def cb(hmon, _hdc, r, _lp):
        x, y = wt.UINT(), wt.UINT()
        shcore.GetDpiForMonitor(hmon, 0, ctypes.byref(x), ctypes.byref(y))
        out.append({"rect": rect(r.contents), "dpi": x.value, "scale": round(x.value / 96, 2)})
        return True

    user32.EnumDisplayMonitors(None, None, MONITORENUMPROC(cb), 0)
    return out


def z_order():
    order = []
    user32.EnumWindows(WNDENUMPROC(lambda h, _: order.append(h) or True), 0)
    return order


class Session:
    def __init__(self, exe, specs, logdir):
        self.exe, self.logdir = exe, logdir
        self.child = subprocess.Popen([sys.executable, __file__, "--child", json.dumps(specs)],
                                      stdout=subprocess.PIPE, text=True)
        self.hwnds = json.loads(self.child.stdout.readline())
        self.names = {h: n for n, h in self.hwnds.items()}
        time.sleep(0.8)
        self.trace = Trace(self.child.pid, self.names)

    def measure(self):
        order = [self.names[h] for h in z_order() if h in self.names]
        out = {}
        for n, h in self.hwnds.items():
            p = WINDOWPLACEMENT(length=ctypes.sizeof(WINDOWPLACEMENT))
            user32.GetWindowPlacement(wt.HWND(h), ctypes.byref(p))
            out[n] = {"frame": frame(h), "maximized": bool(user32.IsZoomed(wt.HWND(h))),
                      "normal": rect(p.rcNormalPosition), "z": order.index(n)}
        fg = user32.GetForegroundWindow()
        return {"windows": out, "foreground": self.names.get(fg, "other")}

    def stackfan(self, *args):
        log = os.path.join(self.logdir, "StackFan", "stackfan.log")
        before = os.path.getsize(log) if os.path.exists(log) else 0
        env = dict(os.environ, LOCALAPPDATA=self.logdir)
        t0 = time.perf_counter()
        subprocess.run([self.exe, *map(str, args)], env=env, check=True)
        t1 = time.perf_counter()
        time.sleep(1.5)  # long enough for FancyZones or the app to react
        with open(log, encoding="utf-8") as f:
            f.seek(before)
            lines = [l.rstrip() for l in f]
        return t0, t1, lines

    def step(self, label, *args):
        before = self.measure()
        mark = len(self.trace.events)
        t0, t1, log = self.stackfan(*args)
        after = self.measure()
        moves = self.trace.events[mark:]
        return {
            "step": label,
            "args": list(map(str, args)),
            "log": [l[24:] for l in log],
            "before": before,
            "after": after,
            "moves_during_stackfan": [[n, f] for t, n, f in moves if t <= t1 + 0.05],
            "moves_after_stackfan": [[n, f] for t, n, f in moves if t > t1 + 0.05],
        }

    def close(self):
        self.child.kill()


def unchanged(step, names):
    b, a = step["before"]["windows"], step["after"]["windows"]
    return {n: (b[n]["frame"] == a[n]["frame"] and b[n]["maximized"] == a[n]["maximized"]
                and b[n]["normal"] == a[n]["normal"]) for n in names}


def main():
    exe = os.path.abspath(sys.argv[1])
    out_path = sys.argv[sys.argv.index("--out") + 1] if "--out" in sys.argv else None
    user32.SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)
    mons = monitors()
    primary = next(m for m in mons if m["rect"][:2] == [0, 0])
    other = next((m for m in mons if m is not primary and m["dpi"] != primary["dpi"]), None) or \
        next((m for m in mons if m is not primary), None)
    logdir = tempfile.mkdtemp(prefix="keepsize-")
    px, py = primary["rect"][:2]
    s = primary["scale"]

    def at(x, y, w, h, m=primary):
        k = m["scale"]
        return [m["rect"][0] + round(x * k), m["rect"][1] + round(y * k),
                m["rect"][0] + round((x + w) * k), m["rect"][1] + round((y + h) * k)]

    # Bottom to top. A is the window the fan is circled over. B and C are
    # nested under it at odd sizes; F sticks out (40% of it under A); D is
    # maximized behind everything.
    nested = [
        {"name": "D", "frame": at(300, 200, 900, 600), "maximized": True},
        {"name": "C", "frame": at(450, 130, 250, 500)},
        {"name": "F", "frame": at(840, 350, 400, 300)},
        {"name": "B", "frame": at(230, 200, 550, 350)},
        {"name": "A", "frame": at(100, 75, 900, 600)},
    ]
    results = {"monitors": mons, "scenarios": []}

    def scenario(name, specs, steps):
        sess = Session(exe, specs, logdir)
        try:
            h = sess.hwnds
            rec = {"scenario": name, "specs": specs, "steps": []}
            for label, fn in steps:
                rec["steps"].append(sess.step(label, *fn(h)))
            results["scenarios"].append(rec)
            return rec
        finally:
            sess.close()
            time.sleep(0.5)

    scenario("stack listing", nested, [("--stack A", lambda h: ["--stack", h["A"]])])
    scenario("keep size: nested window", nested, [
        ("keep-size pick B over A", lambda h: ["--pick", h["A"], h["B"], "--keep-size"]),
        ("keep-size pick C over B", lambda h: ["--pick", h["B"], h["C"], "--keep-size"]),
        ("keep-size pick maximized D over C", lambda h: ["--pick", h["C"], h["D"], "--keep-size"]),
    ])
    scenario("take place, then restore", nested, [
        ("take-place pick B over A", lambda h: ["--pick", h["A"], h["B"]]),
        ("take-place pick B over A again", lambda h: ["--pick", h["A"], h["B"]]),
        ("restore B", lambda h: ["--restore-place", h["B"]]),
        ("take-place pick maximized D over A", lambda h: ["--pick", h["A"], h["D"]]),
        ("restore D", lambda h: ["--restore-place", h["D"]]),
    ])
    if other:
        cross = [
            {"name": "B", "frame": at(230, 200, 550, 350)},
            {"name": "A", "frame": at(60, 120, 500, 700, other)},
        ]
        scenario(f"across monitors ({primary['scale']}x to {other['scale']}x)", cross, [
            ("take-place pick B over A on the other monitor", lambda h: ["--pick", h["A"], h["B"]]),
            ("restore B", lambda h: ["--restore-place", h["B"]]),
        ])
        scenario(f"keep size on the other monitor ({other['scale']}x)", [
            {"name": "B", "frame": at(90, 300, 380, 260, other)},
            {"name": "A", "frame": at(60, 120, 500, 700, other)},
        ], [("keep-size pick B over A", lambda h: ["--pick", h["A"], h["B"], "--keep-size"])])

    def zone_props(h):
        # As if FancyZones had snapped B into zone 1 (the property it keeps).
        user32.SetPropW(h["B"], "FancyZones_zones", wt.HANDLE(1))
        return ["--pick", h["A"], h["B"], "--keep-size"]

    rec = scenario("FancyZones-marked window, keep size", nested, [("keep-size pick B (zone prop set)", zone_props)])

    # Summaries.
    print(f"monitors: {mons}")
    for sc in results["scenarios"]:
        print(f"\n== {sc['scenario']}")
        for st in sc["steps"]:
            b, a = st["before"]["windows"], st["after"]["windows"]
            print(f"  {st['step']}")
            for l in st["log"]:
                print(f"    log: {l}")
            for n in a:
                if b[n] != a[n]:
                    print(f"    {n}: frame {b[n]['frame']} -> {a[n]['frame']}, max {b[n]['maximized']} -> "
                          f"{a[n]['maximized']}, normal {b[n]['normal']} -> {a[n]['normal']}, z {b[n]['z']} -> {a[n]['z']}")
            print(f"    foreground: {st['after']['foreground']}; moves during: {len(st['moves_during_stackfan'])}, "
                  f"after: {len(st['moves_after_stackfan'])} {st['moves_after_stackfan'][:3]}")
    if out_path:
        with open(out_path, "w", encoding="utf-8") as f:
            json.dump(results, f, indent=1)


if __name__ == "__main__":
    if len(sys.argv) > 2 and sys.argv[1] == "--child":
        child(json.loads(sys.argv[2]))
    else:
        main()
