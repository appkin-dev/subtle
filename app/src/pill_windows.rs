//! The dictation pill on Windows: a layered tool window that does not activate and lets
//! clicks through (the text has to land where the user is typing), drawn here and handed
//! to Windows as a picture (UpdateLayeredWindow). It is kept out of screen captures, so a
//! shared screen in a call does not show it. All window calls happen on its own thread.

use std::sync::{Arc, Mutex};

use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW, MonitorFromWindow, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HGDIOBJ, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetForegroundWindow, GetMessageW, PostThreadMessageW, SetWindowDisplayAffinity,
    ShowWindow, TranslateMessage, UpdateLayeredWindow, MSG, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WDA_EXCLUDEFROMCAPTURE, WM_APP,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::overlay::{Look, Painter, BARS};

const WM_DRAW: u32 = WM_APP + 1;
const WM_QUIT_PILL: u32 = WM_APP + 2;

// The app's tokens (style.css :root, DESIGN.md): --bg at 93%, --text, --dim, --accent, --ok, --warn.
const BG: [u8; 4] = [24, 26, 30, 238];
const EDGE: [u8; 4] = [255, 255, 255, 30];
const TEXT: [u8; 4] = [232, 235, 239, 255];
const DIM: [u8; 4] = [154, 161, 169, 255];
const ACCENT: [u8; 4] = [211, 62, 33, 255];
const GREEN: [u8; 4] = [92, 198, 144, 255];
const AMBER: [u8; 4] = [240, 160, 64, 255];

/// at 96 dpi
const HEIGHT: f32 = 40.0;
const PAD: f32 = 16.0;
const GAP: f32 = 10.0;
const FONT: f32 = 14.0;

pub struct WindowsPill {
    thread: u32,
    look: Arc<Mutex<Option<Look>>>,
}

impl WindowsPill {
    /// None if the window could not be made: no pill then, nothing else changes.
    pub fn start() -> Option<WindowsPill> {
        let look: Arc<Mutex<Option<Look>>> = Arc::default();
        let shared = look.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("overlay".into())
            .spawn(move || unsafe {
                let module = GetModuleHandleW(None).ok();
                let hwnd = CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    w!("Static"),
                    w!("Subtle"),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    None,
                    None,
                    module.map(|m| windows::Win32::Foundation::HINSTANCE(m.0)),
                    None,
                );
                let Ok(hwnd) = hwnd else {
                    let _ = tx.send(None);
                    return;
                };
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE); // not in screen shares
                let _ = tx.send(Some(GetCurrentThreadId()));
                let font = load_font();
                let mut shown = false;
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    if msg.message == WM_QUIT_PILL {
                        break;
                    }
                    if msg.message == WM_DRAW {
                        let current = shared.lock().unwrap().clone();
                        draw(hwnd, current.as_ref(), font.as_ref(), &mut shown);
                        continue;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let _ = DestroyWindow(hwnd);
            })
            .ok()?;
        let thread = rx.recv_timeout(std::time::Duration::from_secs(5)).ok().flatten()?;
        Some(WindowsPill { thread, look })
    }
}

impl Painter for WindowsPill {
    fn paint(&self, look: Option<Look>) {
        *self.look.lock().unwrap() = look;
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_DRAW, WPARAM(0), LPARAM(0));
        }
    }

    fn stop(&self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_QUIT_PILL, WPARAM(0), LPARAM(0));
        }
    }
}

fn load_font() -> Option<FontVec> {
    let fonts = std::env::var_os("WINDIR").map(std::path::PathBuf::from).unwrap_or_else(|| "C:\\Windows".into()).join("Fonts");
    ["segoeui.ttf", "arial.ttf", "tahoma.ttf"].iter().find_map(|name| std::fs::read(fonts.join(name)).ok().and_then(|b| FontVec::try_from_vec(b).ok()))
}

unsafe fn draw(hwnd: HWND, look: Option<&Look>, font: Option<&FontVec>, shown: &mut bool) {
    let Some(look) = look else {
        if *shown {
            let _ = ShowWindow(hwnd, SW_HIDE);
            *shown = false;
        }
        return;
    };
    let dpi = GetDpiForWindow(hwnd);
    let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    let Some(picture) = render(look, scale, font) else { return };
    let (x, y) = place(picture.width() as i32, picture.height() as i32, scale);
    layer(hwnd, &picture, x, y);
    if !*shown {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        *shown = true;
    }
}

