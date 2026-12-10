"""What differs between systems: start with the computer, opening things, one running copy,
error boxes, the graphics card and the user's languages."""

from __future__ import annotations

import functools
import os
import platform
import re
import subprocess
import sys
from pathlib import Path

RUN_KEY = r"Software\Microsoft\Windows\CurrentVersion\Run"
NAME = "Subtle"


def launcher() -> Path:
    return Path(__file__).resolve().parent.parent / "run.cmd"


def set_autostart(enabled: bool) -> None:
    """Add or remove Subtle from the user's Run key (HKCU, no admin needed)."""
    if sys.platform != "win32":
        return
    import winreg

    with winreg.OpenKey(winreg.HKEY_CURRENT_USER, RUN_KEY, 0, winreg.KEY_SET_VALUE) as key:
        if enabled:
            winreg.SetValueEx(key, NAME, 0, winreg.REG_SZ, f'"{launcher()}" --hidden')
        else:
            try:
                winreg.DeleteValue(key, NAME)
            except FileNotFoundError:
                pass


def alert(text: str) -> None:
    """A message box: the only way an app without a console can say it failed to start."""
    if sys.platform == "win32":
        import ctypes

        ctypes.windll.user32.MessageBoxW(None, text, NAME, 0x10)  # MB_ICONERROR


def wayland() -> bool:
    """A Linux desktop where no app sees another's keys or types into it."""
    return sys.platform == "linux" and bool(os.environ.get("WAYLAND_DISPLAY"))


tell_shell = None  # tell_shell(message): to the shell (app/), when this is its core (__main__.run_core)


def shell() -> str | None:
    """The shell's program, which it says as it starts the core (Linux)."""
    return os.environ.get("SUBTLE_SHELL")


def open_path(target: Path | str) -> None:
    """Open a file, a folder or a mailto: address in the user's own app for it."""
    if sys.platform == "win32":
        os.startfile(target)
    else:
        subprocess.Popen(["open" if sys.platform == "darwin" else "xdg-open", str(target)], start_new_session=True,
                         stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


# What Windows says the user is doing (SHQueryUserNotificationState): a full-screen
# app (a borderless game or a video too), an exclusive Direct3D one, a presentation.
FULL_SCREEN = {2, 3, 4}  # QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, QUNS_PRESENTATION_MODE


def full_screen() -> bool:
    """The window the user is in is a game, a video or a slideshow filling its screen:
    Windows says one runs (what silences notifications), and it is this window, not
    one on another monitor."""
    if sys.platform != "win32":
        return False
    import ctypes
    from ctypes import wintypes

    class MONITORINFO(ctypes.Structure):
        _fields_ = [("cbSize", wintypes.DWORD), ("rcMonitor", wintypes.RECT), ("rcWork", wintypes.RECT),
                    ("dwFlags", wintypes.DWORD)]

    shell32, user32 = ctypes.WinDLL("shell32"), ctypes.WinDLL("user32")
    shell32.SHQueryUserNotificationState.argtypes = [ctypes.POINTER(ctypes.c_int)]
    shell32.SHQueryUserNotificationState.restype = ctypes.c_long
    user32.GetForegroundWindow.restype = wintypes.HWND
    user32.GetWindowRect.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.RECT)]
    user32.MonitorFromWindow.argtypes = [wintypes.HWND, wintypes.DWORD]
    user32.MonitorFromWindow.restype = wintypes.HMONITOR
    user32.GetMonitorInfoW.argtypes = [wintypes.HMONITOR, ctypes.POINTER(MONITORINFO)]

    state = ctypes.c_int()
    if shell32.SHQueryUserNotificationState(ctypes.byref(state)) != 0 or state.value not in FULL_SCREEN:
        return False
    window, rect, monitor = user32.GetForegroundWindow(), wintypes.RECT(), MONITORINFO()
    monitor.cbSize = ctypes.sizeof(MONITORINFO)
    if not window or not user32.GetWindowRect(window, ctypes.byref(rect)) or not user32.GetMonitorInfoW(
            user32.MonitorFromWindow(window, 2), ctypes.byref(monitor)):  # MONITOR_DEFAULTTONEAREST
        return False
    screen = monitor.rcMonitor
    return (rect.left, rect.top, rect.right, rect.bottom) == (screen.left, screen.top, screen.right, screen.bottom)


