//! Themed popup menus that replace the plain Win32 ones everywhere in the app.
//!
//! [`track_hmenu`] reads an ordinary `HMENU` (items, separators, check marks,
//! disabled items, submenus) and shows it with the app's colours, font and
//! rounded corners; it returns the chosen command id like
//! `TrackPopupMenu(TPM_RETURNCMD)`. [`show`] takes items directly (for menus
//! with section headers such as jump lists).

use std::cell::OnceCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Instant;

use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{GetWindow, GW_HWNDPREV, SWP_NOMOVE, SWP_NOSIZE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
    GetMenuItemCount, GetMenuItemInfoW, LoadCursorW, MsgWaitForMultipleObjects, PeekMessageW,
    PostMessageW, PostQuitMessage, RegisterClassExW, SetForegroundWindow, SetWindowPos,
    TranslateMessage, CS_DROPSHADOW, HMENU, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE, MENUITEMINFOW,
    MFS_CHECKED, MFS_DISABLED, MFT_SEPARATOR, MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_STRING,
    MIIM_SUBMENU, MSG, PM_REMOVE, QS_ALLINPUT, SWP_NOACTIVATE, SWP_SHOWWINDOW, WM_CHAR,
    WM_ERASEBKGND, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NULL, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SYSKEYDOWN, WM_SYSKEYUP, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};

use crate::state::AppState;
use crate::theme::{resolve_font_family, Rgba, SurfacePalette};
use crate::ui::icons::{self, IconId};
use crate::win32::d2d::{D2dEngine, HwndD2dSurface, TextAlign};
use crate::win32::dpi;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKind {
    Item,
    Separator,
    /// Muted, non-clickable section title.
    Header,
}

#[derive(Debug, Clone)]
pub struct MenuItem {
    pub kind: MenuKind,
    pub text: String,
    /// Right-aligned hint (text after a tab in Win32 menus).
    pub shortcut: String,
    pub id: u32,
    pub checked: bool,
    pub disabled: bool,
    pub sub: Vec<MenuItem>,
}

impl MenuItem {
    pub fn item(id: u32, text: impl Into<String>) -> Self {
        Self {
            kind: MenuKind::Item,
            text: text.into(),
            shortcut: String::new(),
            id,
            checked: false,
            disabled: false,
            sub: Vec::new(),
        }
    }
    pub fn header(text: impl Into<String>) -> Self {
        Self {
            kind: MenuKind::Header,
            ..Self::item(0, text)
        }
    }
    pub fn separator() -> Self {
        Self {
            kind: MenuKind::Separator,
            ..Self::item(0, "")
        }
    }
    fn selectable(&self) -> bool {
        self.kind == MenuKind::Item && !self.disabled
    }
}

static STATE: OnceLock<AppState> = OnceLock::new();

/// Lets menus follow the app theme. Call once at startup.
pub fn set_state(state: AppState) {
    let _ = STATE.set(state);
}

thread_local! {
    static ENGINE: OnceCell<Option<Rc<D2dEngine>>> = const { OnceCell::new() };
}

fn engine() -> Option<Rc<D2dEngine>> {
    ENGINE.with(|e| e.get_or_init(|| D2dEngine::new().ok().map(Rc::new)).clone())
}

