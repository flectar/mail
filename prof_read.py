"""prof_read.py : reads the time-profile table that `xctrace export` writes. An element is written once with an id, later only as a ref to it."""
import xml.etree.ElementTree as ET
from collections import Counter, defaultdict
def read(xml, pid):
    """The samples of process PID as (ms, thread, [frame numbers, innermost first]), the frames, and how many samples every other process had per 20 ms."""
    table, frames, order, mine, others = {}, {}, [], [], defaultdict(Counter)
    text = lambda e: table.get(e.get("ref"), e) if e.get("ref") else e
    child = lambda e, tag: next((text(c) for c in e if c.tag == tag), None) if e is not None else None
    for _, el in ET.iterparse(xml, events=("end",)):
        if el.get("id"): table[el.get("id")] = el
        if el.tag != "row": continue
        at, th, pr = child(el, "sample-time"), child(el, "thread"), child(el, "process"); pr = pr if pr is not None else child(th, "process"); t = int(at.text) / 1e6; name = pr.get("fmt", "?") if pr is not None else "?"
        if f"({pid})" not in name: others[int(t // 20)][name.rsplit(" (", 1)[0]] += 1; continue
        bt = child(el, "backtrace")
        if bt is None: bt = child(child(el, "tagged-backtrace"), "backtrace")
        stack = []
        for f in (bt if bt is not None else ()):
            if f.tag != "frame": continue
            f = text(f); b = child(f, "binary"); lib = b.get("name", "?") if b is not None else "?"; n = f.get("name", "?")
            if b is not None and (n.startswith("0x") or lib == "flectar-mail"):
                try: n = "+" + hex(int(f.get("addr", n), 16) - int(b.get("load-addr", "0"), 16))
                except ValueError: pass
            k = f"{n}|{lib}"
            if k not in frames: frames[k] = len(order); order.append(k)
            stack.append(frames[k])
        mine.append((t, (th.get("fmt", "?") if th is not None else "?").split(" (")[0], stack))
    return mine, order, others
