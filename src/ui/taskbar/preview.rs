//! Window preview popup for taskbar app buttons, like the native taskbar:
//! one card per window with a live DWM thumbnail, the window title and a close
//! button. It stays open while the cursor is on the app button, on the popup,
//! or on the way between them, and closes shortly after it leaves all three.

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Instant;

use windows::core::w;
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmSetWindowAttribute,
    DwmUnregisterThumbnail, DwmUpdateThumbnailProperties, DWMWA_BORDER_COLOR,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetWindowLongPtrW,
    GetWindowTextW, IsIconic, IsWindow, LoadCursorW, RegisterClassExW, SetCursor,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, GWLP_USERDATA, HWND_TOPMOST, IDC_ARROW,
    IDC_HAND, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WM_ERASEBKGND,
    WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_SETCURSOR, WNDCLASSEXW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, KillTimer, SetTimer,
    SetLayeredWindowAttributes, LWA_ALPHA, WM_TIMER, WS_EX_LAYERED,
};

use crate::config::TaskbarPosition;
use crate::theme::{Rgba, SurfacePalette};
use crate::ui::icons::{self, IconId};
use crate::win32::d2d::{D2dEngine, HwndD2dSurface, TextAlign};
use crate::win32::dpi::MonitorRect;
use crate::win32::taskbar_ctrl::{close_window, extract_path_icon_rgba, focus_hwnd_force};

/// Close this long after the cursor left the button, the popup and the gap.
const LEAVE_GRACE_MS: u128 = 320;
/// Soft fade-in when the popup opens.
const FADE_MS: f32 = 160.0;
const FADE_TIMER: usize = 7;
/// Windows' "no border" value for `DWMWA_BORDER_COLOR`.
const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;

struct Card {
    hwnd: isize,
    title: String,
    thumb: isize,
    /// Card rect (local px): x, y, w, h.
    rect: (f32, f32, f32, f32),
    thumb_box: (f32, f32, f32, f32),
    minimized_or_empty: bool,
}

struct Inner {
    hwnd: HWND,
    engine: Rc<D2dEngine>,
    surface: Option<HwndD2dSurface>,
    visible: bool,
    /// The app button (screen px) and the popup (screen px).
    anchor: RECT,
    rect: RECT,
    group_key: Vec<isize>,
    cards: Vec<Card>,
    icon: Option<(u32, u32, Vec<u8>)>,
    scale: f32,
    palette: SurfacePalette,
    font: String,
    hover: Option<(f32, f32)>,
    tracking: bool,
    left_at: Option<Instant>,
    /// When the current fade-in started (None once fully shown).
    fade_from: Option<Instant>,
}

pub(super) struct PreviewPopup {
    inner: Rc<RefCell<Inner>>,
}