/// Bottom centre of the work area of the screen with the window being typed in.
unsafe fn place(w: i32, h: i32, scale: f32) -> (i32, i32) {
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let monitor = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTONEAREST);
    if monitor.is_invalid() || !GetMonitorInfoW(monitor, &mut info).as_bool() {
        return (0, 0);
    }
    let work = info.rcWork;
    (work.left + (work.right - work.left - w) / 2, work.bottom - h - (56.0 * scale).round() as i32)
}

fn paint(color: [u8; 4]) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(color[0], color[1], color[2], color[3]);
    p.anti_alias = true;
    p
}

fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w / 2.0).min(h / 2.0);
    let k = 0.552_284_8 * r;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

fn text_width(font: &FontVec, size: f32, text: &str) -> f32 {
    let scaled = font.as_scaled(PxScale::from(size));
    let mut width = 0.0;
    let mut previous = None;
    for c in text.chars() {
        let id = scaled.glyph_id(c);
        if let Some(p) = previous {
            width += scaled.kern(p, id);
        }
        width += scaled.h_advance(id);
        previous = Some(id);
    }
    width
}

/// `text` drawn with its left end at `x`, its middle at `cy` (premultiplied RGBA pixels).
fn draw_text(pixmap: &mut Pixmap, font: &FontVec, size: f32, text: &str, x: f32, cy: f32, color: [u8; 4]) {
    let scaled = font.as_scaled(PxScale::from(size));
    let baseline = cy + (scaled.ascent() + scaled.descent()) / 2.0;
    let (w, h) = (pixmap.width() as i32, pixmap.height() as i32);
    let data = pixmap.data_mut();
    let mut caret = x;
    let mut previous = None;
    for c in text.chars() {
        let id = scaled.glyph_id(c);
        if let Some(p) = previous {
            caret += scaled.kern(p, id);
        }
        let glyph = id.with_scale_and_position(PxScale::from(size), ab_glyph::point(caret, baseline));
        caret += scaled.h_advance(id);
        previous = Some(id);
        let Some(outlined) = font.outline_glyph(glyph) else { continue };
        let bounds = outlined.px_bounds();
        outlined.draw(|gx, gy, coverage| {
            let px = bounds.min.x as i32 + gx as i32;
            let py = bounds.min.y as i32 + gy as i32;
            if px < 0 || py < 0 || px >= w || py >= h {
                return;
            }
            let at = ((py * w + px) * 4) as usize;
            let alpha = coverage.clamp(0.0, 1.0) * color[3] as f32 / 255.0;
            for i in 0..3 {
                let src = color[i] as f32 * alpha;
                data[at + i] = (src + data[at + i] as f32 * (1.0 - alpha)).round().min(255.0) as u8;
            }
            data[at + 3] = (alpha * 255.0 + data[at + 3] as f32 * (1.0 - alpha)).round().min(255.0) as u8;
        });
    }
}

