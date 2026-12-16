"""Drives the launcher's workspace menu on test windows and measures the result.

Opens three test windows in a separate process (StackFan ignores its own
windows): A in a right-half "zone", B and C elsewhere. Then runs one
`stackfan.exe --workspace` process, which builds and runs the same menu a
right-click on A's preview in the launcher would (workspace_menu::build /
run): pair B beside A, pair C below B, focus C, step out, show the whole
arrangement, end it. No file manager is opened, and only the test windows can
move. A WinEvent hook records every move of the test windows, so each step's
frames are measured here, independently of StackFan's own log.

    python scripts/workspace_harness.py path\\to\\stackfan.exe [--out results.json] [--offscreen]

The test windows briefly appear on screen and may take the focus. With
`--offscreen` the whole run happens on a separate, never-shown Win32 desktop
instead: same calls, nothing on screen, no focus taken. DWM doesn't draw that
desktop, so frames there are window rectangles (invisible borders included),
and virtual-desktop checks answer "don't know". StackFan's log and settings
for this run go to a temporary folder, not %LOCALAPPDATA%\\StackFan.
"""

import json
import os
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(__file__))
import keep_size_harness as ks  # noqa: E402  (window helpers, WinEvent trace)

import ctypes  # noqa: E402
from ctypes import wintypes as wt  # noqa: E402

user32 = ks.user32
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)


def frame(hwnd):
    """The DWM visible frame, or the window rectangle where DWM doesn't draw."""
    r = wt.RECT()
    hr = ks.dwmapi.DwmGetWindowAttribute(wt.HWND(hwnd), ks.DWMWA_EXTENDED_FRAME_BOUNDS, ctypes.byref(r), ctypes.sizeof(r))
    return ks.rect(r) if hr == 0 and (r.right - r.left) > 0 else ks.window_rect(hwnd)


ks.frame = frame  # the trace and window setup measure the same way


class STARTUPINFOW(ctypes.Structure):
    _fields_ = [("cb", wt.DWORD), ("lpReserved", wt.LPWSTR), ("lpDesktop", wt.LPWSTR), ("lpTitle", wt.LPWSTR),
                ("dwX", wt.DWORD), ("dwY", wt.DWORD), ("dwXSize", wt.DWORD), ("dwYSize", wt.DWORD),
                ("dwXCountChars", wt.DWORD), ("dwYCountChars", wt.DWORD), ("dwFillAttribute", wt.DWORD),
                ("dwFlags", wt.DWORD), ("wShowWindow", wt.WORD), ("cbReserved2", wt.WORD),
                ("lpReserved2", ctypes.c_void_p), ("hStdInput", wt.HANDLE), ("hStdOutput", wt.HANDLE),
                ("hStdError", wt.HANDLE)]


class PROCESS_INFORMATION(ctypes.Structure):
    _fields_ = [("hProcess", wt.HANDLE), ("hThread", wt.HANDLE), ("dwProcessId", wt.DWORD), ("dwThreadId", wt.DWORD)]


def run_offscreen(argv):
    """Runs this script again (without --offscreen) on a new hidden desktop and waits for it."""
    user32.CreateDesktopW.restype = wt.HANDLE
    name = "StackFanHarness%d" % os.getpid()
    desk = user32.CreateDesktopW(name, None, None, 0, 0x10000000, None)  # GENERIC_ALL
    if not desk:
        raise OSError(ctypes.get_last_error(), "CreateDesktopW")
    si = STARTUPINFOW(cb=ctypes.sizeof(STARTUPINFOW), lpDesktop="WinSta0\\" + name)
    pi = PROCESS_INFORMATION()
    cmd = subprocess.list2cmdline([sys.executable, __file__, *[a for a in argv if a != "--offscreen"]])
    ok = kernel32.CreateProcessW(None, ctypes.create_unicode_buffer(cmd), None, None, False, 0x08000000, None, None,
                                 ctypes.byref(si), ctypes.byref(pi))  # CREATE_NO_WINDOW
    if not ok:
        raise OSError(ctypes.get_last_error(), "CreateProcessW")
    kernel32.WaitForSingleObject(pi.hProcess, 120000)
    code = wt.DWORD()
    kernel32.GetExitCodeProcess(pi.hProcess, ctypes.byref(code))
    kernel32.CloseHandle(pi.hProcess)
    kernel32.CloseHandle(pi.hThread)
    user32.CloseDesktop(desk)
    return code.value


def work_area():
    import ctypes
    from ctypes import wintypes as wt
    r = wt.RECT()
    user32.SystemParametersInfoW(0x0030, 0, ctypes.byref(r), 0)  # SPI_GETWORKAREA, primary monitor
    return ks.rect(r)


