#!/usr/bin/env python3
"""Close the app from its window and require a clean exit.

Usage: python scripts/test-clean-exit.py target/package/windows/flectar-mail.exe [--gdi | --gpu | --look]

Starts the app with the current user's profile (a fresh one on CI), waits
until its local data is ready, posts WM_CLOSE to its window the way the title
bar's close button does, and fails unless the process then exits with code 0.
Before that, each of its windows must lie inside the work area of its monitor.
Only a close from the window runs the full shutdown: ending the event loop
while the window is still shown keeps the window's state alive. A profile
that this run created is removed afterwards, so later checks, such as the
Store package test, start from a clean profile. Windows only.

A fresh profile starts in CPU mode, which must present its frames through a
DXGI swap chain rather than GDI blits that tear (#343). With --gdi it must use
the GDI fallback that SLINT_SOFTWARE_GDI selects. With --gpu it starts in GPU
mode, which must draw through DX12 and compile its shaders with the
dxcompiler.dll the package ships. Without that DLL wgpu falls back to Windows'
own d3dcompiler_47.dll, which holds the window back for seconds (#608). The
runners have no GPU, so SLINT_WGPU_CPU lets the renderer take Windows' software
adapter. The result line includes the app's memory once it is ready, so the
modes can be compared.

With --gpu the app also closes its window to the tray and brings it back by
itself, the way it does for a user. The window is destroyed in the tray, so
the return sets the GPU up again. It must do that in the same process: when
it cannot, the app goes on in CPU mode in a new one (#738).

Without --gdi it also maximizes the window and changes the display scale up a
step and back, as Settings does. The app must keep running and the window must
stay maximized (#777).

The Windows-style look ships beside the program as a library, which the
program loads only when that look is chosen (src/system_look.rs). With --look
the app starts in it and must run from that library. In every other mode the
library must stay unloaded, so that Flectar Mail's own look pays nothing for
it.
"""
import ctypes
import json
import os
import queue
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

METRIC_PREFIX = "FLECTAR_STARTUP_METRIC "
RENDERER_PREFIX = "FLECTAR_RENDERER "
DXGI_PRESENT = "Slint: Presenting software frames through DXGI"
GDI_FALLBACK = "Presenting through DXGI"
READY_EVENT = "core_ready_frame"
READY_SECONDS = 180
GPU_READY_SECONDS = 60
# How long after its data is ready the app closes its window to the tray, and
# how long after that it shows it again. Its memory is measured before.
TRAY_SECONDS = 10
TRAY_RETURN_SECONDS = 60
SHADER_COMPILER = "dxcompiler.dll"
LOOK_LIBRARY = "flectar-mail-look.dll"
SYSTEM_SHADER_COMPILER = "d3dcompiler_47.dll"
SETTLE_SECONDS = 2
EXIT_SECONDS = 30
WM_CLOSE = 0x0010
GW_OWNER = 4
GWL_EXSTYLE = -20
WS_EX_TOOLWINDOW = 0x00000080
SW_MAXIMIZE = 3
SCALE_SECONDS = 5
# The display scales Settings offers, in percent.
SCALE_STEPS = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500]


def read_lines(stream, lines):
    for line in iter(stream.readline, b""):
        lines.put(line.decode("utf-8", errors="replace").rstrip())
    lines.put(None)


def wait_until_ready(process, lines, output):
    deadline = time.monotonic() + READY_SECONDS
    while time.monotonic() < deadline:
        try:
            line = lines.get(timeout=0.5)
        except queue.Empty:
            continue
        if line is None:
            process.wait()
            fail(f"the app exited with {exit_code(process.returncode)} before it was ready", output)
        output.append(line)
        if line.startswith(METRIC_PREFIX):
            try:
                event = json.loads(line[len(METRIC_PREFIX):]).get("event")
            except ValueError:
                continue
            if event == READY_EVENT:
                return
    fail(f"the app was not ready within {READY_SECONDS} s", output)


