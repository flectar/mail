"""An Android tablet for photograph.py, lying on its side: android.py with another
display. All of its screen stands where the others have their window.
"""
import android
from android import (CACHE, DATA, active, clock, finish, focus, password, prepare, refresh, screen, start, stop,  # noqa: F401
                     theme, window)

PICTURES = {"material": ["looks/material"]}
# 1320 x 800 points, at two pixels each, as a Pixel Tablet has them.
SEEN = android.SEEN = 2640, 1600
android.DENSITY = 320
# Google's image knows nothing of its own of this display.
android.DISPLAY = ()
android.SHAPE = "pixel_tablet"
android.SHAPE_SHA256 = "c27107c4d52f5eb0b55dd3bc0e376fa5d22d5ab698a796ee32e316180a6124dd"


def place():
    return 0, 0, *SEEN


def cut(whole, place):
    """All of the screen, with the corners of a tablet's."""
    whole, _ = android.cut(whole, place)
    return whole, (0, 0) if whole else None
