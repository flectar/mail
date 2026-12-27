"""axmenu.py : another app's menu bar as a screen reader gets it."""
import ctypes
V = ctypes.c_void_p
cf = ctypes.CDLL("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation"); ax = ctypes.CDLL("/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices")
def f(lib, name, res, *args): x = getattr(lib, name); x.restype = res; x.argtypes = list(args); return x
make = f(cf, "CFStringCreateWithCString", V, V, ctypes.c_char_p, ctypes.c_uint32); text_of = f(cf, "CFStringGetCString", ctypes.c_bool, V, V, ctypes.c_long, ctypes.c_uint32)
kind = f(cf, "CFGetTypeID", ctypes.c_ulong, V); strings = f(cf, "CFStringGetTypeID", ctypes.c_ulong)(); arrays = f(cf, "CFArrayGetTypeID", ctypes.c_ulong)(); bools = f(cf, "CFBooleanGetTypeID", ctypes.c_ulong)(); numbers = f(cf, "CFNumberGetTypeID", ctypes.c_ulong)()
count = f(cf, "CFArrayGetCount", ctypes.c_long, V); at = f(cf, "CFArrayGetValueAtIndex", V, V, ctypes.c_long); truth = f(cf, "CFBooleanGetValue", ctypes.c_bool, V); number = f(cf, "CFNumberGetValue", ctypes.c_bool, V, ctypes.c_long, V)
retain = f(cf, "CFRetain", V, V); release = f(cf, "CFRelease", None, V)
application = f(ax, "AXUIElementCreateApplication", V, ctypes.c_int); ask = f(ax, "AXUIElementCopyAttributeValue", ctypes.c_int, V, V, ctypes.POINTER(V)); trusted = f(ax, "AXIsProcessTrusted", ctypes.c_bool); limit = f(ax, "AXUIElementSetMessagingTimeout", ctypes.c_int, V, ctypes.c_float)
names = {}
def get(element, name):
    key = names.setdefault(name, make(None, name.encode(), 0x08000100)); out = V()
    return out.value if ask(element, key, ctypes.byref(out)) == 0 else None
def plain(v):
    if v is None: return None
    k = kind(v)
    if k == strings: b = ctypes.create_string_buffer(4096); text_of(v, b, 4096, 0x08000100); return b.value.decode()
    if k == bools: return truth(v)
    if k == numbers: n = ctypes.c_int64(); number(v, 4, ctypes.byref(n)); return n.value
    return "?"
def children(e): v = get(e, "AXChildren"); return [at(v, i) for i in range(count(v))] if v else []
def app(pid): e = application(pid); limit(e, 2.0); return e
def titles(e):
    """The titles in the menu bar, or None without one."""
    bar = get(e, "AXMenuBar"); return [plain(get(c, "AXTitle")) for c in children(bar)] if bar else None
WHAT = ("AXTitle", "AXEnabled", "AXMenuItemCmdChar", "AXMenuItemCmdModifiers", "AXMenuItemCmdVirtualKey", "AXMenuItemCmdGlyph", "AXMenuItemMarkChar", "AXIdentifier")
def rows(e, depth=0):
    for c in children(e):
        role = plain(get(c, "AXRole"))
        if role == "AXMenu": yield from rows(c, depth); continue
        yield "  " * depth + " | ".join(f"{w[2:]}={plain(get(c, w))}" for w in WHAT if get(c, w) is not None); yield from rows(c, depth + 1)
def dump(e): bar = get(e, "AXMenuBar"); return list(rows(bar)) if bar else ["no menu bar"]