fn register_class() {
    static DONE: OnceLock<()> = OnceLock::new();
    DONE.get_or_init(|| unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else {
            return;
        };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: w!("IridioPreviewPopup"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

fn window_title(h: isize) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(HWND(h as *mut c_void), &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn colorref(c: Rgba) -> COLORREF {
    let r = (c.r.clamp(0.0, 1.0) * 255.0) as u32;
    let g = (c.g.clamp(0.0, 1.0) * 255.0) as u32;
    let b = (c.b.clamp(0.0, 1.0) * 255.0) as u32;
    COLORREF(r | (g << 8) | (b << 16))
}

impl PreviewPopup {
    pub(super) fn create(engine: Rc<D2dEngine>, exclude_from_capture: bool) -> Option<Self> {
        register_class();
        let hinst = unsafe { GetModuleHandleW(None) }.ok()?;
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                w!("IridioPreviewPopup"),
                w!("Iridio Window Preview"),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                hinst,
                None,
            )
        }
        .ok()?;
        crate::win32::set_capture_exclusion(hwnd, exclude_from_capture);
        unsafe {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        }
        unsafe {
            let pref = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &pref as *const _ as *const c_void,
                size_of::<i32>() as u32,
            );
        }
        let inner = Rc::new(RefCell::new(Inner {
            hwnd,
            engine,
            surface: None,
            visible: false,
            anchor: RECT::default(),
            rect: RECT::default(),
            group_key: Vec::new(),
            cards: Vec::new(),
            icon: None,
            scale: 1.0,
            palette: SurfacePalette::for_config(&crate::config::AppConfig::default()),
            font: String::from("Segoe UI"),
            hover: None,
            tracking: false,
            left_at: None,
            fade_from: None,
        }));
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::as_ptr(&inner) as isize);
        }
        Some(Self { inner })
    }

    pub(super) fn is_visible(&self) -> bool {
        self.inner.borrow().visible
    }

    /// Still fading in (a shown preview is a static picture).
    pub(super) fn is_fading(&self) -> bool {
        self.inner.try_borrow().map(|i| i.fade_from.is_some()).unwrap_or(false)
    }

    /// Showing the windows of `group` (or still the same ones)?
    pub(super) fn shows(&self, group: &[isize]) -> bool {
        let i = self.inner.borrow();
        i.visible && i.group_key == group
    }

    pub(super) fn set_anchor(&self, anchor: RECT) {
        self.inner.borrow_mut().anchor = anchor;
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn show(
        &mut self,
        group: &[isize],
        exe_path: &str,
        anchor: RECT,
        pos: TaskbarPosition,
        bar: RECT,
        mon: &MonitorRect,
        scale: f32,
        palette: SurfacePalette,
        font: &str,
    ) {
        let mut i = self.inner.borrow_mut();
        let was_visible = i.visible;
        i.clear_thumbs();
        let windows: Vec<isize> = group
            .iter()
            .copied()
            .filter(|&h| unsafe { IsWindow(HWND(h as *mut c_void)) }.as_bool())
            .collect();
        if windows.is_empty() {
            drop(i);
            self.hide();
            return;
        }
        i.group_key = group.to_vec();
        i.anchor = anchor;
        i.scale = scale;
        i.palette = palette;
        i.font = font.to_string();
        i.hover = None;
        i.left_at = None;
        i.icon = extract_path_icon_rgba(exe_path);

        // Card size; shrink when many windows would not fit the monitor.
        let n = windows.len() as f32;
        let mut k = 1.0f32;
        let pad = 8.0 * scale;
        let gap = 6.0 * scale;
        let max_w = (mon.width() as f32 - 24.0 * scale).max(200.0);
        let card_w = |k: f32| 236.0 * scale * k;
        while k > 0.45 && pad * 2.0 + n * card_w(k) + (n - 1.0) * gap > max_w {
            k -= 0.05;
        }
        let cw = card_w(k);
        let title_h = 30.0 * scale;
        let thumb_h = 128.0 * scale * k;
        let ch = title_h + thumb_h + 6.0 * scale;
        let win_w = (pad * 2.0 + n * cw + (n - 1.0) * gap).round() as i32;
        let win_h = (pad * 2.0 + ch).round() as i32;

        // Place it next to the bar, centred on the button, inside the monitor.
        let acx = (anchor.left + anchor.right) / 2;
        let acy = (anchor.top + anchor.bottom) / 2;
        let off = (6.0 * scale) as i32;
        let (mut x, mut y) = match pos {
            TaskbarPosition::Top | TaskbarPosition::Detached => (acx - win_w / 2, bar.bottom + off),
            TaskbarPosition::Bottom => (acx - win_w / 2, bar.top - off - win_h),
            TaskbarPosition::Left => (bar.right + off, acy - win_h / 2),
            TaskbarPosition::Right => (bar.left - off - win_w, acy - win_h / 2),
        };
        x = x.clamp(mon.left + 8, (mon.right - 8 - win_w).max(mon.left + 8));
        y = y.clamp(mon.top + 8, (mon.bottom - 8 - win_h).max(mon.top + 8));
        i.rect = RECT {
            left: x,
            top: y,
            right: x + win_w,
            bottom: y + win_h,
        };

        // Cards with live thumbnails.
        let dest = i.hwnd;
        let mut cards = Vec::with_capacity(windows.len());
        for (idx, h) in windows.iter().enumerate() {
            let cx = pad + idx as f32 * (cw + gap);
            let cy = pad;
            let tb = (cx + 6.0 * scale, cy + title_h, cw - 12.0 * scale, thumb_h);
            let src = HWND(*h as *mut c_void);
            let iconic = unsafe { IsIconic(src) }.as_bool();
            let mut thumb = 0isize;
            let mut empty = true;
            if !iconic {
                if let Ok(t) = unsafe { DwmRegisterThumbnail(dest, src) } {
                    thumb = t;
                    if let Ok(sz) = unsafe { DwmQueryThumbnailSourceSize(t) } {
                        if sz.cx > 40 && sz.cy > 40 {
                            empty = false;
                            let fit = (tb.2 / sz.cx as f32).min(tb.3 / sz.cy as f32);
                            let (dw, dh) = (sz.cx as f32 * fit, sz.cy as f32 * fit);
                            let dx = tb.0 + (tb.2 - dw) * 0.5;
                            let dy = tb.1 + (tb.3 - dh) * 0.5;
                            let props = DWM_THUMBNAIL_PROPERTIES {
                                dwFlags: DWM_TNP_RECTDESTINATION
                                    | DWM_TNP_VISIBLE
                                    | DWM_TNP_OPACITY
                                    | DWM_TNP_SOURCECLIENTAREAONLY,
                                rcDestination: RECT {
                                    left: dx.round() as i32,
                                    top: dy.round() as i32,
                                    right: (dx + dw).round() as i32,
                                    bottom: (dy + dh).round() as i32,
                                },
                                opacity: 255,
                                fVisible: BOOL(1),
                                fSourceClientAreaOnly: BOOL(0),
                                ..Default::default()
                            };
                            let _ = unsafe { DwmUpdateThumbnailProperties(t, &props) };
                        }
                    }
                }
            }
            cards.push(Card {
                hwnd: *h,
                title: window_title(*h),
                thumb,
                rect: (cx, cy, cw, ch),
                thumb_box: tb,
                minimized_or_empty: empty,
            });
        }
        i.cards = cards;

        // Window chrome in the theme.
        unsafe {
            let dark = BOOL(if i.palette.is_light { 0 } else { 1 });
            let _ = DwmSetWindowAttribute(
                dest,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const _ as *const c_void,
                size_of::<BOOL>() as u32,
            );
            // No outline: like the native preview, only the rounded edge and
            // the system shadow.
            let border = COLORREF(DWMWA_COLOR_NONE);
            let _ = DwmSetWindowAttribute(
                dest,
                DWMWA_BORDER_COLOR,
                &border as *const _ as *const c_void,
                size_of::<COLORREF>() as u32,
            );
            if !was_visible {
                // Start transparent; the fade timer brings it up.
                let _ = SetLayeredWindowAttributes(dest, COLORREF(0), 0, LWA_ALPHA);
            }
            let _ = SetWindowPos(
                dest,
                HWND_TOPMOST,
                x,
                y,
                win_w,
                win_h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        let (w, h) = (win_w as u32, win_h as u32);
        let engine = i.engine.clone();
        match i.surface.as_mut() {
            Some(s) => {
                let _ = s.resize(w, h);
            }
            None => i.surface = HwndD2dSurface::new(&engine, dest, w, h).ok(),
        }
        i.visible = true;
        i.redraw();
        if !was_visible {
            i.fade_from = Some(Instant::now());
            i.set_thumb_opacity(0);
            unsafe {
                SetTimer(dest, FADE_TIMER, 15, None);
            }
        }
    }

    pub(super) fn hide(&mut self) {
        let mut i = self.inner.borrow_mut();
        i.hide();
    }

    /// Close it once the cursor has left the button, the popup and the gap
    /// between them for a moment.
    pub(super) fn tick(&mut self) {
        let mut i = self.inner.borrow_mut();
        if !i.visible {
            return;
        }
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        if i.in_hot_zone(pt) {
            i.left_at = None;
            return;
        }
        let since = *i.left_at.get_or_insert_with(Instant::now);
        if since.elapsed().as_millis() >= LEAVE_GRACE_MS {
            i.hide();
        }
    }
}

impl Drop for PreviewPopup {
    fn drop(&mut self) {
        let mut i = self.inner.borrow_mut();
        i.clear_thumbs();
        let hwnd = i.hwnd;
        i.surface = None;
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
    }
}

impl Inner {
    fn clear_thumbs(&mut self) {
        for c in self.cards.drain(..) {
            if c.thumb != 0 {
                unsafe {
                    let _ = DwmUnregisterThumbnail(c.thumb);
                }
            }
        }
    }

    /// Advance the fade-in; true while it still runs.
    fn fade_step(&mut self) -> bool {
        let Some(t0) = self.fade_from else {
            return false;
        };
        let t = (t0.elapsed().as_secs_f32() * 1000.0 / FADE_MS).clamp(0.0, 1.0);
        let e = 1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t); // ease-out cubic
        let a = (e * 255.0).round() as u8;
        unsafe {
            let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), a, LWA_ALPHA);
        }
        self.set_thumb_opacity(a);
        if t >= 1.0 {
            self.fade_from = None;
            return false;
        }
        true
    }

    /// DWM draws thumbnails on top of the window, outside its layered alpha.
    fn set_thumb_opacity(&self, a: u8) {
        for c in &self.cards {
            if c.thumb != 0 {
                let props = DWM_THUMBNAIL_PROPERTIES {
                    dwFlags: DWM_TNP_OPACITY,
                    opacity: a,
                    ..Default::default()
                };
                unsafe {
                    let _ = DwmUpdateThumbnailProperties(c.thumb, &props);
                }
            }
        }
    }

    fn hide(&mut self) {
        self.clear_thumbs();
        self.fade_from = None;
        unsafe {
            let _ = KillTimer(self.hwnd, FADE_TIMER);
        }
        self.visible = false;
        self.group_key.clear();
        self.hover = None;
        self.left_at = None;
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn in_hot_zone(&self, p: POINT) -> bool {
        let inside = |r: &RECT, m: i32| {
            p.x >= r.left - m && p.x < r.right + m && p.y >= r.top - m && p.y < r.bottom + m
        };
        let (a, r) = (&self.anchor, &self.rect);
        if inside(r, 2) || inside(a, 2) {
            return true;
        }
        // The gap between the button and the popup.
        if a.bottom <= r.top || r.bottom <= a.top {
            let top = a.bottom.min(r.bottom);
            let bottom = a.top.max(r.top);
            p.y >= top && p.y < bottom && p.x >= a.left.min(r.left) && p.x < a.right.max(r.right)
        } else {
            let left = a.right.min(r.right);
            let right = a.left.max(r.left);
            p.x >= left && p.x < right && p.y >= a.top.min(r.top) && p.y < a.bottom.max(r.bottom)
        }
    }

    fn card_at(&self, x: f32, y: f32) -> Option<usize> {
        self.cards.iter().position(|c| {
            let (cx, cy, cw, ch) = c.rect;
            x >= cx && x < cx + cw && y >= cy && y < cy + ch
        })
    }

    fn close_rect(&self, idx: usize) -> (f32, f32, f32, f32) {
        let (cx, cy, cw, _) = self.cards[idx].rect;
        let s = self.scale;
        let b = 24.0 * s;
        (cx + cw - b - 4.0 * s, cy + 3.0 * s, b, b)
    }

    fn redraw(&mut self) {
        let Some(surface) = self.surface.as_mut() else {
            return;
        };
        let engine = self.engine.clone();
        let p = self.palette;
        let s = self.scale;
        let font = self.font.clone();
        let hover = self.hover;
        let hovered = hover.and_then(|(x, y)| {
            self.cards.iter().position(|c| {
                let (cx, cy, cw, ch) = c.rect;
                x >= cx && x < cx + cw && y >= cy && y < cy + ch
            })
        });
        let close_rects: Vec<_> = (0..self.cards.len())
            .map(|i| {
                let (cx, cy, cw, _) = self.cards[i].rect;
                let b = 24.0 * s;
                (cx + cw - b - 4.0 * s, cy + 3.0 * s, b, b)
            })
            .collect();
        let cards = &self.cards;
        let icon = self.icon.as_ref();
        let (w, h) = (surface.width() as f32, surface.height() as f32);
        let _ = surface.draw(&engine, |c| {
            let bg = Rgba {
                a: 1.0,
                ..p.bg
            };
            c.clear(bg);
            c.fill_rect(0.0, 0.0, w, h, bg);
            for (idx, card) in cards.iter().enumerate() {
                let (cx, cy, cw, ch) = card.rect;
                let is_hover = hovered == Some(idx);
                if is_hover {
                    c.fill_rounded_rect(cx, cy, cw, ch, 8.0 * s, 8.0 * s, p.ink(0.08));
                }
                // Title (leaves room for the close button)
                let (bx, by, bw, bh) = close_rects[idx];
                c.draw_text(
                    if card.title.is_empty() { "Window" } else { &card.title },
                    cx + 10.0 * s,
                    cy + 2.0 * s,
                    (bx - cx - 14.0 * s).max(20.0),
                    26.0 * s,
                    &font,
                    11.0 * s,
                    false,
                    p.text_primary,
                    TextAlign::Left,
                );
                if is_hover {
                    let over_close = hover.is_some_and(|(x, y)| {
                        x >= bx && x < bx + bw && y >= by && y < by + bh
                    });
                    if over_close {
                        c.fill_rounded_rect(bx, by, bw, bh, 6.0 * s, 6.0 * s, Rgba::from_hex(0xC42B1C));
                    }
                    icons::draw_icon(
                        c,
                        IconId::Close,
                        bx + bw * 0.5,
                        by + bh * 0.5,
                        11.0 * s,
                        if over_close { Rgba::WHITE } else { p.text_secondary },
                        1.4 * s,
                    );
                }
                // Thumbnail area: DWM draws the live picture on top; for a
                // minimized window show the app icon instead.
                let (tx, ty, tw, th) = card.thumb_box;
                if card.minimized_or_empty {
                    c.fill_rounded_rect(tx, ty, tw, th, 6.0 * s, 6.0 * s, p.ink(0.05));
                    if let Some((iw, ih, rgba)) = icon {
                        let sz = 40.0 * s;
                        c.draw_rgba_bitmap(
                            rgba,
                            *iw,
                            *ih,
                            tx + (tw - sz) * 0.5,
                            ty + (th - sz) * 0.5 - 8.0 * s,
                            sz,
                            sz,
                            0.0,
                        );
                    }
                    c.draw_text(
                        "Minimized",
                        tx,
                        ty + th * 0.5 + 18.0 * s,
                        tw,
                        16.0 * s,
                        &font,
                        9.5 * s,
                        false,
                        p.text_muted,
                        TextAlign::Center,
                    );
                }
            }
        });
    }

    fn on_move(&mut self, x: f32, y: f32) {
        if !self.tracking {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
            self.tracking = true;
        }
        let before = self.hover.and_then(|(hx, hy)| self.card_at(hx, hy));
        let before_close = self.hover.is_some_and(|(hx, hy)| self.over_close(hx, hy));
        self.hover = Some((x, y));
        if before != self.card_at(x, y) || before_close != self.over_close(x, y) {
            self.redraw();
        }
    }

    fn over_close(&self, x: f32, y: f32) -> bool {
        self.card_at(x, y).is_some_and(|i| {
            let (bx, by, bw, bh) = self.close_rect(i);
            x >= bx && x < bx + bw && y >= by && y < by + bh
        })
    }

    /// Returns the window to close or to activate.
    fn on_click(&mut self, x: f32, y: f32, middle: bool) -> Option<(isize, bool)> {
        let idx = self.card_at(x, y)?;
        let h = self.cards[idx].hwnd;
        let close = middle || self.over_close(x, y);
        Some((h, close))
    }

}

