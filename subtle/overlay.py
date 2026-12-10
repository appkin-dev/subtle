"""The dictation indicator: a small pill at the bottom of the screen you are typing
on, above every window, while Subtle listens and works.

On the Mac and under X11 the shell shows it (app/src/pill.rs), told what to show here; under
Wayland, where an app cannot put a window in place, it is a notification. Below, Windows':

It must never take focus or a click: the text has to land where the user is typing.
So it is a layered tool window that does not activate and lets clicks through,
drawn with Pillow and handed to Windows as a picture (UpdateLayeredWindow). It is
also kept out of screen captures, so a shared screen in a call does not show it.
All window calls happen on the overlay's own thread.
"""

from __future__ import annotations

import re
import subprocess
import sys
import threading
import time
from collections import deque

import numpy as np
from PIL import Image, ImageDraw, ImageFont

from . import system
from .dictation import seconds

# The app's tokens (style.css :root, DESIGN.md): --bg at 93%, --text, --dim,
# --accent, --ok, --warn.
BG = (24, 26, 30, 238)
EDGE = (255, 255, 255, 30)
TEXT = (232, 235, 239, 255)
DIM = (154, 161, 169, 255)
ACCENT = (211, 62, 33, 255)
GREEN = (92, 198, 144, 255)
AMBER = (240, 160, 64, 255)

HEIGHT, PAD, GAP, FONT = 40, 16, 10, 14  # at 96 dpi
BARS = 5
FRAME_S = 0.08                           # animation step while listening or working


def _font(size: int):
    for name in ("segoeui.ttf", "DejaVuSans.ttf"):
        try:
            return ImageFont.truetype(name, size)
        except OSError:
            continue
    return ImageFont.load_default(size)