def drain(lines, output, seconds):
    deadline = time.monotonic() + seconds
    while (remaining := deadline - time.monotonic()) > 0:
        try:
            line = lines.get(timeout=remaining)
        except queue.Empty:
            return
        if line is None:
            return
        output.append(line)


def renderer_event(output, name):
    """The payload of the app's first FLECTAR_RENDERER line for this event."""
    for line in output:
        if line.startswith(RENDERER_PREFIX):
            try:
                payload = json.loads(line[len(RENDERER_PREFIX):])
            except ValueError:
                continue
            if payload.get("event") == name:
                return payload
    return None


def event_line(output, prefix, name, start=0):
    """The index of the first line from `start` on that reports this event
    after `prefix`, or None."""
    for index in range(start, len(output)):
        line = output[index]
        if line.startswith(prefix):
            try:
                if json.loads(line[len(prefix):]).get("event") == name:
                    return index
            except ValueError:
                continue
    return None


def tray_return(process, lines, output):
    """Wait until the app has closed its window to the tray and shown it again.

    GPU mode must be ready again after the window was hidden, with a window
    of the same process.
    """
    deadline = time.monotonic() + TRAY_RETURN_SECONDS
    hidden = None
    while time.monotonic() < deadline:
        drain(lines, output, 0.5)
        if process.poll() is not None:
            drain(lines, output, 5)
            fail(f"the app exited with {exit_code(process.returncode)} on its way to the tray and back", output)
        if hidden is None:
            hidden = event_line(output, METRIC_PREFIX, "tray_hidden")
        if (
            hidden is not None
            and event_line(output, RENDERER_PREFIX, "gpu_ready", hidden) is not None
            and app_windows(process.pid)
        ):
            break
    else:
        stage = "it never went there" if hidden is None else "after it was hidden"
        fail(f"the window did not come back from the tray within {TRAY_RETURN_SECONDS} s ({stage})", output)
    # The first frames after a return settle before the window is measured.
    drain(lines, output, SETTLE_SECONDS)


def loaded_modules(pid):
    """The lowercase file names of the DLLs the process has loaded."""
    listed = subprocess.run(
        ["tasklist", "/m", "/fi", f"PID eq {pid}", "/fo", "csv", "/nh"],
        capture_output=True, text=True, check=True,
    ).stdout
    names = set()
    for line in listed.splitlines():
        columns = line.split('","')
        if len(columns) >= 3:
            names.update(name.strip().lower() for name in columns[2].strip('"').split(","))
    return names


def app_windows(pid):
    """The process's windows that the taskbar lists, which its close button
    and Task Manager's End task close.

    Helper windows are left alone. winit keeps a visible tool window for its
    own messages, and closing it would destroy it along with the event loop's
    wakeups, so the app could never quit.
    """
    from ctypes import wintypes

    user32 = ctypes.WinDLL("user32", use_last_error=True)
    enum_proc = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    user32.EnumWindows.argtypes = [enum_proc, wintypes.LPARAM]
    user32.EnumWindows.restype = wintypes.BOOL
    user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    user32.GetWindowThreadProcessId.restype = wintypes.DWORD
    user32.IsWindowVisible.argtypes = [wintypes.HWND]
    user32.IsWindowVisible.restype = wintypes.BOOL
    user32.GetWindow.argtypes = [wintypes.HWND, wintypes.UINT]
    user32.GetWindow.restype = wintypes.HWND
    user32.GetWindowLongW.argtypes = [wintypes.HWND, ctypes.c_int]
    user32.GetWindowLongW.restype = wintypes.LONG

    windows = []

    def collect(hwnd, _):
        process = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(process))
        if (
            process.value == pid
            and user32.IsWindowVisible(hwnd)
            and not user32.GetWindow(hwnd, GW_OWNER)
            and not user32.GetWindowLongW(hwnd, GWL_EXSTYLE) & WS_EX_TOOLWINDOW
        ):
            windows.append(hwnd)
        return True

    if not user32.EnumWindows(enum_proc(collect), 0):
        raise ctypes.WinError(ctypes.get_last_error())
    return windows


