"""Pictures of a part of the screen as fast as they come, and what each shows while a window goes or comes."""
import ctypes
import time

import numpy as np

CG = ctypes.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
CF = ctypes.CDLL("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")
vp, size_t, double = ctypes.c_void_p, ctypes.c_size_t, ctypes.c_double


class Rect(ctypes.Structure):
    _fields_ = [("x", double), ("y", double), ("w", double), ("h", double)]


try:
    CG.CGMainDisplayID.restype = ctypes.c_uint32
    CG.CGDisplayCreateImageForRect.restype, CG.CGDisplayCreateImageForRect.argtypes = vp, [ctypes.c_uint32, Rect]
    CG.CGImageGetDataProvider.restype, CG.CGImageGetDataProvider.argtypes = vp, [vp]
    CG.CGDataProviderCopyData.restype, CG.CGDataProviderCopyData.argtypes = vp, [vp]
    for name in ("CGImageGetWidth", "CGImageGetHeight", "CGImageGetBytesPerRow"):
        getattr(CG, name).restype, getattr(CG, name).argtypes = size_t, [vp]
    CG.CGImageRelease.argtypes = CF.CFRelease.argtypes = [vp]
    CF.CFDataGetBytePtr.restype, CF.CFDataGetBytePtr.argtypes = vp, [vp]
    CF.CFDataGetLength.restype, CF.CFDataGetLength.argtypes = ctypes.c_long, [vp]
    MISSING = None
except AttributeError as error:  # a later system may have dropped a function
    MISSING = str(error)


def grab(x, y, w, h):
    image = CG.CGDisplayCreateImageForRect(CG.CGMainDisplayID(), Rect(x, y, w, h))
    if not image:
        return None
    data = CG.CGDataProviderCopyData(CG.CGImageGetDataProvider(image))
    width, height, row = (getattr(CG, n)(image) for n in ("CGImageGetWidth", "CGImageGetHeight", "CGImageGetBytesPerRow"))
    pixels = np.frombuffer(ctypes.string_at(CF.CFDataGetBytePtr(data), CF.CFDataGetLength(data)), np.uint8)
    pixels = pixels[:row * height].reshape(height, row)[:, :width * 4].reshape(height, width, 4)[:, :, :3].astype(np.float32)
    CF.CFRelease(data)
    CG.CGImageRelease(image)
    return pixels


def film(send, command, place, seconds=0.9):
    """The time of each picture, how much of the window's own picture is in it (1 all, 0 none), and by how much it is neither
    that nor what is behind the window nor a mixture of the two."""
    first = None if MISSING else grab(*place)
    if first is None:
        send(command)
        time.sleep(seconds)
        return "no pictures of the screen"
    frames, start = [], time.monotonic()
    send(command)
    while time.monotonic() - start < seconds:
        at = time.monotonic() - start
        frames.append((at, grab(*place)))
    time.sleep(0.6)
    last = grab(*place)
    way = (first - last).ravel()
    length = float(way @ way) or 1.0
    result = []
    for at, picture in frames:
        t = float((picture - last).ravel() @ way) / length
        off = float(np.abs(picture - last - t * (first - last)).mean())
        there = t if command == "hide" else 1 - t
        if not result or abs(result[-1][1] - there) > 0.02 or off > 2 or result[-1][2] > 2:
            result.append((round(at * 1000), round(there, 2), round(off, 1)))
    return f"{len(frames)} pictures; " + " ".join(f"{at}ms:{there}" + (f"(off {off})" if off > 2 else "") for at, there, off in result)