def main():
    if len(sys.argv) >= 3 and sys.argv[1] == "--child":
        ks.child(json.loads(sys.argv[2]))
        return
    if "--offscreen" in sys.argv:
        if "--out" not in sys.argv:
            sys.exit("--offscreen needs --out (the hidden run has no console)")
        code = run_offscreen(sys.argv[1:])
        out = sys.argv[sys.argv.index("--out") + 1]
        with open(out, encoding="utf-8") as f:
            result = json.load(f)
        for k, v in result["checks"].items():
            print(("PASS " if v else "FAIL ") + k)
        print("\n".join(result["log"]))
        sys.exit(code)
    exe = sys.argv[1]
    out_path = sys.argv[sys.argv.index("--out") + 1] if "--out" in sys.argv else None
    ks.user32.SetProcessDpiAwarenessContext(ks.PER_MONITOR_AWARE_V2)
    w = work_area()
    mid = (w[0] + w[2]) // 2
    zone = [mid, w[1], w[2], w[3]]
    specs = [
        {"name": "C", "frame": [w[0] + 40, w[1] + 300, w[0] + 540, w[1] + 700]},
        {"name": "B", "frame": [w[0] + 80, w[1] + 60, w[0] + 680, w[1] + 460]},
        {"name": "A", "frame": zone},
    ]
    logdir = tempfile.mkdtemp(prefix="stackfan-ws-")
    # The script's own copy of the child, with WS- titles, so the menu lists them by name.
    child = subprocess.Popen([sys.executable, __file__, "--child", json.dumps(specs)], stdout=subprocess.PIPE, text=True)
    hwnds = json.loads(child.stdout.readline())
    names = {h: n for n, h in hwnds.items()}
    time.sleep(0.8)
    trace = ks.Trace(child.pid, names)
    before = {n: ks.frame(h) for n, h in hwnds.items()}
    steps = [
        "menu",
        "pick open window: side by side > KS-B",
        f"target {hwnds['B']}",
        "pick open window: top and bottom > KS-C",
        "wait 300",
        "pick Focus this region",
        "wait 300",
        "pick Step out",
        "wait 300",
        "pick whole arrangement",
        "wait 300",
        "pick End the arrangement",
        "wait 300",
        # The preference for other apps: a manager that isn't installed is named, not opened.
        f"target {hwnds['A']}",
        "pick File manager for other apps > File Explorer",
        "menu",
    ]
    env = dict(os.environ, LOCALAPPDATA=logdir)
    t0 = time.perf_counter()
    subprocess.run([exe, "--workspace", str(hwnds["A"]), *steps], env=env, check=True)
    elapsed = time.perf_counter() - t0
    time.sleep(1.0)
    after = {n: ks.frame(h) for n, h in hwnds.items()}
    with open(os.path.join(logdir, "StackFan", "stackfan.log"), encoding="utf-8") as f:
        log = [l.rstrip() for l in f]
    moves = [{"t": round(t - t0, 3), "window": n, "frame": fr} for t, n, fr in trace.events if t >= t0]
    alive = {n: bool(user32.IsWindow(h)) for n, h in hwnds.items()}
    child.kill()

    def inside(f):
        return f[0] >= zone[0] and f[1] >= zone[1] and f[2] <= zone[2] and f[3] <= zone[3]

    # Frames each window passed through, in order, without repeats.
    path = {n: [] for n in hwnds}
    for m in moves:
        if not path[m["window"]] or path[m["window"]][-1] != m["frame"]:
            path[m["window"]].append(m["frame"])
    checks = {
        "every frame while arranged stays inside the zone": all(
            inside(f) for n in "BC" for f in path[n][:-1]) and all(inside(f) for f in path["A"][:-1]),
        "A, B and C are back where they were": after == before,
        "no test window was closed": all(alive.values()),
        "every step was carried out": not any("-> Some(Err" in l or "no enabled item" in l for l in log),
    }
    result = {"desktop": "hidden" if not user32.GetForegroundWindow() else "shown", "zone": zone, "before": before, "after": after, "paths": path, "checks": checks,
              "elapsed_s": round(elapsed, 2), "log": [l for l in log if "workspace" in l], "moves": moves}
    text = json.dumps(result, indent=1)
    if out_path:
        with open(out_path, "w", encoding="utf-8") as f:
            f.write(text)
    for k, v in checks.items():
        print(("PASS " if v else "FAIL ") + k)
    print("\n".join(result["log"]))
    sys.exit(0 if all(checks.values()) else 1)


if __name__ == "__main__":
    main()