def close_windows(pid):
    from ctypes import wintypes

    user32 = ctypes.WinDLL("user32", use_last_error=True)
    user32.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
    user32.PostMessageW.restype = wintypes.BOOL
    windows = app_windows(pid)
    for hwnd in windows:
        if not user32.PostMessageW(hwnd, WM_CLOSE, 0, 0):
            raise ctypes.WinError(ctypes.get_last_error())
    return len(windows)


def windows_outside_work_area(pid):
    """The app's windows that reach beyond the work area of their monitor, as
    (window, work area) rectangles in physical pixels.

    Windows places a new window without checking that it fits, so a window
    larger than the screen would open partly behind the taskbar or past the
    screen edge (#433). The runners' 1024 by 768 screen is smaller than the
    main window's preferred size.
    """
    from ctypes import wintypes

    class MonitorInfo(ctypes.Structure):
        _fields_ = [
            ("cbSize", wintypes.DWORD),
            ("rcMonitor", wintypes.RECT),
            ("rcWork", wintypes.RECT),
            ("dwFlags", wintypes.DWORD),
        ]

    user32 = ctypes.WinDLL("user32", use_last_error=True)
    user32.SetThreadDpiAwarenessContext.argtypes = [wintypes.HANDLE]
    user32.SetThreadDpiAwarenessContext.restype = wintypes.HANDLE
    user32.GetWindowRect.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.RECT)]
    user32.GetWindowRect.restype = wintypes.BOOL
    user32.MonitorFromWindow.argtypes = [wintypes.HWND, wintypes.DWORD]
    user32.MonitorFromWindow.restype = wintypes.HMONITOR
    user32.GetMonitorInfoW.argtypes = [wintypes.HMONITOR, ctypes.POINTER(MonitorInfo)]
    user32.GetMonitorInfoW.restype = wintypes.BOOL
    # Physical pixels, as the app sees them: per-monitor aware v2.
    user32.SetThreadDpiAwarenessContext(wintypes.HANDLE(-4))
    outside = []
    for hwnd in app_windows(pid):
        window = wintypes.RECT()
        if not user32.GetWindowRect(hwnd, ctypes.byref(window)):
            raise ctypes.WinError(ctypes.get_last_error())
        # MONITOR_DEFAULTTONEAREST
        monitor = MonitorInfo(cbSize=ctypes.sizeof(MonitorInfo))
        if not user32.GetMonitorInfoW(user32.MonitorFromWindow(hwnd, 2), ctypes.byref(monitor)):
            raise ctypes.WinError(ctypes.get_last_error())
        work = monitor.rcWork
        if (window.left < work.left or window.top < work.top
                or window.right > work.right or window.bottom > work.bottom):
            rectangles = [(r.left, r.top, r.right, r.bottom) for r in (window, work)]
            outside.append(tuple(rectangles))
    return outside


