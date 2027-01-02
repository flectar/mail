"""Process figures on macOS through libproc: CPU time, wakeups and the physical footprint."""
import ctypes
import subprocess

_libc = ctypes.CDLL("/usr/lib/libSystem.B.dylib")


class RusageInfoV2(ctypes.Structure):
    _fields_ = [("uuid", ctypes.c_uint8 * 16)] + [
        (name, ctypes.c_uint64)
        for name in [
            "user_time", "system_time", "pkg_idle_wkups", "interrupt_wkups", "pageins",
            "wired_size", "resident_size", "phys_footprint", "proc_start_abstime",
            "proc_exit_abstime", "child_user_time", "child_system_time",
            "child_pkg_idle_wkups", "child_interrupt_wkups", "child_pageins",
            "child_elapsed_abstime", "diskio_bytesread", "diskio_byteswritten",
        ]
    ]


class Timebase(ctypes.Structure):
    _fields_ = [("numer", ctypes.c_uint32), ("denom", ctypes.c_uint32)]


_timebase = Timebase()
_libc.mach_timebase_info(ctypes.byref(_timebase))
_libc.proc_pid_rusage.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_void_p]


def rusage(pid):
    info = RusageInfoV2()
    if _libc.proc_pid_rusage(pid, 2, ctypes.byref(info)) != 0:
        return None
    ticks = lambda v: v * _timebase.numer / _timebase.denom / 1e9
    return {
        "cpu_s": ticks(info.user_time + info.system_time),
        "wakeups": info.pkg_idle_wkups + info.interrupt_wkups,
        "footprint_mib": info.phys_footprint / 2**20,
        "resident_mib": info.resident_size / 2**20,
    }


def ps_cpu(pid):
    """CPU seconds from ps, which also works for processes of other users."""
    out = subprocess.run(["ps", "-o", "time=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    if not out:
        return None
    total = 0.0
    for part in out.replace("-", ":").split(":"):
        total = total * 60 + float(part)
    return total


def windowserver_pid():
    out = subprocess.run(["pgrep", "-x", "WindowServer"], capture_output=True, text=True).stdout.split()
    return int(out[0]) if out else None