def render(kind: str, text: str, levels=(), phase: int = 0, scale: float = 1.0, detail: str = "") -> Image.Image:
    """The pill as an RGBA picture. kind: listening (live mic bars), working
    (moving dots), done (a tick), error (an exclamation mark); `detail` follows
    `text`, dimmer (times, steps)."""
    k = 2  # draw twice as large, then shrink: smooth edges
    s = scale * k
    font = _font(round(FONT * s))
    h, pad, gap = round(HEIGHT * s), round(PAD * s), round(GAP * s)
    icon = round(22 * s) if kind in ("listening", "working") else round(14 * s)
    text_w = int(font.getlength(text))
    detail_w = int(font.getlength(detail)) + gap if detail else 0
    w = pad + icon + gap + text_w + detail_w + pad
    img = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    d.rounded_rectangle((0, 0, w - 1, h - 1), radius=h // 2, fill=BG, outline=EDGE, width=max(1, round(s)))
    cy, x = h // 2, pad
    if kind == "listening":  # mic level, newest on the right
        bar, step = max(2, round(2.5 * s)), round(4.5 * s)
        vals = list(levels)[-BARS:]
        vals = [0.0] * (BARS - len(vals)) + vals
        for i, v in enumerate(vals):
            half = round((2.5 + 9.0 * min(1.0, v)) * s)
            bx = x + i * step
            d.rounded_rectangle((bx, cy - half, bx + bar, cy + half), radius=bar // 2, fill=ACCENT)
    elif kind == "working":  # three dots, one lit at a time
        r, step = round(2.6 * s), round(7.5 * s)
        for i in range(3):
            fill = TEXT if i == phase % 3 else DIM
            d.ellipse((x + i * step, cy - r, x + i * step + 2 * r, cy + r), fill=fill)
    elif kind == "done":
        lw = max(2, round(2 * s))
        d.line([(x, cy), (x + icon * 0.38, cy + icon * 0.35), (x + icon, cy - icon * 0.4)], fill=GREEN, width=lw)
    else:
        r = icon // 2
        d.ellipse((x, cy - r, x + icon, cy + r), fill=AMBER)
        d.text((x + r, cy), "!", font=_font(round(FONT * 0.9 * s)), fill=BG[:3] + (255,), anchor="mm")
    d.text((x + icon + gap, cy), text, font=font, fill=TEXT, anchor="lm")
    if detail:
        d.text((x + icon + gap + text_w + gap, cy), detail, font=font, fill=DIM, anchor="lm")
    return img.resize((max(1, round(w / k)), max(1, round(h / k))), Image.LANCZOS)


def premultiplied_bgra(img: Image.Image) -> bytes:
    """What UpdateLayeredWindow wants: blue, green, red, alpha, colour times alpha."""
    a = np.asarray(img, dtype=np.uint16)
    out = np.empty(a.shape, np.uint8)
    alpha = a[..., 3:4]
    out[..., :3] = (a[..., 2::-1] * alpha // 255).astype(np.uint8)
    out[..., 3] = a[..., 3]
    return out.tobytes()


def _short(message: str, limit: int = 70) -> str:
    first = message.split(". ")[0].strip()
    return first if len(first) <= limit else first[: limit - 1] + "…"


class Overlay:
    """`show(kind, text)` puts the pill up (or changes it), `level(rms)` feeds the
    listening bars, `hide()` takes it down; `hide_after` seconds hides it later.
    While listening or working, the pill counts the seconds: how long the user has
    spoken, then how long they have waited (across the working steps)."""

    def __init__(self, send=None):
        self.send = send        # to the shell (off Windows)
        self.paint = None       # off Windows: paint(kind, text, detail, levels, phase)
        self.painting = threading.Lock()  # what was looked at last is painted last
        self.lock = threading.Lock()
        self.kind, self.text, self.detail, self.until = None, "", "", 0.0
        self.since = 0.0  # when listening, or the work after it, began
        self.levels: deque[float] = deque(maxlen=BARS)
        self.phase = 0
        self.ready = threading.Event()
        self.thread = None
        self.tid = 0
        self.hwnd = None
        self.shown = False

    # ---- what the app calls (any thread) --------------------------------------

    def start(self) -> None:
        if sys.platform != "win32":
            if system.wayland():
                self.paint = Notification()
            elif self.send:
                self.paint = lambda kind, text, detail, levels, phase: self.send(
                    {"type": "pill", "kind": kind, "text": text, "detail": detail, "levels": levels, "phase": phase})
            if self.paint:
                threading.Thread(target=self._tick, name="overlay-tick", daemon=True).start()
            return
        self.thread = threading.Thread(target=self._run, name="overlay", daemon=True)
        self.thread.start()
        self.ready.wait(5)

    def show(self, kind: str, text: str, hide_after: float | None = None, detail: str = "") -> None:
        with self.lock:
            if kind == "listening" and self.kind != "listening":
                self.levels.clear()
            if kind != self.kind and kind in ("listening", "working"):
                self.since = time.monotonic()
            self.kind, self.text, self.detail = kind, text, detail
            self.until = time.monotonic() + hide_after if hide_after else 0.0
        self._post(WM_DRAW)

    def level(self, rms: float) -> None:
        with self.lock:
            self.levels.append(min(1.0, (rms / 0.08) ** 0.5))  # speech sits around 0.02-0.1 RMS

    def hide(self) -> None:
        with self.lock:
            self.kind = None
        self._post(WM_DRAW)

    def stop(self) -> None:
        self._post(WM_QUIT_OVERLAY)
        if self.thread:
            self.thread.join(timeout=2)

    def on_event(self, event: dict, enabled: bool) -> None:
        """Follow the app's dictation events, and say when a call looks over."""
        if event.get("type") == "call_over" and self.kind not in ("listening", "working"):
            if event["stopped"]:
                return self.show("done", "Recording stopped: the call is over", hide_after=8.0)
            return self.show("error", "Is the call over? Recording stops soon", hide_after=12.0,
                             detail="to keep it, open Subtle")
        if event.get("type") != "dictation":
            return
        if not enabled:
            return self.hide()
        state = event.get("state")
        if state == "listening":
            self.show("listening", "Listening")
        elif state == "working":
            if not event.get("error"):  # a recovered step ("Not polished: ...") is not the end
                self.show("working", event.get("step") or "Transcribing")
        elif event.get("wait"):  # not started: what it waits for (the speech model, downloading)
            self.show("working", _short(event["wait"]), hide_after=3.0)
        elif event.get("error"):
            self.show("error", _short(event["error"]), hide_after=4.0)
        elif (result := event.get("result")) and result.get("copied"):
            self.show("done", f"Copied: paste it with {'Cmd' if sys.platform == 'darwin' else 'Ctrl'}+V", hide_after=5.0)
        elif result:
            self.show("done", f"Pasted in {seconds(result['timings']['total'])}", hide_after=3.0,
                      detail=result["summary"])
        elif event.get("note"):
            self.show("done", event["note"], hide_after=1.5)
        else:
            self.hide()

    # ---- the overlay thread ---------------------------------------------------

    def _post(self, message: int) -> None:
        if self.tid:
            _user32.PostThreadMessageW(self.tid, message, 0, 0)
            return
        with self.painting:
            paint = self.paint
            if paint is None:
                return
            kind, text, levels, phase, detail = self._look()
            if message == WM_QUIT_OVERLAY:
                kind, self.paint = None, None
            if kind or self.shown:
                paint(kind, text, detail, levels, phase)
            self.shown = bool(kind)

    def _run(self) -> None:
        self.tid = _kernel32.GetCurrentThreadId()
        self.hwnd = _user32.CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            "Static", "Subtle", WS_POPUP, 0, 0, 1, 1, None, None, _kernel32.GetModuleHandleW(None), None)
        if self.hwnd:
            _user32.SetWindowDisplayAffinity(self.hwnd, WDA_EXCLUDEFROMCAPTURE)  # not in screen shares
        if not self.hwnd:
            self.tid = 0  # nothing to post to
        self.ready.set()
        if not self.hwnd:
            return
        threading.Thread(target=self._tick, name="overlay-tick", daemon=True).start()
        msg = MSG()
        while _user32.GetMessageW(ctypes.byref(msg), None, 0, 0) > 0:
            if msg.message == WM_QUIT_OVERLAY:
                break
            if msg.message == WM_DRAW:
                self._draw()
                continue
            _user32.TranslateMessage(ctypes.byref(msg))
            _user32.DispatchMessageW(ctypes.byref(msg))
        _user32.DestroyWindow(self.hwnd)
        self.tid = 0

    def _tick(self) -> None:
        """Animate while listening or working; hide when a final message is due."""
        while self.tid or self.paint:
            time.sleep(FRAME_S)
            with self.lock:
                due = self.until and time.monotonic() >= self.until
                if due:
                    self.kind, self.until = None, 0.0
                moving = self.kind in ("listening", "working")
                self.phase += 1
            if due or moving:
                self._post(WM_DRAW)

    def _look(self) -> tuple:
        with self.lock:
            kind, text, levels, phase = self.kind, self.text, list(self.levels), self.phase // 4
            counting = kind in ("listening", "working") and not self.until  # a passing message counts nothing
            detail = f"{time.monotonic() - self.since:.1f} s" if counting else self.detail
        return kind, text, levels, phase, detail

    def _draw(self) -> None:
        kind, text, levels, phase, detail = self._look()
        if kind is None:
            if self.shown:
                _user32.ShowWindow(self.hwnd, SW_HIDE)
                self.shown = False
            return
        scale = (_user32.GetDpiForWindow(self.hwnd) or 96) / 96
        img = render(kind, text, levels, phase, scale, detail)
        x, y = self._place(img.width, img.height, scale)
        _layer(self.hwnd, img, x, y)
        if not self.shown:
            _user32.ShowWindow(self.hwnd, SW_SHOWNOACTIVATE)
            self.shown = True

    def _place(self, w: int, h: int, scale: float) -> tuple[int, int]:
        """Bottom centre of the work area of the screen with the window being typed in."""
        info = MONITORINFO()
        info.cbSize = ctypes.sizeof(MONITORINFO)
        monitor = _user32.MonitorFromWindow(_user32.GetForegroundWindow(), MONITOR_DEFAULTTONEAREST)
        if not monitor or not _user32.GetMonitorInfoW(monitor, ctypes.byref(info)):
            return 0, 0
        work = info.rcWork
        return work.left + (work.right - work.left - w) // 2, work.bottom - h - round(56 * scale)


class Notification:
    """The pill as a desktop notification, changed in place (gdbus comes with every GTK desktop)."""

    def __init__(self):
        self.id, self.said = 0, None

    def __call__(self, kind, text, detail, levels, phase) -> None:
        said = (kind, text)
        if said == self.said:  # no need to count the seconds there
            return
        self.said = said
        if kind is None:
            self._call("CloseNotification", str(self.id))
            return
        answer = self._call("Notify", "Subtle", str(self.id), "", text, detail if kind in ("done", "error") else "",
                            "[]", "{'transient': <true>}", "5000")
        if found := re.search(r"uint32 (\d+)", answer):
            self.id = int(found[1])

    @staticmethod
    def _call(method: str, *args: str) -> str:
        try:
            return subprocess.run(["gdbus", "call", "--session", "--dest", "org.freedesktop.Notifications",
                                   "--object-path", "/org/freedesktop/Notifications",
                                   "--method", f"org.freedesktop.Notifications.{method}", "--", *args],
                                  stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=5).stdout
        except (OSError, subprocess.TimeoutExpired):
            return ""


def _layer(hwnd, img: Image.Image, x: int, y: int) -> None:
    """Put `img` on screen as the window's whole look, per-pixel alpha included."""
    w, h = img.size
    screen = _user32.GetDC(None)
    memory = _gdi32.CreateCompatibleDC(screen)
    info = BITMAPINFO()
    info.bmiHeader.biSize = ctypes.sizeof(BITMAPINFOHEADER)
    info.bmiHeader.biWidth, info.bmiHeader.biHeight = w, -h  # top-down rows
    info.bmiHeader.biPlanes, info.bmiHeader.biBitCount = 1, 32
    bits = ctypes.c_void_p()
    bitmap = _gdi32.CreateDIBSection(screen, ctypes.byref(info), 0, ctypes.byref(bits), None, 0)
    try:
        if not bitmap or not bits:
            return
        data = premultiplied_bgra(img)
        ctypes.memmove(bits, data, len(data))
        old = _gdi32.SelectObject(memory, bitmap)
        blend = BLENDFUNCTION(0, 0, 255, 1)  # AC_SRC_OVER, use the picture's alpha
        _user32.UpdateLayeredWindow(hwnd, screen, ctypes.byref(POINT(x, y)), ctypes.byref(SIZE(w, h)),
                                    memory, ctypes.byref(POINT(0, 0)), 0, ctypes.byref(blend), ULW_ALPHA)
        _gdi32.SelectObject(memory, old)
    finally:
        if bitmap:
            _gdi32.DeleteObject(bitmap)
        _gdi32.DeleteDC(memory)
        _user32.ReleaseDC(None, screen)


# ---- Win32 (own DLL objects with full prototypes: shared ones belong to other libraries) ----

WM_APP = 0x8000
WM_DRAW, WM_QUIT_OVERLAY = WM_APP + 1, WM_APP + 2
WS_POPUP = 0x80000000
WS_EX_LAYERED, WS_EX_TRANSPARENT, WS_EX_TOPMOST = 0x80000, 0x20, 0x8
WS_EX_TOOLWINDOW, WS_EX_NOACTIVATE = 0x80, 0x8000000
SW_HIDE, SW_SHOWNOACTIVATE = 0, 4
ULW_ALPHA = 2
MONITOR_DEFAULTTONEAREST = 2
WDA_EXCLUDEFROMCAPTURE = 0x11

if sys.platform == "win32":
    import ctypes
    from ctypes import wintypes

    class POINT(ctypes.Structure):
        _fields_ = [("x", ctypes.c_long), ("y", ctypes.c_long)]

    class SIZE(ctypes.Structure):
        _fields_ = [("cx", ctypes.c_long), ("cy", ctypes.c_long)]

    class BLENDFUNCTION(ctypes.Structure):
        _fields_ = [("BlendOp", ctypes.c_ubyte), ("BlendFlags", ctypes.c_ubyte),
                    ("SourceConstantAlpha", ctypes.c_ubyte), ("AlphaFormat", ctypes.c_ubyte)]

    class BITMAPINFOHEADER(ctypes.Structure):
        _fields_ = [("biSize", wintypes.DWORD), ("biWidth", ctypes.c_long), ("biHeight", ctypes.c_long),
                    ("biPlanes", wintypes.WORD), ("biBitCount", wintypes.WORD),
                    ("biCompression", wintypes.DWORD), ("biSizeImage", wintypes.DWORD),
                    ("biXPelsPerMeter", ctypes.c_long), ("biYPelsPerMeter", ctypes.c_long),
                    ("biClrUsed", wintypes.DWORD), ("biClrImportant", wintypes.DWORD)]

    class BITMAPINFO(ctypes.Structure):
        _fields_ = [("bmiHeader", BITMAPINFOHEADER), ("bmiColors", wintypes.DWORD * 3)]

    class MONITORINFO(ctypes.Structure):
        _fields_ = [("cbSize", wintypes.DWORD), ("rcMonitor", wintypes.RECT),
                    ("rcWork", wintypes.RECT), ("dwFlags", wintypes.DWORD)]

    MSG = wintypes.MSG
    _user32 = ctypes.WinDLL("user32", use_last_error=True)
    _gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
    _kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    H = wintypes.HANDLE
    for dll, name, res, args in [
        (_user32, "CreateWindowExW", wintypes.HWND, [wintypes.DWORD, wintypes.LPCWSTR, wintypes.LPCWSTR,
                                                     wintypes.DWORD, ctypes.c_int, ctypes.c_int, ctypes.c_int,
                                                     ctypes.c_int, wintypes.HWND, wintypes.HMENU,
                                                     wintypes.HINSTANCE, wintypes.LPVOID]),
        (_user32, "DestroyWindow", wintypes.BOOL, [wintypes.HWND]),
        (_user32, "ShowWindow", wintypes.BOOL, [wintypes.HWND, ctypes.c_int]),
        (_user32, "GetMessageW", wintypes.BOOL, [ctypes.POINTER(MSG), wintypes.HWND, wintypes.UINT, wintypes.UINT]),
        (_user32, "TranslateMessage", wintypes.BOOL, [ctypes.POINTER(MSG)]),
        (_user32, "DispatchMessageW", wintypes.LPARAM, [ctypes.POINTER(MSG)]),
        (_user32, "PostThreadMessageW", wintypes.BOOL, [wintypes.DWORD, wintypes.UINT, wintypes.WPARAM,
                                                         wintypes.LPARAM]),
        (_user32, "UpdateLayeredWindow", wintypes.BOOL, [wintypes.HWND, wintypes.HDC, ctypes.POINTER(POINT),
                                                          ctypes.POINTER(SIZE), wintypes.HDC,
                                                          ctypes.POINTER(POINT), wintypes.DWORD,
                                                          ctypes.POINTER(BLENDFUNCTION), wintypes.DWORD]),
        (_user32, "GetDC", wintypes.HDC, [wintypes.HWND]),
        (_user32, "ReleaseDC", ctypes.c_int, [wintypes.HWND, wintypes.HDC]),
        (_user32, "GetForegroundWindow", wintypes.HWND, []),
        (_user32, "MonitorFromWindow", H, [wintypes.HWND, wintypes.DWORD]),
        (_user32, "GetMonitorInfoW", wintypes.BOOL, [H, ctypes.POINTER(MONITORINFO)]),
        (_user32, "GetDpiForWindow", wintypes.UINT, [wintypes.HWND]),
        (_user32, "SetWindowDisplayAffinity", wintypes.BOOL, [wintypes.HWND, wintypes.DWORD]),
        (_gdi32, "CreateCompatibleDC", wintypes.HDC, [wintypes.HDC]),
        (_gdi32, "CreateDIBSection", H, [wintypes.HDC, ctypes.POINTER(BITMAPINFO), wintypes.UINT,
                                         ctypes.POINTER(ctypes.c_void_p), H, wintypes.DWORD]),
        (_gdi32, "SelectObject", H, [wintypes.HDC, H]),
        (_gdi32, "DeleteObject", wintypes.BOOL, [H]),
        (_gdi32, "DeleteDC", wintypes.BOOL, [wintypes.HDC]),
        (_kernel32, "GetCurrentThreadId", wintypes.DWORD, []),
        (_kernel32, "GetModuleHandleW", wintypes.HMODULE, [wintypes.LPCWSTR]),
    ]:
        fn = getattr(dll, name)
        fn.restype, fn.argtypes = res, args