class DisplayScale:
    """The scale of the first active display, read and set as Settings does.

    Windows doesn't document these DisplayConfigGetDeviceInfo and
    DisplayConfigSetDeviceInfo request types (-3 and -4). They count scales
    as steps of SCALE_STEPS from the recommended one, and a change sends the
    app's windows WM_DPICHANGED as a change in Settings does.
    """

    def __init__(self):
        from ctypes import wintypes

        class Luid(ctypes.Structure):
            _fields_ = [("LowPart", wintypes.DWORD), ("HighPart", wintypes.LONG)]

        class Header(ctypes.Structure):
            _fields_ = [
                ("type", ctypes.c_int32),
                ("size", ctypes.c_uint32),
                ("adapterId", Luid),
                ("id", ctypes.c_uint32),
            ]

        class Get(ctypes.Structure):
            _fields_ = [
                ("header", Header),
                ("minimum", ctypes.c_int32),
                ("current", ctypes.c_int32),
                ("maximum", ctypes.c_int32),
            ]

        class Set(ctypes.Structure):
            _fields_ = [("header", Header), ("relative", ctypes.c_int32)]

        self.luid, self.get_request, self.set_request = Luid, Get, Set
        count = ctypes.POINTER(wintypes.UINT)
        self.user32 = ctypes.WinDLL("user32", use_last_error=True)
        self.user32.GetDisplayConfigBufferSizes.argtypes = [wintypes.UINT, count, count]
        self.user32.GetDisplayConfigBufferSizes.restype = wintypes.LONG
        self.user32.QueryDisplayConfig.argtypes = [
            wintypes.UINT, count, ctypes.c_void_p, count, ctypes.c_void_p, ctypes.c_void_p]
        self.user32.QueryDisplayConfig.restype = wintypes.LONG
        self.user32.DisplayConfigGetDeviceInfo.argtypes = [ctypes.c_void_p]
        self.user32.DisplayConfigGetDeviceInfo.restype = wintypes.LONG
        self.user32.DisplayConfigSetDeviceInfo.argtypes = [ctypes.c_void_p]
        self.user32.DisplayConfigSetDeviceInfo.restype = wintypes.LONG

    def request(self, kind, structure):
        from ctypes import wintypes

        paths, modes = wintypes.UINT(), wintypes.UINT()
        # QDC_ONLY_ACTIVE_PATHS
        code = self.user32.GetDisplayConfigBufferSizes(2, ctypes.byref(paths), ctypes.byref(modes))
        if code:
            raise OSError(f"GetDisplayConfigBufferSizes failed with {code}")
        # DISPLAYCONFIG_PATH_INFO takes 72 bytes and DISPLAYCONFIG_MODE_INFO 64.
        path_info = (ctypes.c_ubyte * (72 * paths.value))()
        mode_info = (ctypes.c_ubyte * (64 * modes.value))()
        code = self.user32.QueryDisplayConfig(
            2, ctypes.byref(paths), path_info, ctypes.byref(modes), mode_info, None)
        if code or not paths.value:
            raise OSError(f"QueryDisplayConfig failed with {code}")
        request = structure()
        request.header.type = kind
        request.header.size = ctypes.sizeof(structure)
        # The first path starts with the adapter and id of its source.
        request.header.adapterId = self.luid.from_buffer_copy(bytes(path_info[:8]))
        request.header.id = int.from_bytes(bytes(path_info[8:12]), "little")
        return request

    def steps(self):
        """The recommended, current and largest scale, as indices into SCALE_STEPS."""
        query = self.request(-3, self.get_request)
        code = self.user32.DisplayConfigGetDeviceInfo(ctypes.byref(query))
        if code:
            raise OSError(f"DisplayConfigGetDeviceInfo failed with {code}")
        recommended = -query.minimum
        return recommended, recommended + query.current, recommended + query.maximum

    def set(self, step):
        recommended = self.steps()[0]
        change = self.request(-4, self.set_request)
        change.relative = step - recommended
        code = self.user32.DisplayConfigSetDeviceInfo(ctypes.byref(change))
        if code:
            raise OSError(f"DisplayConfigSetDeviceInfo failed with {code}")


def maximized_scale_change(process, lines, output):
    """Maximize the window, then change the display scale up a step and back.

    Slint kept a maximized window's logical size from the old scale, so at
    the larger scale the software renderer panicked, and at the smaller one
    the window was un-maximized (#777). The scale goes back to what it was
    even when the check fails. Returns a note for the result line, which says
    when the display offers no larger scale to check with.
    """
    from ctypes import wintypes

    user32 = ctypes.WinDLL("user32", use_last_error=True)
    user32.ShowWindowAsync.argtypes = [wintypes.HWND, ctypes.c_int]
    user32.ShowWindowAsync.restype = wintypes.BOOL
    user32.IsZoomed.argtypes = [wintypes.HWND]
    user32.IsZoomed.restype = wintypes.BOOL
    windows = app_windows(process.pid)
    if not windows:
        fail("the app showed no window to maximize", output)
    window = windows[0]

    def require_running(after):
        try:
            process.wait(timeout=1)
        except subprocess.TimeoutExpired:
            return
        drain(lines, output, 1)
        fail(f"the app exited with {exit_code(process.returncode)} {after}", output)

    user32.ShowWindowAsync(window, SW_MAXIMIZE)
    drain(lines, output, SETTLE_SECONDS)
    require_running("when its window was maximized")
    if not user32.IsZoomed(window):
        fail("the window did not maximize", output)
    try:
        display = DisplayScale()
        _, start, largest = display.steps()
    except OSError as error:
        return f"display scale check skipped ({error}), "
    if largest <= start:
        return f"display scale check skipped (nothing above {SCALE_STEPS[start]}%), "
    try:
        for step in (start + 1, start):
            scale = f"{SCALE_STEPS[step]}%"
            try:
                display.set(step)
            except OSError as error:
                return f"display scale check skipped at {scale} ({error}), "
            drain(lines, output, SCALE_SECONDS)
            require_running(f"when the display scale changed to {scale} under its maximized window")
            if not user32.IsZoomed(window):
                fail(f"the window was no longer maximized at {scale}", output)
    finally:
        try:
            if display.steps()[1] != start:
                display.set(start)
        except OSError as error:
            print(f"warning: could not put the display scale back: {error}", file=sys.stderr)
    return f"stayed maximized at {SCALE_STEPS[start + 1]}% and back at {SCALE_STEPS[start]}%, "