fn lparam_xy(lp: LPARAM) -> (f32, f32) {
    let x = (lp.0 & 0xFFFF) as u16 as i16 as f32;
    let y = ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
    (x, y)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Inner>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let cell = &*ptr;
    match msg {
        WM_TIMER if wp.0 == FADE_TIMER => {
            let running = cell.try_borrow_mut().map(|mut i| i.fade_step()).unwrap_or(true);
            if !running {
                let _ = KillTimer(hwnd, FADE_TIMER);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if let Ok(mut i) = cell.try_borrow_mut() {
                let (x, y) = lparam_xy(lp);
                i.on_move(x, y);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Ok(mut i) = cell.try_borrow_mut() {
                i.tracking = false;
                i.hover = None;
                i.redraw();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_MBUTTONUP => {
            let action = cell.try_borrow_mut().ok().and_then(|mut i| {
                let (x, y) = lparam_xy(lp);
                i.on_click(x, y, msg == WM_MBUTTONUP)
            });
            if let Some((h, close)) = action {
                if close {
                    close_window(h);
                } else {
                    focus_hwnd_force(HWND(h as *mut c_void));
                }
                if let Ok(mut i) = cell.try_borrow_mut() {
                    i.hide();
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let on_card = cell
                .try_borrow()
                .ok()
                .and_then(|i| i.hover.and_then(|(x, y)| i.card_at(x, y)))
                .is_some();
            if let Ok(c) = LoadCursorW(None, if on_card { IDC_HAND } else { IDC_ARROW }) {
                SetCursor(c);
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