/// The pill as premultiplied RGBA. kind: listening (live mic bars), working (moving
/// dots), done (a tick), error (an exclamation mark); `detail` follows `text`, dimmer.
pub fn render(look: &Look, scale: f32, font: Option<&FontVec>) -> Option<Pixmap> {
    let font = font?;
    let s = scale;
    let size = (FONT * s).round();
    let (h, pad, gap) = ((HEIGHT * s).round(), (PAD * s).round(), (GAP * s).round());
    let moving = look.kind == "listening" || look.kind == "working";
    let icon = if moving { (22.0 * s).round() } else { (14.0 * s).round() };
    let text_w = text_width(font, size, &look.text).ceil();
    let detail_w = if look.detail.is_empty() { 0.0 } else { text_width(font, size, &look.detail).ceil() + gap };
    let w = pad + icon + gap + text_w + detail_w + pad;
    let mut pixmap = Pixmap::new(w as u32, h as u32)?;
    let line = (s.round()).max(1.0);
    if let Some(body) = rounded(line / 2.0, line / 2.0, w - line, h - line, h / 2.0) {
        pixmap.fill_path(&body, &paint(BG), FillRule::Winding, Transform::identity(), None);
        pixmap.stroke_path(&body, &paint(EDGE), &Stroke { width: line, ..Default::default() }, Transform::identity(), None);
    }
    let (cy, x) = (h / 2.0, pad);
    match look.kind.as_str() {
        "listening" => {
            // mic level, newest on the right
            let (bar, step) = ((2.5 * s).round().max(2.0), (4.5 * s).round());
            let mut levels: Vec<f32> = look.levels.iter().rev().take(BARS).rev().copied().collect();
            while levels.len() < BARS {
                levels.insert(0, 0.0);
            }
            for (i, v) in levels.iter().enumerate() {
                let half = ((2.5 + 9.0 * v.min(1.0)) * s).round();
                let bx = x + i as f32 * step;
                if let Some(path) = rounded(bx, cy - half, bar, 2.0 * half, bar / 2.0) {
                    pixmap.fill_path(&path, &paint(ACCENT), FillRule::Winding, Transform::identity(), None);
                }
            }
        }
        "working" => {
            // three dots, one lit at a time
            let (r, step) = ((2.6 * s).round(), (7.5 * s).round());
            for i in 0..3u64 {
                let color = if i == look.phase % 3 { TEXT } else { DIM };
                if let Some(dot) = PathBuilder::from_circle(x + i as f32 * step + r, cy, r) {
                    pixmap.fill_path(&dot, &paint(color), FillRule::Winding, Transform::identity(), None);
                }
            }
        }
        "done" => {
            let mut pb = PathBuilder::new();
            pb.move_to(x, cy);
            pb.line_to(x + icon * 0.38, cy + icon * 0.35);
            pb.line_to(x + icon, cy - icon * 0.4);
            if let Some(tick) = pb.finish() {
                let stroke = Stroke { width: (2.0 * s).round().max(2.0), line_cap: tiny_skia::LineCap::Round, ..Default::default() };
                pixmap.stroke_path(&tick, &paint(GREEN), &stroke, Transform::identity(), None);
            }
        }
        _ => {
            let r = icon / 2.0;
            if let Some(dot) = PathBuilder::from_circle(x + r, cy, r) {
                pixmap.fill_path(&dot, &paint(AMBER), FillRule::Winding, Transform::identity(), None);
            }
            let mark = (FONT * 0.9 * s).round();
            let mark_w = text_width(font, mark, "!");
            draw_text(&mut pixmap, font, mark, "!", x + r - mark_w / 2.0, cy, [BG[0], BG[1], BG[2], 255]);
        }
    }
    draw_text(&mut pixmap, font, size, &look.text, x + icon + gap, cy, TEXT);
    if !look.detail.is_empty() {
        draw_text(&mut pixmap, font, size, &look.detail, x + icon + gap + text_w + gap, cy, DIM);
    }
    Some(pixmap)
}

/// Put `picture` on screen as the window's whole look, per-pixel alpha included.
unsafe fn layer(hwnd: HWND, picture: &Pixmap, x: i32, y: i32) {
    let (w, h) = (picture.width() as i32, picture.height() as i32);
    let screen = GetDC(None);
    let memory = CreateCompatibleDC(Some(screen));
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down rows
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    if let Ok(bitmap) = CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
        if !bits.is_null() {
            // what UpdateLayeredWindow wants: blue, green, red, alpha, colour times alpha
            let rgba = picture.data();
            let out = std::slice::from_raw_parts_mut(bits as *mut u8, rgba.len());
            for (o, i) in out.chunks_exact_mut(4).zip(rgba.chunks_exact(4)) {
                o[0] = i[2];
                o[1] = i[1];
                o[2] = i[0];
                o[3] = i[3];
            }
            let old = SelectObject(memory, HGDIOBJ(bitmap.0));
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            let _ = UpdateLayeredWindow(
                hwnd,
                Some(screen),
                Some(&POINT { x, y }),
                Some(&SIZE { cx: w, cy: h }),
                Some(memory),
                Some(&POINT { x: 0, y: 0 }),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(memory, old);
        }
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
    }
    let _ = DeleteDC(memory);
    ReleaseDC(None, screen);
}
