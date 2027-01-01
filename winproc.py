"""winproc.py : what a process has in memory on Windows, and what it does at rest. For our own app on a machine that is thrown away."""
import collections, ctypes, os, struct, time, winreg, zlib
from ctypes import wintypes as w
u = ctypes.WinDLL("user32", use_last_error=True); k = ctypes.WinDLL("kernel32", use_last_error=True); ps = ctypes.WinDLL("psapi", use_last_error=True)
g = ctypes.WinDLL("gdi32", use_last_error=True); nt = ctypes.WinDLL("ntdll"); adv = ctypes.WinDLL("advapi32", use_last_error=True)
u.SetProcessDpiAwarenessContext.argtypes = [w.HANDLE]; u.SetProcessDpiAwarenessContext(w.HANDLE(-4))
ENUM = ctypes.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
u.EnumWindows.argtypes = [ENUM, w.LPARAM]; u.GetWindowThreadProcessId.argtypes = [w.HWND, ctypes.POINTER(w.DWORD)]
u.GetWindow.argtypes = [w.HWND, w.UINT]; u.GetWindow.restype = w.HWND; u.IsWindowVisible.argtypes = [w.HWND]
u.GetClientRect.argtypes = [w.HWND, ctypes.POINTER(w.RECT)]; u.SetWindowPos.argtypes = [w.HWND, w.HWND] + [ctypes.c_int] * 4 + [w.UINT]
u.PostMessageW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM]; u.SetForegroundWindow.argtypes = [w.HWND]
U64, SZ, PTR = ctypes.c_uint64, ctypes.c_size_t, ctypes.c_void_p
k.OpenProcess.argtypes = [w.DWORD, w.BOOL, w.DWORD]; k.OpenProcess.restype = w.HANDLE
k.VirtualAllocEx.argtypes = [w.HANDLE, PTR, SZ, w.DWORD, w.DWORD]; k.VirtualAllocEx.restype = PTR
k.WriteProcessMemory.argtypes = [w.HANDLE, PTR, PTR, SZ, PTR]; k.ReadProcessMemory.argtypes = [w.HANDLE, PTR, PTR, SZ, PTR]
k.CreateRemoteThread.argtypes = [w.HANDLE, PTR, SZ, PTR, PTR, w.DWORD, PTR]; k.CreateRemoteThread.restype = w.HANDLE
k.GetModuleHandleW.argtypes = [w.LPCWSTR]; k.GetModuleHandleW.restype = PTR; k.GetProcAddress.argtypes = [PTR, ctypes.c_char_p]; k.GetProcAddress.restype = PTR
k.OpenThread.argtypes = [w.DWORD, w.BOOL, w.DWORD]; k.OpenThread.restype = w.HANDLE; k.CloseHandle.argtypes = [w.HANDLE]
k.GetThreadDescription.argtypes = [w.HANDLE, ctypes.POINTER(w.LPWSTR)]; k.WaitForSingleObject.argtypes = [w.HANDLE, w.DWORD]
k.GetExitCodeThread.argtypes = [w.HANDLE, ctypes.POINTER(w.DWORD)]; k.GetProcessTimes.argtypes = [w.HANDLE] + [ctypes.POINTER(U64)] * 4
ps.GetMappedFileNameW.argtypes = [w.HANDLE, PTR, w.LPWSTR, w.DWORD]
nt.NtQueryInformationProcess.argtypes = [w.HANDLE, ctypes.c_int, PTR, w.ULONG, PTR]; nt.NtQuerySystemInformation.argtypes = [ctypes.c_int, PTR, w.ULONG, ctypes.POINTER(w.ULONG)]

class MBI(ctypes.Structure):
    _fields_ = [("base", U64), ("alloc", U64), ("allocprot", w.DWORD), ("part", w.WORD), ("size", U64), ("state", w.DWORD), ("prot", w.DWORD), ("type", w.DWORD)]
class PMC(ctypes.Structure):
    _fields_ = [("cb", w.DWORD), ("faults", w.DWORD)] + [(n, SZ) for n in ("peakws", "ws", "qpp", "qp", "qpnp", "qnp", "pagefile", "peakpagefile", "private")]
class WSX(ctypes.Structure):
    _fields_ = [("va", U64), ("attr", U64)]