def profile_dirs():
    """The desktop profile: data under %APPDATA%, caches under %LOCALAPPDATA%."""
    return [Path(os.environ[name]) / "flectar-mail" for name in ("APPDATA", "LOCALAPPDATA")]


def remove(paths):
    for path in paths:
        if path.exists():
            try:
                shutil.rmtree(path)
            except OSError as error:
                print(f"warning: could not remove {path}: {error}", file=sys.stderr)


def memory(pid):
    """The process's private bytes and working set, in MiB."""
    from ctypes import wintypes

    class Counters(ctypes.Structure):
        _fields_ = [
            ("cb", wintypes.DWORD),
            ("PageFaultCount", wintypes.DWORD),
            ("PeakWorkingSetSize", ctypes.c_size_t),
            ("WorkingSetSize", ctypes.c_size_t),
            ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
            ("QuotaPagedPoolUsage", ctypes.c_size_t),
            ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
            ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
            ("PagefileUsage", ctypes.c_size_t),
            ("PeakPagefileUsage", ctypes.c_size_t),
            ("PrivateUsage", ctypes.c_size_t),
        ]

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel32.OpenProcess.restype = wintypes.HANDLE
    kernel32.K32GetProcessMemoryInfo.argtypes = [
        wintypes.HANDLE, ctypes.POINTER(Counters), wintypes.DWORD]
    kernel32.K32GetProcessMemoryInfo.restype = wintypes.BOOL
    kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    # PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ
    handle = kernel32.OpenProcess(0x1000 | 0x0010, False, pid)
    if not handle:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        counters = Counters(cb=ctypes.sizeof(Counters))
        if not kernel32.K32GetProcessMemoryInfo(handle, ctypes.byref(counters), counters.cb):
            raise ctypes.WinError(ctypes.get_last_error())
    finally:
        kernel32.CloseHandle(handle)
    return counters.PrivateUsage / 1048576, counters.WorkingSetSize / 1048576


def exit_code(code):
    return f"{code & 0xFFFFFFFF:#010x}" if code < 0 or code > 255 else str(code)


def fail(message, output):
    print(f"FAIL: {message}", file=sys.stderr)
    print("\n".join(output[-40:]), file=sys.stderr)
    sys.exit(1)


