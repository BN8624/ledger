"""Check that the packaged Windows app opens its compact intake window."""
import sys
from ctypes import byref, c_void_p, windll
from ctypes.wintypes import RECT


def verify_compact_window(handle):
    window = c_void_p(handle)
    user32 = windll.user32
    user32.SetThreadDpiAwarenessContext(c_void_p(-4))
    client = RECT()
    assert user32.GetClientRect(window, byref(client))
    scale = user32.GetDpiForWindow(window) / 96
    width, height = client.right / scale, client.bottom / scale
    assert 365 <= width <= 520 and 315 <= height <= 450, (width, height)
    print(f"Verified compact startup in the packaged Windows app ({width:.0f} × {height:.0f}).")


if __name__ == "__main__":
    verify_compact_window(int(sys.argv[1]))