class DEVMODE(ctypes.Structure):
    _fields_ = [("name", ctypes.c_wchar * 32), ("spec", w.WORD), ("drv", w.WORD), ("size", w.WORD), ("extra", w.WORD), ("fields", w.DWORD), ("pos", w.LONG * 2), ("orient", w.DWORD), ("fixed", w.DWORD), ("s", ctypes.c_short * 5), ("form", ctypes.c_wchar * 32), ("log", w.WORD), ("bpp", w.DWORD), ("width", w.DWORD), ("height", w.DWORD), ("rest", w.DWORD * 10)]
class SUMMARY(ctypes.Structure):
    _fields_ = [("cb", w.DWORD), ("allocated", SZ), ("committed", SZ), ("reserved", SZ), ("most", SZ)]
k.VirtualQueryEx.argtypes = [w.HANDLE, U64, ctypes.POINTER(MBI), SZ]; k.VirtualQueryEx.restype = SZ
ps.GetProcessMemoryInfo.argtypes = [w.HANDLE, ctypes.POINTER(PMC), w.DWORD]; ps.QueryWorkingSetEx.argtypes = [w.HANDLE, PTR, w.DWORD]
u.EnumDisplaySettingsW.argtypes = [w.LPCWSTR, w.DWORD, ctypes.POINTER(DEVMODE)]
u.ChangeDisplaySettingsExW.argtypes = [w.LPCWSTR, ctypes.POINTER(DEVMODE), w.HWND, w.DWORD, w.LPVOID]; u.ChangeDisplaySettingsExW.restype = ctypes.c_long
KIND = {0x20000: "private", 0x40000: "mapped", 0x1000000: "image"}
mb = lambda x: round(x / 1e6, 2)

def screen(width, height):
    d = DEVMODE(size=ctypes.sizeof(DEVMODE)); u.EnumDisplaySettingsW(None, 0xFFFFFFFF, ctypes.byref(d))
    d.width, d.height, d.fields = width, height, 0x180000
    print("screen", width, height, "code", u.ChangeDisplaySettingsExW(None, ctypes.byref(d), None, 0, None), flush=True); time.sleep(3)

def window(pid):
    found = []
    def one(h, _):
        p = w.DWORD(); u.GetWindowThreadProcessId(h, ctypes.byref(p))
        if p.value == pid and u.IsWindowVisible(h) and not u.GetWindow(h, 4):
            r = w.RECT(); u.GetClientRect(h, ctypes.byref(r)); found.append((r.right * r.bottom, h, (r.right, r.bottom)))
        return True
    u.EnumWindows(ENUM(one), 0); return max(found)[1:] if found and max(found)[0] > 10000 else (None, None)

def call(h, module, name, *args):
    """Calls a function of a system library in the process h, as the app itself could, and gives what it returns."""
    args = (list(args) + [0] * 4)[:4]; at = k.GetProcAddress(k.GetModuleHandleW(module), name.encode())
    code = b"\x48\x83\xec\x28" + b"".join(op + struct.pack("<Q", a & (2**64 - 1)) for op, a in zip((b"\x48\xb9", b"\x48\xba", b"\x49\xb8", b"\x49\xb9"), args)) + b"\x48\xb8" + struct.pack("<Q", at) + b"\xff\xd0\x48\x83\xc4\x28\xc3"
    room = scratch(h); k.WriteProcessMemory(h, room, code, len(code), None)
    t = k.CreateRemoteThread(h, None, 0, room, None, 0, None)
    if not t: raise OSError(ctypes.get_last_error())
    k.WaitForSingleObject(t, 60000); c = w.DWORD(); k.GetExitCodeThread(t, ctypes.byref(c)); k.CloseHandle(t); return c.value

ROOM = {}
def scratch(h):
    if h not in ROOM: ROOM[h] = k.VirtualAllocEx(h, None, 4096, 0x3000, 0x40)
    return ROOM[h]

def read(h, at, n):
    b = ctypes.create_string_buffer(n); k.ReadProcessMemory(h, at, b, n, None); return b.raw

def heaps(h):
    """Every heap of the process: what is handed out, and what it holds in memory for that."""
    info = (PTR * 6)(); nt.NtQueryInformationProcess(h, 0, info, ctypes.sizeof(info), None); peb = info[1]
    n, = struct.unpack("<I", read(h, peb + 0xE8, 4)); first, = struct.unpack("<Q", read(h, peb + 0xF0, 8)); main, = struct.unpack("<Q", read(h, peb + 0x30, 8))
    out = []
    for heap in struct.unpack(f"<{n}Q", read(h, first, 8 * n)):
        s = SUMMARY(cb=ctypes.sizeof(SUMMARY)); place = scratch(h) + 2048; k.WriteProcessMemory(h, place, ctypes.byref(s), ctypes.sizeof(s), None)
        ok = call(h, "kernelbase.dll", "HeapSummary", heap, 0, place); s = SUMMARY.from_buffer_copy(read(h, place, ctypes.sizeof(s)))
        out.append((mb(s.allocated), mb(s.committed), "the process heap" if heap == main else "another", ok))
    return sorted(out, key=lambda x: -x[1])

