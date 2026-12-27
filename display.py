"""display.py list | hidpi W | restore | profile PATH | profile-reset | colorspace

CoreGraphics and ColorSync through ctypes: list display modes, switch to a HiDPI mode,
read the display colour space, and set a custom display profile."""
import ctypes
import json
import sys
from pathlib import Path

CG = ctypes.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
CF = ctypes.CDLL("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")
try:
    CS = ctypes.CDLL("/System/Library/Frameworks/ColorSync.framework/ColorSync")
except OSError:
    CS = ctypes.CDLL("/System/Library/Frameworks/ApplicationServices.framework/Frameworks/ColorSync.framework/ColorSync")

vp = ctypes.c_void_p
CG.CGMainDisplayID.restype = ctypes.c_uint32
CG.CGDisplayCopyAllDisplayModes.restype = vp
CG.CGDisplayCopyAllDisplayModes.argtypes = [ctypes.c_uint32, vp]
CG.CGDisplayCopyDisplayMode.restype = vp
CG.CGDisplayCopyDisplayMode.argtypes = [ctypes.c_uint32]
for name in ["CGDisplayModeGetWidth", "CGDisplayModeGetHeight", "CGDisplayModeGetPixelWidth", "CGDisplayModeGetPixelHeight"]:
    getattr(CG, name).restype = ctypes.c_size_t
    getattr(CG, name).argtypes = [vp]
CG.CGDisplayModeGetRefreshRate.restype = ctypes.c_double
CG.CGDisplayModeGetRefreshRate.argtypes = [vp]
CG.CGDisplaySetDisplayMode.restype = ctypes.c_int32
CG.CGDisplaySetDisplayMode.argtypes = [ctypes.c_uint32, vp, vp]
CG.CGDisplayCopyColorSpace.restype = vp
CG.CGDisplayCopyColorSpace.argtypes = [ctypes.c_uint32]
CG.CGColorSpaceCopyName.restype = vp
CG.CGColorSpaceCopyName.argtypes = [vp]
CG.CGColorSpaceCopyICCData.restype = vp
CG.CGColorSpaceCopyICCData.argtypes = [vp]
CF.CFArrayGetCount.restype = ctypes.c_long
CF.CFArrayGetCount.argtypes = [vp]
CF.CFArrayGetValueAtIndex.restype = vp
CF.CFArrayGetValueAtIndex.argtypes = [vp, ctypes.c_long]
CF.CFDictionaryCreate.restype = vp
CF.CFDictionaryCreate.argtypes = [vp, ctypes.POINTER(vp), ctypes.POINTER(vp), ctypes.c_long, vp, vp]
CF.CFStringGetCString.restype = ctypes.c_bool
CF.CFStringGetCString.argtypes = [vp, ctypes.c_char_p, ctypes.c_long, ctypes.c_uint32]
CF.CFStringCreateWithCString.restype = vp
CF.CFStringCreateWithCString.argtypes = [vp, ctypes.c_char_p, ctypes.c_uint32]
CF.CFURLCreateFromFileSystemRepresentation.restype = vp
CF.CFURLCreateFromFileSystemRepresentation.argtypes = [vp, ctypes.c_char_p, ctypes.c_long, ctypes.c_bool]
CF.CFDataGetLength.restype = ctypes.c_long
CF.CFDataGetLength.argtypes = [vp]
CF.CFDataGetBytePtr.restype = vp
CF.CFDataGetBytePtr.argtypes = [vp]
CF.CFRelease.argtypes = [vp]
CS.CGDisplayCreateUUIDFromDisplayID.restype = vp
CS.CGDisplayCreateUUIDFromDisplayID.argtypes = [ctypes.c_uint32]
CS.ColorSyncDeviceSetCustomProfiles.restype = ctypes.c_bool
CS.ColorSyncDeviceSetCustomProfiles.argtypes = [vp, vp, vp]

UTF8 = 0x08000100


def cfstr(value):
    return CF.CFStringCreateWithCString(None, value.encode(), UTF8)


def pystr(ref):
    if not ref:
        return None
    buf = ctypes.create_string_buffer(1024)
    return buf.value.decode() if CF.CFStringGetCString(ref, buf, 1024, UTF8) else None


def global_ref(lib, name):
    return vp.in_dll(lib, name).value


def cfdict(pairs):
    keys = (vp * len(pairs))(*[k for k, _ in pairs])
    values = (vp * len(pairs))(*[v for _, v in pairs])
    key_cb = ctypes.addressof(ctypes.c_char.in_dll(CF, "kCFTypeDictionaryKeyCallBacks"))
    value_cb = ctypes.addressof(ctypes.c_char.in_dll(CF, "kCFTypeDictionaryValueCallBacks"))
    return CF.CFDictionaryCreate(None, keys, values, len(pairs), key_cb, value_cb)


def mode_info(mode):
    return {
        "width": CG.CGDisplayModeGetWidth(mode),
        "height": CG.CGDisplayModeGetHeight(mode),
        "pixel_width": CG.CGDisplayModeGetPixelWidth(mode),
        "pixel_height": CG.CGDisplayModeGetPixelHeight(mode),
        "refresh": CG.CGDisplayModeGetRefreshRate(mode),
    }