# ---- the graphics card and the user's languages -------------------------------

GIB = 1 << 30
DISCRETE = 2 * GIB  # integrated graphics report a few hundred MB of their own memory at most


@functools.cache
def gpu() -> tuple[str, int | None] | None:
    """The graphics card with the most memory of its own: (name, bytes, or None where they are
    not known), from DXGI on Windows. None without one (a software adapter does not count). Apple's chips share
    the Mac's memory: the two thirds of it Metal may take."""
    if sys.platform == "darwin":
        if platform.machine() != "arm64":
            return None
        return _run("sysctl", "-n", "machdep.cpu.brand_string"), int(_run("sysctl", "-n", "hw.memsize") or 0) * 2 // 3
    if sys.platform != "win32":
        return _linux_gpu()
    import ctypes
    from ctypes import wintypes

    class GUID(ctypes.Structure):
        _fields_ = [("Data1", wintypes.DWORD), ("Data2", wintypes.WORD), ("Data3", wintypes.WORD),
                    ("Data4", ctypes.c_ubyte * 8)]

    class DESC1(ctypes.Structure):  # DXGI_ADAPTER_DESC1
        _fields_ = [("Description", wintypes.WCHAR * 128), ("VendorId", wintypes.UINT),
                    ("DeviceId", wintypes.UINT), ("SubSysId", wintypes.UINT), ("Revision", wintypes.UINT),
                    ("DedicatedVideoMemory", ctypes.c_size_t), ("DedicatedSystemMemory", ctypes.c_size_t),
                    ("SharedSystemMemory", ctypes.c_size_t), ("AdapterLuid", ctypes.c_int64),
                    ("Flags", wintypes.UINT)]

    def method(obj, index, *argtypes):  # a COM method by its place in the object's vtable
        vtable = ctypes.cast(obj, ctypes.POINTER(ctypes.POINTER(ctypes.c_void_p))).contents
        return ctypes.WINFUNCTYPE(ctypes.c_long, ctypes.c_void_p, *argtypes)(vtable[index])

    iid = GUID(0x770AAE78, 0xF26F, 0x4DBA, (ctypes.c_ubyte * 8)(0xA8, 0x29, 0x25, 0x3C, 0x83, 0xD1, 0xB3, 0x87))
    factory = ctypes.c_void_p()
    try:
        dxgi = ctypes.WinDLL("dxgi")
        if dxgi.CreateDXGIFactory1(ctypes.byref(iid), ctypes.byref(factory)) != 0:  # IDXGIFactory1
            return None
    except OSError:
        return None
    best = None
    try:
        for i in range(16):
            adapter = ctypes.c_void_p()
            if method(factory, 12, wintypes.UINT, ctypes.c_void_p)(factory, i, ctypes.byref(adapter)) != 0:
                break  # EnumAdapters1: DXGI_ERROR_NOT_FOUND after the last one
            desc = DESC1()
            ok = method(adapter, 10, ctypes.c_void_p)(adapter, ctypes.byref(desc)) == 0  # GetDesc1
            method(adapter, 2)(adapter)  # Release
            if ok and not desc.Flags & 2 and (best is None or desc.DedicatedVideoMemory > best[1]):  # not SOFTWARE
                best = (desc.Description, desc.DedicatedVideoMemory)
    finally:
        method(factory, 2)(factory)
    return best


def _run(*command: str) -> str:
    try:
        return subprocess.run(command, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=10).stdout.strip()
    except (OSError, subprocess.TimeoutExpired):
        return ""