def optimize(h):
    """HeapSetInformation(NULL, HeapOptimizeResources), as src/memory.rs does under memory pressure."""
    place = scratch(h) + 2048; k.WriteProcessMemory(h, place, struct.pack("<II", 1, 0), 8, None)
    def timed(*a): s = time.perf_counter(); r = call(h, *a); return r, round((time.perf_counter() - s) * 1000, 2)
    empty = [timed("kernel32.dll", "GetTickCount")[1] for _ in range(5)]; first = timed("kernelbase.dll", "HeapSetInformation", 0, 3, place, 8); again = timed("kernelbase.dll", "HeapSetInformation", 0, 3, place, 8)
    return {"worked": first[0], "ms": first[1], "ms the second time": again[1], "ms of an empty call": empty}

def measure(h, modules=14):
    m = PMC(cb=ctypes.sizeof(PMC)); ps.GetProcessMemoryInfo(h, ctypes.byref(m), m.cb)
    at = 0; b = MBI(); kinds = collections.Counter(); inws = collections.Counter(); allocs = {}
    while k.VirtualQueryEx(h, at, ctypes.byref(b), ctypes.sizeof(b)):
        if b.state == 0x1000:
            kind = KIND.get(b.type, "?"); n = b.size // 4096; kinds[kind] += b.size; own = 0
            for part in range(0, n, 4096):
                c = min(4096, n - part); a = (WSX * c)()
                for i in range(c): a[i].va = b.base + (part + i) * 4096
                ps.QueryWorkingSetEx(h, a, ctypes.sizeof(a)); own += sum(1 for x in a if x.attr & 1 and not x.attr & 0x8000)
            inws[kind] += own * 4096; q = allocs.setdefault((b.alloc, kind), [0, 0]); q[0] += b.size; q[1] += own * 4096
        at = b.base + b.size
    big = sorted(((v[0], v[1], kk[1]) for kk, v in allocs.items() if v[0] >= 400_000 and kk[1] != "image"), reverse=True)
    names = {}
    for (base, kind), v in allocs.items():
        if kind == "image":
            t = ctypes.create_unicode_buffer(600); ps.GetMappedFileNameW(h, base, t, 600); q = names.setdefault(t.value.rsplit("\\", 1)[-1].lower(), [0, 0]); q[0] += v[1]; q[1] += v[0]
    out = {"private_bytes": mb(m.private), "working_set": mb(m.ws), "own_in_ws": {a: mb(v) for a, v in inws.items()}, "committed": {a: mb(v) for a, v in kinds.items()},
           "blocks_from_0.4_MB": [f"{mb(s)} committed, {mb(o)} own in memory, {kd}" for s, o, kd in big[:16]],
           "libraries": len(names), "own_in_libraries": {n: mb(v[0]) for n, v in sorted(names.items(), key=lambda x: -x[1][0])[:modules]}}
    try: out["heaps_handed_out_and_held"] = [x for x in heaps(h) if x[1] >= 0.1]
    except Exception as e: out["heaps_handed_out_and_held"] = repr(e)
    return out, set(names)

def threads(pid):
    """Context switches of every thread, by its name."""
    n = w.ULONG(1 << 21)
    while True:
        b = ctypes.create_string_buffer(n.value); r = nt.NtQuerySystemInformation(5, b, n.value, ctypes.byref(n))
        if r == 0: break
        n = w.ULONG(n.value + 65536)
    at = 0; raw = b.raw; out = {}
    while True:
        nxt, count = struct.unpack_from("<II", raw, at)
        if struct.unpack_from("<Q", raw, at + 0x50)[0] == pid:
            for i in range(count):
                q = at + 0x100 + i * 0x50; tid = struct.unpack_from("<Q", raw, q + 0x30)[0]; out[tid] = struct.unpack_from("<I", raw, q + 0x40)[0]
        if not nxt: return out
        at += nxt