def modes(display):
    options = cfdict([(global_ref(CG, "kCGDisplayShowDuplicateLowResolutionModes"), global_ref(CF, "kCFBooleanTrue"))])
    array = CG.CGDisplayCopyAllDisplayModes(display, options)
    return [CF.CFArrayGetValueAtIndex(array, i) for i in range(CF.CFArrayGetCount(array))]


def icc_summary(data):
    """The description and the red, green and blue colorants of an ICC profile."""
    import struct
    out = {}
    count = struct.unpack(">I", data[128:132])[0]
    for i in range(count):
        sig, offset, size = struct.unpack(">4sII", data[132 + 12 * i : 144 + 12 * i])
        body = data[offset : offset + size]
        sig = sig.decode("latin-1")
        if sig == "desc":
            kind = body[:4]
            if kind == b"desc":
                n = struct.unpack(">I", body[8:12])[0]
                out["desc"] = body[12 : 12 + n].rstrip(b"\0").decode("latin-1")
            elif kind == b"mluc":
                length, start = struct.unpack(">II", body[20:28])
                out["desc"] = body[start : start + length].decode("utf-16-be", "replace")
        elif sig in ("rXYZ", "gXYZ", "bXYZ", "wtpt"):
            xyz = struct.unpack(">iii", body[8:20])
            out[sig] = [round(v / 65536, 4) for v in xyz]
    return out


def colorspace(display):
    space = CG.CGDisplayCopyColorSpace(display)
    name = pystr(CG.CGColorSpaceCopyName(space))
    icc = CG.CGColorSpaceCopyICCData(space)
    result = {"name": name, "icc_bytes": CF.CFDataGetLength(icc) if icc else 0}
    if icc:
        length = CF.CFDataGetLength(icc)
        data = ctypes.string_at(CF.CFDataGetBytePtr(icc), length)
        try:
            result.update(icc_summary(data))
        except Exception as error:  # a profile this can't read is still reported by size
            result["icc_error"] = repr(error)
    return result


def main():
    display = CG.CGMainDisplayID()
    command = sys.argv[1]
    if command == "list":
        current = mode_info(CG.CGDisplayCopyDisplayMode(display))
        listed = [mode_info(m) for m in modes(display)]
        print(json.dumps({"display": display, "current": current, "modes": listed, "colorspace": colorspace(display)}, indent=1))
    elif command == "hidpi":
        want_width = int(sys.argv[2])
        candidates = [m for m in modes(display) if CG.CGDisplayModeGetPixelWidth(m) == 2 * CG.CGDisplayModeGetWidth(m)]
        candidates.sort(key=lambda m: abs(CG.CGDisplayModeGetWidth(m) - want_width))
        if not candidates:
            print(json.dumps({"ok": False, "reason": "no HiDPI mode"}))
            return
        error = CG.CGDisplaySetDisplayMode(display, candidates[0], None)
        print(json.dumps({"ok": error == 0, "error": error, "mode": mode_info(CG.CGDisplayCopyDisplayMode(display))}))
    elif command == "mode":
        want = (int(sys.argv[2]), int(sys.argv[3]))
        candidates = [m for m in modes(display)
                      if (CG.CGDisplayModeGetPixelWidth(m), CG.CGDisplayModeGetPixelHeight(m)) == want
                      and CG.CGDisplayModeGetWidth(m) == want[0]]
        if not candidates:
            print(json.dumps({"ok": False, "reason": f"no {want[0]}x{want[1]} mode"}))
            return
        error = CG.CGDisplaySetDisplayMode(display, candidates[0], None)
        print(json.dumps({"ok": error == 0, "error": error, "mode": mode_info(CG.CGDisplayCopyDisplayMode(display))}))
        # The mode ends with the process that set it.
        sys.stdout.flush()
        if "hold" in sys.argv:
            import time
            time.sleep(7200)
    elif command == "lodpi":
        candidates = [m for m in modes(display) if CG.CGDisplayModeGetPixelWidth(m) == CG.CGDisplayModeGetWidth(m)]
        candidates.sort(key=lambda m: -CG.CGDisplayModeGetWidth(m))
        error = CG.CGDisplaySetDisplayMode(display, candidates[0], None)
        print(json.dumps({"ok": error == 0, "error": error, "mode": mode_info(CG.CGDisplayCopyDisplayMode(display))}))
    elif command in ("profile", "profile-reset"):
        uuid = CS.CGDisplayCreateUUIDFromDisplayID(display)
        device_class = global_ref(CS, "kColorSyncDisplayDeviceClass")
        default_id = global_ref(CS, "kColorSyncDeviceDefaultProfileID")
        scope_key = global_ref(CS, "kColorSyncProfileUserScope")
        current_user = global_ref(CF, "kCFPreferencesCurrentUser")
        if command == "profile":
            path = sys.argv[2].encode()
            url = CF.CFURLCreateFromFileSystemRepresentation(None, path, len(path), False)
        else:
            url = global_ref(CF, "kCFNull")
        info = cfdict([(default_id, url), (scope_key, current_user)])
        ok = CS.ColorSyncDeviceSetCustomProfiles(device_class, uuid, info)
        print(json.dumps({"ok": bool(ok), "colorspace": colorspace(display)}))
    elif command == "colorspace":
        print(json.dumps(colorspace(display)))


if __name__ == "__main__":
    main()