def main(binary, mode):
    if os.name != "nt":
        sys.exit("test-clean-exit.py closes a native Windows window; run it on Windows")
    environment = dict(os.environ, FLECTAR_STARTUP_METRICS="1")
    if mode == "GDI":
        environment["SLINT_SOFTWARE_GDI"] = "1"
    if mode == "GPU":
        environment.update(
            FLECTAR_RENDERER="gpu",
            SLINT_WGPU_CPU="1",
            FLECTAR_BENCHMARK_TRAY_INTERVAL_MS=str(TRAY_SECONDS * 1000),
        )
    # A look chosen on the machine must not decide what the other modes test.
    environment["FLECTAR_LOOK"] = "windows" if mode == "LOOK" else "flectar"
    # Only a profile this run creates is removed, never one that was there.
    created = [path for path in profile_dirs() if not path.exists()]
    process = subprocess.Popen(
        [binary],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        env=environment,
    )
    lines = queue.Queue()
    threading.Thread(target=read_lines, args=(process.stderr, lines), daemon=True).start()
    output = []
    try:
        started = time.monotonic()
        wait_until_ready(process, lines, output)
        ready = time.monotonic() - started
        time.sleep(SETTLE_SECONDS)
        if process.poll() is not None:
            drain(lines, output, 5)
            fail(f"the app exited with {exit_code(process.returncode)} before it was closed", output)
        if mode == "GPU":
            deadline = time.monotonic() + GPU_READY_SECONDS
            while (gpu := renderer_event(output, "gpu_ready")) is None and time.monotonic() < deadline:
                drain(lines, output, 0.5)
            if gpu is None:
                fail(f"GPU mode was not ready within {GPU_READY_SECONDS} s", output)
            if (gpu.get("backend"), gpu.get("blitz")) != ("Dx12", "vello-gpu"):
                fail(f"GPU mode drew with {gpu.get('backend')} and {gpu.get('blitz')}, not Dx12 and vello-gpu", output)
            modules = loaded_modules(process.pid)
            if SHADER_COMPILER not in modules or SYSTEM_SHADER_COMPILER in modules:
                compilers = sorted(modules & {SHADER_COMPILER, SYSTEM_SHADER_COMPILER}) or ["none"]
                fail(f"GPU mode compiled its shaders with {', '.join(compilers)}, not {SHADER_COMPILER} alone", output)
        look_loaded = LOOK_LIBRARY in loaded_modules(process.pid)
        if mode == "LOOK" and not look_loaded:
            fail(f"the app did not start from {LOOK_LIBRARY}", output)
        if mode != "LOOK" and look_loaded:
            fail(f"Flectar Mail's own look loaded {LOOK_LIBRARY}", output)
        private, working_set = memory(process.pid)
        tray = ""
        if mode == "GPU":
            tray_return(process, lines, output)
            tray = "came back from the tray, "
        for window, work in windows_outside_work_area(process.pid):
            fail(f"a window at {window} reaches beyond its monitor's work area {work}", output)
        scale = "" if mode == "GDI" else maximized_scale_change(process, lines, output)
        if close_windows(process.pid) == 0:
            fail("the app showed no window to close", output)
        closed = time.monotonic()
        try:
            process.wait(timeout=EXIT_SECONDS)
        except subprocess.TimeoutExpired:
            drain(lines, output, 1)
            window = "its window is still open" if app_windows(process.pid) else "its window closed"
            fail(f"the app did not exit within {EXIT_SECONDS} s of WM_CLOSE ({window})", output)
        exited = time.monotonic() - closed
        drain(lines, output, 5)
        if process.returncode != 0:
            fail(f"the app exited with {exit_code(process.returncode)} after WM_CLOSE", output)
        if any("' panicked at " in line for line in output):
            fail("the app panicked while closing", output)
        if mode == "GDI" and DXGI_PRESENT in output:
            fail("SLINT_SOFTWARE_GDI did not select GDI", output)
        if mode == "DXGI" and (DXGI_PRESENT not in output or any(GDI_FALLBACK in line for line in output)):
            fail("CPU mode did not present its frames through DXGI", output)
        print(
            f"PASS ({mode}): ready after {ready:.1f} s with {private:.1f} MiB private, "
            f"{working_set:.1f} MiB working set, {tray}{scale}exited cleanly {exited:.1f} s after "
            "WM_CLOSE"
        )
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        remove(created)


if __name__ == "__main__":
    modes = {(): "DXGI", ("--gdi",): "GDI", ("--gpu",): "GPU", ("--look",): "LOOK"}
    if len(sys.argv) < 2 or tuple(sys.argv[2:]) not in modes:
        sys.exit(__doc__)
    main(sys.argv[1], modes[tuple(sys.argv[2:])])