def loaded(h):
    """The libraries of the process in the order they were loaded."""
    n = w.DWORD(); ps.EnumProcessModulesEx.argtypes = [w.HANDLE, PTR, w.DWORD, ctypes.POINTER(w.DWORD), w.DWORD]; a = (PTR * 1024)(); ps.EnumProcessModulesEx(h, a, ctypes.sizeof(a), ctypes.byref(n), 3); out = []
    ps.GetModuleBaseNameW.argtypes = [w.HANDLE, PTR, w.LPWSTR, w.DWORD]
    for m in a[:n.value // 8]:
        t = ctypes.create_unicode_buffer(300); ps.GetModuleBaseNameW(h, m, t, 300); out.append(t.value.lower())
    return out

nt.NtQueryInformationThread.argtypes = [w.HANDLE, ctypes.c_int, PTR, w.ULONG, PTR]
def thread_name(h, tid):
    """The thread's name, or the library its start address lies in."""
    t = k.OpenThread(0x0840, False, tid); s = w.LPWSTR(); name = ""
    if not t: return f"thread {tid}"
    if k.GetThreadDescription(t, ctypes.byref(s)) >= 0: name = s.value or ""
    if not name:
        at = PTR(); nt.NtQueryInformationThread(t, 9, ctypes.byref(at), 8, None); f = ctypes.create_unicode_buffer(600)
        if at.value: ps.GetMappedFileNameW(h, at, f, 600)
        name = f"unnamed {tid} from {f.value.rsplit(chr(92), 1)[-1].lower() or hex(at.value or 0)}"
    k.CloseHandle(t); return name

def cpu(h):
    t = [U64() for _ in range(4)]; k.GetProcessTimes(h, *map(ctypes.byref, t)); return (t[2].value + t[3].value) / 1e4

def rest(h, pid, seconds):
    """Processor time and wakeups while nobody touches the app."""
    a, c, s = threads(pid), cpu(h), time.monotonic(); time.sleep(seconds); b, d = threads(pid), cpu(h); s = time.monotonic() - s
    by = collections.Counter()
    for t, n in b.items(): by[thread_name(h, t)] += n - a.get(t, 0)
    return {"seconds": round(s, 1), "processor_ms": round(d - c, 1), "wakeups_a_second": round(sum(by.values()) / s, 2), "by_thread": dict(by.most_common(30)), "threads": len(b)}

def picture(file):
    width, height = u.GetSystemMetrics(0), u.GetSystemMetrics(1)
    for f in (u.GetDC, g.CreateCompatibleDC, g.CreateDIBSection, g.SelectObject): f.restype = w.HANDLE
    s = w.HANDLE(u.GetDC(None)); m = w.HANDLE(g.CreateCompatibleDC(s)); head = (ctypes.c_int * 10)(40, width, -height, 1 | 32 << 16); bits = PTR()
    d = w.HANDLE(g.CreateDIBSection(s, head, 0, ctypes.byref(bits), None, 0)); g.SelectObject(m, d); g.BitBlt(m, 0, 0, width, height, s, 0, 0, 0x40CC0020); g.GdiFlush()
    px = ctypes.string_at(bits, width * height * 4); rgb = bytearray(width * height * 3); rgb[0::3], rgb[1::3], rgb[2::3] = px[2::4], px[1::4], px[0::4]
    rows = b"".join(b"\0" + rgb[y * width * 3:(y + 1) * width * 3] for y in range(height))
    part = lambda n, x: struct.pack(">I", len(x)) + n + x + struct.pack(">I", zlib.crc32(n + x))
    with open(file, "wb") as o: o.write(b"\x89PNG\r\n\x1a\n" + part(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)) + part(b"IDAT", zlib.compress(rows, 6)) + part(b"IEND", b""))

class CREDENTIAL(ctypes.Structure):
    _fields_ = [("Flags", w.DWORD), ("Type", w.DWORD), ("TargetName", w.LPWSTR), ("Comment", w.LPWSTR), ("LastWritten", w.FILETIME), ("BlobSize", w.DWORD), ("Blob", ctypes.c_char_p),
                ("Persist", w.DWORD), ("AttributeCount", w.DWORD), ("Attributes", PTR), ("TargetAlias", w.LPWSTR), ("UserName", w.LPWSTR)]
def password(service, account, secret):
    blob = secret.encode("utf-16-le"); one = CREDENTIAL(Type=1, TargetName=f"{account}.{service}", BlobSize=len(blob), Blob=blob, Persist=2, UserName=account)
    if not adv.CredWriteW(ctypes.byref(one), 0): raise OSError(ctypes.get_last_error())