def _linux_gpu() -> tuple[str, int | None] | None:
    """NVIDIA's driver tells its cards, the kernel AMD's. Of Intel's cards, and NVIDIA's under the
    open driver, nothing tells the memory: None."""
    found = []
    for line in _run("nvidia-smi", "--query-gpu=name,memory.total", "--format=csv,noheader,nounits").splitlines():
        name, _, mib = line.rpartition(",")
        if mib.strip().isdigit():
            found.append((name.strip(), int(mib) << 20))
    for memory in Path("/sys/class/drm").glob("card*/device/mem_info_vram_total"):
        try:
            found.append(("AMD graphics", int(memory.read_text())))
        except (OSError, ValueError):
            pass
    if not found:
        for vendor in Path("/sys/class/drm").glob("card*/device/vendor"):
            try:
                maker = vendor.read_text().strip()
            except OSError:
                continue
            if maker == "0x10de":
                return "NVIDIA graphics", None
            if maker == "0x8086" and vendor.parent.resolve().name != "0000:00:02.0":  # where the processor's own is
                return "Intel Arc graphics", None
    return max(found, key=lambda card: card[1], default=None)


def integrated_graphics() -> bool:
    """A computer with no graphics card of its own: integrated graphics, or none."""
    found = gpu()
    return found is None or (found[1] is not None and found[1] < DISCRETE)


def preferred_languages() -> list[str]:
    """The languages the user set the computer up with, most wanted first ("ru-RU", "pl-PL",
    "en-US"): on Windows its display languages, then those of its keyboard layouts."""
    if sys.platform == "darwin":
        return re.findall(r"[A-Za-z][\w-]+", _run("defaults", "read", "-g", "AppleLanguages"))
    if sys.platform != "win32":
        lang = os.environ.get("LANG", "").split(".")[0].replace("_", "-")
        return [lang] if lang and lang not in ("C", "POSIX") else []
    import ctypes
    from ctypes import wintypes

    kernel32, user32 = ctypes.WinDLL("kernel32"), ctypes.WinDLL("user32")
    found = []
    count, size = wintypes.ULONG(), wintypes.ULONG()
    if kernel32.GetUserPreferredUILanguages(8, ctypes.byref(count), None, ctypes.byref(size)):  # MUI_LANGUAGE_NAME
        names = ctypes.create_unicode_buffer(size.value)
        if kernel32.GetUserPreferredUILanguages(8, ctypes.byref(count), names, ctypes.byref(size)):
            found += [n for n in names[:size.value].split("\0") if n]
    layouts = (wintypes.HKL * 64)()
    for i in range(user32.GetKeyboardLayoutList(64, layouts)):
        name = ctypes.create_unicode_buffer(85)  # LOCALE_NAME_MAX_LENGTH
        if kernel32.LCIDToLocaleName((layouts[i] or 0) & 0xFFFF, name, 85, 0):
            found.append(name.value)
    return list(dict.fromkeys(found))


# ---- one Subtle at a time ----------------------------------------------------

INSTANCE_PORT = 47231


def claim_instance(on_show) -> bool:
    """True when no other Subtle answers. A second launch asks the running one to
    show its window (calls its `on_show`) and gets False. If the port is taken by
    something that is not Subtle, this one runs anyway, just without the check."""
    import socket
    import threading

    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    if hasattr(socket, "SO_EXCLUSIVEADDRUSE"):
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
    try:
        sock.bind(("127.0.0.1", INSTANCE_PORT))
    except OSError:
        sock.close()
        try:
            with socket.create_connection(("127.0.0.1", INSTANCE_PORT), timeout=5) as other:
                other.settimeout(5)  # a Subtle busy loading models can take a moment to answer
                other.sendall(b"show")
                return other.recv(16) != b"ok"  # Subtle answered: let it show itself
        except OSError:
            return True
    sock.listen(2)

    def serve():
        while True:
            try:
                conn, _ = sock.accept()
                with conn:
                    conn.settimeout(1)
                    if conn.recv(16) == b"show":
                        conn.sendall(b"ok")
                        # Not here: showing waits for the window (pywebview: up to 20 s) and
                        # the next launch must get its answer meanwhile.
                        threading.Thread(target=on_show, daemon=True).start()
            except Exception:
                continue

    threading.Thread(target=serve, name="instance", daemon=True).start()
    return True