/// Strip Win32 mnemonics: "&Open" → "Open", "&&" → "&".
fn clean_label(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                out.push('&');
                chars.next();
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Items of a Win32 popup menu, submenus included.
pub fn read_hmenu(menu: HMENU) -> Vec<MenuItem> {
    let mut out = Vec::new();
    let n = unsafe { GetMenuItemCount(menu) };
    for i in 0..n.max(0) {
        let mut buf = [0u16; 512];
        let mut mii = MENUITEMINFOW {
            cbSize: size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU | MIIM_STRING,
            dwTypeData: PWSTR(buf.as_mut_ptr()),
            cch: buf.len() as u32 - 1,
            ..Default::default()
        };
        if unsafe { GetMenuItemInfoW(menu, i as u32, BOOL(1), &mut mii) }.is_err() {
            continue;
        }
        if mii.fType.0 & MFT_SEPARATOR.0 != 0 {
            out.push(MenuItem::separator());
            continue;
        }
        let raw = String::from_utf16_lossy(&buf[..mii.cch as usize]);
        let (label, shortcut) = match raw.split_once('\t') {
            Some((a, b)) => (a.to_string(), b.to_string()),
            None => (raw, String::new()),
        };
        let sub = if !mii.hSubMenu.0.is_null() {
            read_hmenu(mii.hSubMenu)
        } else {
            Vec::new()
        };
        out.push(MenuItem {
            kind: MenuKind::Item,
            text: clean_label(&label),
            shortcut,
            id: mii.wID,
            checked: mii.fState.0 & MFS_CHECKED.0 != 0,
            disabled: mii.fState.0 & MFS_DISABLED.0 != 0,
            sub,
        });
    }
    out
}

/// Show a Win32 menu themed, at `(x, y)` (screen px). Returns the command id
/// (0 when dismissed), like `TrackPopupMenu(TPM_RETURNCMD)`.
pub fn track_hmenu(owner: HWND, menu: HMENU, x: i32, y: i32, prefer_above: bool) -> u32 {
    let items = read_hmenu(menu);
    show(owner, &items, x, y, prefer_above).unwrap_or(0)
}

/// Show `items` at `(x, y)`; returns the id of the chosen item.
pub fn show(owner: HWND, items: &[MenuItem], x: i32, y: i32, prefer_above: bool) -> Option<u32> {
    if items.iter().all(|i| !i.selectable() && i.sub.is_empty()) {
        return None;
    }
    run_menu(owner, items, x, y, prefer_above, None)
}

/// A select-style list under an anchor (screen rect `(x, y, w, h)`), at least
/// as wide as it; opens above the anchor when there is no room below.
pub fn dropdown(owner: HWND, items: &[MenuItem], anchor: (i32, i32, i32, i32)) -> Option<u32> {
    let (ax, ay, aw, ah) = anchor;
    let gap = (4.0 * dpi::monitor_from_point(ax, ay).scale()) as i32;
    run_menu(owner, items, ax, ay + ah + gap, false, Some((ay - gap, aw)))
}

fn run_menu(
    owner: HWND,
    items: &[MenuItem],
    x: i32,
    y: i32,
    prefer_above: bool,
    drop: Option<(i32, i32)>,
) -> Option<u32> {
    if items.iter().all(|i| !i.selectable() && i.sub.is_empty()) {
        return None;
    }
    let engine = engine()?;
    let style = Style::current(x, y);
    register_class();
    let mut m = Modal {
        drop,
        engine,
        style,
        levels: Vec::new(),
        opened_at: Instant::now(),
        open_pt: POINT { x, y },
        owner,
    };
    m.open_level(items.to_vec(), x, y, prefer_above, None);
    if m.levels.is_empty() {
        return None;
    }
    unsafe {
        let _ = SetForegroundWindow(owner);
    }
    let result = m.run();
    m.close_from(0);
    unsafe {
        let _ = PostMessageW(owner, WM_NULL, WPARAM(0), LPARAM(0));
    }
    result
}

#[derive(Clone)]
struct Style {
    palette: SurfacePalette,
    bg: Rgba,
    font: &'static str,
    s: f32,
}

impl Style {
    fn current(x: i32, y: i32) -> Self {
        let cfg = STATE
            .get()
            .and_then(|st| st.lock().ok().map(|s| s.config.clone()))
            .unwrap_or_default();
        let palette = SurfacePalette::for_config(&cfg);
        let base = if palette.is_light {
            Rgba::from_hex(0xF9F9FB)
        } else {
            Rgba::from_hex(0x1F1F23)
        };
        // The palette background is translucent; lay it over a solid base.
        let a = palette.bg.a.clamp(0.0, 1.0);
        let bg = Rgba {
            r: base.r * (1.0 - a) + palette.bg.r * a,
            g: base.g * (1.0 - a) + palette.bg.g * a,
            b: base.b * (1.0 - a) + palette.bg.b * a,
            a: 1.0,
        };
        Self {
            palette,
            bg,
            font: resolve_font_family(cfg.font_family),
            s: dpi::monitor_from_point(x, y).scale(),
        }
    }
}

struct Level {
    hwnd: HWND,
    surface: Option<HwndD2dSurface>,
    items: Vec<MenuItem>,
    /// Item (y, h) inside the level, local px.
    rows: Vec<(f32, f32)>,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    hover: Option<usize>,
    /// Item index in the parent level that opened this one.
    from: Option<usize>,
}

impl Level {
    fn contains(&self, p: POINT) -> bool {
        p.x >= self.x && p.x < self.x + self.w && p.y >= self.y && p.y < self.y + self.h
    }
    fn row_at(&self, p: POINT) -> Option<usize> {
        if !self.contains(p) {
            return None;
        }
        let ly = (p.y - self.y) as f32;
        self.rows.iter().position(|&(ry, rh)| ly >= ry && ly < ry + rh)
    }
}

struct Modal {
    /// Dropdown mode: (anchor top for flipping up, minimum width).
    drop: Option<(i32, i32)>,
    /// Menus are owned by this window, so they always stay above it.
    owner: HWND,
    engine: Rc<D2dEngine>,
    style: Style,
    levels: Vec<Level>,
    opened_at: Instant,
    open_pt: POINT,
}

fn register_class() {
    static DONE: OnceLock<()> = OnceLock::new();
    DONE.get_or_init(|| unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else {
            return;
        };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: w!("NotchMonardMenu"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn colorref(c: Rgba) -> COLORREF {
    let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0) as u32;
    COLORREF(ch(c.r) | (ch(c.g) << 8) | (ch(c.b) << 16))
}

impl Modal {
    fn item_h(&self, it: &MenuItem) -> f32 {
        let s = self.style.s;
        match it.kind {
            MenuKind::Item => 32.0 * s,
            MenuKind::Separator => 9.0 * s,
            MenuKind::Header => 26.0 * s,
        }
    }

    /// Create a menu window for `items` near (x, y): below/right by default,
    /// flipped to stay on the monitor.
    fn open_level(&mut self, items: Vec<MenuItem>, x: i32, y: i32, prefer_above: bool, from: Option<(usize, i32)>) {
        let s = self.style.s;
        let font = self.style.font;
        let pad_y = 4.0 * s;
        let mut text_w: f32 = 0.0;
        let mut short_w: f32 = 0.0;
        let mut rows = Vec::with_capacity(items.len());
        let mut cy = pad_y;
        for it in &items {
            let h = self.item_h(it);
            rows.push((cy, h));
            cy += h;
            if it.kind != MenuKind::Separator {
                let fs = if it.kind == MenuKind::Header { 10.5 * s } else { 12.5 * s };
                let label: String = it.text.chars().take(64).collect();
                let (tw, _) = self.engine.measure_text_wrapped(&label, font, fs, it.kind == MenuKind::Header, 4000.0);
                text_w = text_w.max(tw);
                if !it.shortcut.is_empty() {
                    let (sw, _) = self.engine.measure_text_wrapped(&it.shortcut, font, 11.0 * s, false, 4000.0);
                    short_w = short_w.max(sw + 24.0 * s);
                }
            }
        }
        let has_sub = items.iter().any(|i| !i.sub.is_empty());
        let left_col = 36.0 * s;
        let right_col = if has_sub { 28.0 * s } else { 16.0 * s };
        let mut w = (left_col + text_w + short_w + right_col).clamp(180.0 * s, 460.0 * s).ceil() as i32;
        if from.is_none() {
            if let Some((_, min_w)) = self.drop {
                w = w.max(min_w);
            }
        }
        let h = (cy + pad_y).ceil() as i32;

        let mon = dpi::monitor_from_point(x, y);
        let (mut wx, mut wy) = (x, y);
        match from {
            None => {
                if let Some((top, _)) = self.drop {
                    if wy + h > mon.bottom && top - h >= mon.top {
                        wy = top - h;
                    }
                } else if prefer_above || wy + h > mon.bottom {
                    wy = y - h;
                }
                if wx + w > mon.right {
                    wx = x - w;
                }
            }
            Some((_, parent_right)) => {
                // Submenu: to the right of the parent, else to its left.
                wx = parent_right - (2.0 * s) as i32;
                if wx + w > mon.right {
                    let parent_left = self.levels.last().map(|l| l.x).unwrap_or(x);
                    wx = parent_left - w + (2.0 * s) as i32;
                }
                wy = y - (pad_y as i32);
                if wy + h > mon.bottom {
                    wy = mon.bottom - h;
                }
            }
        }
        wx = wx.clamp(mon.left, (mon.right - w).max(mon.left));
        wy = wy.clamp(mon.top, (mon.bottom - h).max(mon.top));

        let Ok(hinst) = (unsafe { GetModuleHandleW(None) }) else {
            return;
        };
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                w!("NotchMonardMenu"),
                w!("NotchMonard Menu"),
                WS_POPUP,
                wx,
                wy,
                w,
                h,
                self.owner,
                None,
                hinst,
                None,
            )
        };
        let Ok(hwnd) = hwnd else { return };
        unsafe {
            let pref = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &pref as *const _ as *const c_void,
                size_of::<i32>() as u32,
            );
            let dark = BOOL(if self.style.palette.is_light { 0 } else { 1 });
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const _ as *const c_void,
                size_of::<BOOL>() as u32,
            );
            let border = colorref(self.style.palette.border);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                &border as *const _ as *const c_void,
                size_of::<COLORREF>() as u32,
            );
        }
        let surface = HwndD2dSurface::new(&self.engine, hwnd, w as u32, h as u32).ok();
        let mut lvl = Level {
            hwnd,
            surface,
            items,
            rows,
            x: wx,
            y: wy,
            w,
            h,
            hover: None,
            from: from.map(|(i, _)| i),
        };
        unsafe {
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, wx, wy, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
        // Draw once the window is shown: a frame drawn while hidden is lost.
        self.draw(&mut lvl);
        self.levels.push(lvl);
    }

    fn close_from(&mut self, depth: usize) {
        while self.levels.len() > depth {
            if let Some(l) = self.levels.pop() {
                drop(l.surface);
                unsafe {
                    let _ = DestroyWindow(l.hwnd);
                }
            }
        }
        if depth == 0 {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    }

    fn draw(&self, lvl: &mut Level) {
        let st = &self.style;
        let p = st.palette;
        let s = st.s;
        let font = st.font;
        let w = lvl.w as f32;
        let hover = lvl.hover;
        let items = &lvl.items;
        let rows = &lvl.rows;
        let Some(surface) = lvl.surface.as_mut() else {
            return;
        };
        let _ = surface.draw(&self.engine, |c| {
            c.clear(st.bg);
            for (i, it) in items.iter().enumerate() {
                let (ry, rh) = rows[i];
                match it.kind {
                    MenuKind::Separator => {
                        let ly = (ry + rh * 0.5).round() + 0.5;
                        c.draw_line(10.0 * s, ly, w - 10.0 * s, ly, (1.0 * s).max(1.0), p.ink(0.10));
                    }
                    MenuKind::Header => {
                        c.draw_text(
                            &it.text,
                            14.0 * s,
                            ry + 2.0 * s,
                            w - 28.0 * s,
                            rh - 2.0 * s,
                            font,
                            10.5 * s,
                            true,
                            p.text_muted,
                            TextAlign::Left,
                        );
                    }
                    MenuKind::Item => {
                        let hot = hover == Some(i) && it.selectable();
                        if hot {
                            c.fill_rounded_rect(
                                4.0 * s,
                                ry + 1.0 * s,
                                w - 8.0 * s,
                                rh - 2.0 * s,
                                5.0 * s,
                                5.0 * s,
                                p.ink(if p.is_light { 0.07 } else { 0.10 }),
                            );
                            // Accent bar like Windows 11 lists
                            c.fill_rounded_rect(
                                4.0 * s,
                                ry + rh * 0.30,
                                3.0 * s,
                                rh * 0.40,
                                1.5 * s,
                                1.5 * s,
                                p.accent,
                            );
                        }
                        let fg = if it.disabled { p.text_muted } else { p.text_primary };
                        if it.checked {
                            let cx = 20.0 * s;
                            let cy = ry + rh * 0.5;
                            let k = 5.0 * s;
                            let col = if it.disabled { p.text_muted } else { p.accent };
                            c.draw_line(cx - k, cy, cx - k * 0.3, cy + k * 0.7, 1.6 * s, col);
                            c.draw_line(cx - k * 0.3, cy + k * 0.7, cx + k, cy - k * 0.7, 1.6 * s, col);
                        }
                        let label: String = if it.text.chars().count() > 64 {
                            format!("{}…", it.text.chars().take(62).collect::<String>())
                        } else {
                            it.text.clone()
                        };
                        c.draw_text(
                            &label,
                            36.0 * s,
                            ry,
                            w - 36.0 * s - 28.0 * s,
                            rh,
                            font,
                            12.5 * s,
                            false,
                            fg,
                            TextAlign::Left,
                        );
                        if !it.shortcut.is_empty() {
                            c.draw_text(
                                &it.shortcut,
                                36.0 * s,
                                ry,
                                w - 36.0 * s - if it.sub.is_empty() { 14.0 * s } else { 28.0 * s },
                                rh,
                                font,
                                11.0 * s,
                                false,
                                p.text_muted,
                                TextAlign::Right,
                            );
                        }
                        if !it.sub.is_empty() {
                            icons::draw_icon(
                                c,
                                IconId::ChevronRight,
                                w - 16.0 * s,
                                ry + rh * 0.5,
                                10.0 * s,
                                if it.disabled { p.text_muted } else { p.text_secondary },
                                1.4 * s,
                            );
                        }
                    }
                }
            }
        });
    }

    fn redraw(&mut self, depth: usize) {
        if depth >= self.levels.len() {
            return;
        }
        let mut lvl = self.levels.remove(depth);
        self.draw(&mut lvl);
        self.levels.insert(depth, lvl);
    }

    fn set_hover(&mut self, depth: usize, idx: Option<usize>) {
        if self.levels[depth].hover != idx {
            self.levels[depth].hover = idx;
            self.redraw(depth);
        }
    }

    /// Open the submenu of item `idx` in level `depth` (closing deeper ones).
    fn open_sub(&mut self, depth: usize, idx: usize) {
        if self.levels.get(depth + 1).is_some_and(|l| l.from == Some(idx)) {
            return;
        }
        self.close_from(depth + 1);
        let lvl = &self.levels[depth];
        let it = &lvl.items[idx];
        if it.sub.is_empty() || it.disabled {
            return;
        }
        let sub = it.sub.clone();
        let y = lvl.y + lvl.rows[idx].0 as i32;
        let right = lvl.x + lvl.w;
        self.open_level(sub, right, y, false, Some((idx, right)));
    }

    fn step(&mut self, depth: usize, dir: i32) {
        let lvl = &self.levels[depth];
        let n = lvl.items.len() as i32;
        if n == 0 {
            return;
        }
        let mut i = lvl.hover.map(|h| h as i32).unwrap_or(if dir > 0 { -1 } else { n });
        for _ in 0..n {
            i = (i + dir).rem_euclid(n);
            if lvl.items[i as usize].selectable() {
                break;
            }
        }
        self.set_hover(depth, Some(i as usize));
    }

    /// Main loop; returns the chosen id.
    fn run(&mut self) -> Option<u32> {
        let root = self.levels[0].hwnd;
        unsafe {
            SetCapture(root);
        }
        loop {
            if unsafe { GetCapture() } != root {
                return None;
            }
            unsafe {
                let _ = MsgWaitForMultipleObjects(None, false, 40, QS_ALLINPUT);
            }
            self.keep_on_top();
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                match msg.message {
                    WM_QUIT => {
                        unsafe { PostQuitMessage(msg.wParam.0 as i32) };
                        return None;
                    }
                    WM_MOUSEMOVE => self.on_mouse_move(),
                    WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                        let p = cursor();
                        if !self.levels.iter().any(|l| l.contains(p)) {
                            return None;
                        }
                    }
                    WM_LBUTTONUP | WM_RBUTTONUP => {
                        let p = cursor();
                        // The button release that opened the menu does not choose.
                        if self.opened_at.elapsed().as_millis() < 350
                            && (p.x - self.open_pt.x).abs() < 4
                            && (p.y - self.open_pt.y).abs() < 4
                        {
                            continue;
                        }
                        if let Some((depth, idx)) = self.hit(p) {
                            let it = &self.levels[depth].items[idx];
                            if !it.sub.is_empty() {
                                self.open_sub(depth, idx);
                            } else if it.selectable() {
                                return Some(it.id);
                            }
                        }
                    }
                    WM_MOUSEWHEEL | WM_CHAR | WM_KEYUP | WM_SYSKEYUP => {}
                    WM_KEYDOWN | WM_SYSKEYDOWN => {
                        if let Some(r) = self.on_key(msg.wParam.0 as u16) {
                            return r;
                        }
                    }
                    _ => unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    },
                }
            }
        }
    }

    /// Another topmost window (the Island re-raises itself on focus changes)
    /// may have gone above the menu: put every level back on top, in order.
    fn keep_on_top(&self) {
        let Some(top) = self.levels.last() else {
            return;
        };
        let above = unsafe { GetWindow(top.hwnd, GW_HWNDPREV) }.unwrap_or_default();
        if above.0.is_null() || self.levels.iter().any(|l| l.hwnd == above) {
            return;
        }
        for l in &self.levels {
            unsafe {
                let _ = SetWindowPos(
                    l.hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                );
            }
        }
    }

    fn hit(&self, p: POINT) -> Option<(usize, usize)> {
        for (d, l) in self.levels.iter().enumerate().rev() {
            if l.contains(p) {
                return l.row_at(p).map(|i| (d, i));
            }
        }
        None
    }

    fn on_mouse_move(&mut self) {
        let p = cursor();
        match self.hit(p) {
            Some((depth, idx)) => {
                self.set_hover(depth, Some(idx));
                let has_sub = !self.levels[depth].items[idx].sub.is_empty();
                if has_sub {
                    self.open_sub(depth, idx);
                } else if self.levels.len() > depth + 1 {
                    self.close_from(depth + 1);
                }
            }
            None => {
                // Keep the path to an open submenu highlighted.
                let last = self.levels.len() - 1;
                if !self.levels[last].contains(p) {
                    self.set_hover(last, None);
                }
            }
        }
    }

    /// Keyboard: Some(result) ends the menu.
    fn on_key(&mut self, vk: u16) -> Option<Option<u32>> {
        const VK_RETURN: u16 = 0x0D;
        const VK_ESCAPE: u16 = 0x1B;
        const VK_SPACE: u16 = 0x20;
        const VK_LEFT: u16 = 0x25;
        const VK_UP: u16 = 0x26;
        const VK_RIGHT: u16 = 0x27;
        const VK_DOWN: u16 = 0x28;
        const VK_MENU: u16 = 0x12;
        const VK_F10: u16 = 0x79;
        let depth = self.levels.len() - 1;
        match vk {
            VK_ESCAPE | VK_LEFT if depth > 0 => {
                self.close_from(depth);
                None
            }
            VK_ESCAPE | VK_MENU | VK_F10 => Some(None),
            VK_UP => {
                self.step(depth, -1);
                None
            }
            VK_DOWN => {
                self.step(depth, 1);
                None
            }
            VK_RIGHT => {
                if let Some(i) = self.levels[depth].hover {
                    self.open_sub(depth, i);
                    if self.levels.len() > depth + 1 {
                        self.step(depth + 1, 1);
                    }
                }
                None
            }
            VK_RETURN | VK_SPACE => {
                let i = self.levels[depth].hover?;
                let it = &self.levels[depth].items[i];
                if !it.sub.is_empty() {
                    self.open_sub(depth, i);
                    if self.levels.len() > depth + 1 {
                        self.step(depth + 1, 1);
                    }
                    None
                } else if it.selectable() {
                    Some(Some(it.id))
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

fn cursor() -> POINT {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mnemonics_are_removed() {
        assert_eq!(clean_label("&Open"), "Open");
        assert_eq!(clean_label("Save && Close"), "Save & Close");
        assert_eq!(clean_label("Plain"), "Plain");
    }
}
