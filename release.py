#!/usr/bin/env python3
"""release.py [WIDTH HEIGHT] : when does this compositor give a wl_shm buffer back? One window with two buffers, over the
plain Wayland protocol, for WAYLAND_DISPLAY in XDG_RUNTIME_DIR. "in turns": 30 frames, each into the other buffer, as
softbuffer does. "same": 30 frames, each into the front buffer where it is back by then. A frame comes 120 ms after the
one before and changes a small area. It prints the time from the commit to wl_buffer.release."""
import mmap, os, select, socket, statistics, struct, sys, time
W, H = (int(a) for a in sys.argv[1:3]) if len(sys.argv) > 2 else (1320, 800)
SIZE = W * H * 4; GAP = 0.12
s = socket.socket(socket.AF_UNIX); path = os.environ["WAYLAND_DISPLAY"]
s.connect(path if path.startswith("/") else os.path.join(os.environ["XDG_RUNTIME_DIR"], path))
def send(obj, op, *args, fd=None):
    body = b""
    for a in args:
        if isinstance(a, str): b = a.encode() + b"\0"; body += struct.pack("<I", len(b)) + b.ljust(-(-len(b) // 4) * 4, b"\0")
        else: body += struct.pack("<i" if a < 0 else "<I", a)
    m = struct.pack("<II", obj, (8 + len(body)) << 16 | op) + body
    s.sendmsg([m], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, struct.pack("i", fd))] if fd is not None else [])
last, glob, on, data = 1, {}, {}, b""
def new(handler=None):
    global last
    last += 1; on[last] = handler; return last
def pump(until, wait):
    """Reads events until `until()` is true or `wait` seconds are over. Returns whether it is."""
    global data
    end = time.monotonic() + wait
    while not until():
        left = end - time.monotonic()
        if left <= 0 or not select.select([s], [], [], left)[0]: return until()
        now = time.monotonic(); more = s.recv(65536)
        if not more: sys.exit("the compositor closed the connection")
        data += more
        while len(data) >= 8:
            obj, op = struct.unpack_from("<II", data); size, op = op >> 16, op & 0xffff
            if len(data) < size: break
            body, data = data[8:size], data[size:]
            if on.get(obj): on[obj](op, body, now)
    return True
def display(op, body, now):
    if op == 0: o, c, n = struct.unpack_from("<III", body); sys.exit(f"error on object {o}, code {c}: {body[12:12 + n - 1].decode()}")
def registry(op, body, now):
    if op == 0: n, ln = struct.unpack_from("<II", body); glob[body[8:8 + ln - 1].decode()] = (n, struct.unpack_from("<I", body, len(body) - 4)[0])
on[1] = display
def once(send_it, wait=10):  # a wl_callback; returns when it came, or None
    came = []; i = new(lambda op, body, now: came.append(now)); send_it(i); return came if wait == 0 else (pump(lambda: came, wait) and came[0])
def roundtrip(): assert once(lambda i: send(1, 0, i)), "no answer"
reg = new(registry); send(1, 1, reg); roundtrip()
def bind(name, version, handler=None): n, v = glob[name]; i = new(handler); send(reg, 0, n, name, min(v, version), i); return i
comp, shm = bind("wl_compositor", 4), bind("wl_shm", 1)
wm = bind("xdg_wm_base", 1, lambda op, body, now: send(wm, 3, struct.unpack("<I", body)[0]))
surf = new(); send(comp, 0, surf); configured = []
def configure(op, body, now): configured.append(now); send(xsurf, 4, struct.unpack("<I", body)[0])
xsurf = new(configure); send(wm, 2, xsurf, surf); top = new(); send(xsurf, 1, top); send(top, 2, "release times"); send(top, 3, "release.times"); send(surf, 6)
assert pump(lambda: configured, 10), "no configure"
fds = [os.memfd_create("release", os.MFD_CLOEXEC) for _ in range(2)]; maps = []; bufs = []; back = [True, True]; came = [None, None]
def released(n): return lambda op, body, now: (back.__setitem__(n, True), came.__setitem__(n, now))
for n, fd in enumerate(fds):
    os.ftruncate(fd, SIZE); m = mmap.mmap(fd, SIZE); m[:] = bytes([200, 220, 240, 255]) * (W * H); maps.append(m)
    pool = new(); send(shm, 0, pool, SIZE, fd=fd); b = new(released(n)); send(pool, 0, b, 0, W, H, W * 4, 1); bufs.append(b)  # XRGB8888
def frame(n, k, full=False):
    """Draws into buffer n and commits it. Returns when, and the list the frame callback's time goes into."""
    for y in range(20): at = ((40 + y) * W + 40) * 4; maps[n][at:at + 80] = bytes([k * 8 % 256, 0, 90, 255]) * 20
    back[n], came[n] = False, None; send(surf, 1, bufs[n], 0, 0); send(surf, 9, *((0, 0, W, H) if full else (40, 40, 20, 20)))
    shown = once(lambda i: send(surf, 3, i), 0); t = time.monotonic(); send(surf, 6); return t, shown
def told(name, waits, frames, held, extra=""):
    q = lambda v: f"median {statistics.median(v):.2f} ms, {min(v):.2f} to {max(v):.2f}" if v else "never"
    print(f"{W}x{H} {name}: given back before the next commit in {len(waits)} of {len(waits) + held}, after {q(waits)}; frame callback after {q(frames)}{extra}", flush=True)
frame(0, 0, True); pump(lambda: False, 1); front = 0
for name in ("in turns", "same"):
    waits, frames, held, stayed = [], [], 0, 0
    for k in range(30):
        n = front if name == "same" and back[front] else 1 - front
        if not back[n]: pump(lambda: back[n], 5)
        if not back[n]: sys.exit("no buffer came back")
        stayed += n == front; front = n; t, shown = frame(n, k); pump(lambda: False, GAP)
        if shown: frames.append((shown[0] - t) * 1000)
        if back[n]: waits.append((came[n] - t) * 1000)
        else: held += 1
    told(name, waits, frames, held, f"; drawn into the front buffer {stayed} times" if name == "same" else "")
pump(lambda: False, 3); print("at rest for 3 s the front buffer is", "back" if back[front] else "held")
