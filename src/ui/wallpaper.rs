//! Live wallpaper: a built-in animated scene drawn behind the desktop icons.
//!
//! One child window per monitor is parented into Explorer's wallpaper host
//! (the `WorkerW` that Progman creates after message 0x052C). Each window
//! renders through Direct2D: the soft scene is drawn into a quarter-resolution
//! layer and stretched (cheap on the GPU), and stars are drawn at full size.
//!
//! It only animates while the desktop of that monitor can be seen: a window
//! covering it, a fullscreen app / presentation, or running on battery (when
//! that setting is on) stops drawing entirely, so it costs nothing then.

use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    BOOL, CloseHandle, COLORREF, D2DERR_RECREATE_TARGET, HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{RedrawWindow, ValidateRect, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, GetCurrentProcessId, SetWaitableTimer, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
    INFINITE, TIMER_ALL_ACCESS,
};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows, FindWindowExW,
    FindWindowW, GetClassNameW, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindow, IsWindowVisible, MsgWaitForMultipleObjects, PeekMessageW, RegisterClassW,
    SendMessageTimeoutW, SetLayeredWindowAttributes, SetWindowPos, TranslateMessage, GWL_EXSTYLE,
    LWA_ALPHA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WS_EX_LAYERED, HTTRANSPARENT, MSG, PM_REMOVE,
    QS_ALLINPUT, SMTO_NORMAL, WM_ERASEBKGND, WM_NCHITTEST, WM_PAINT, WNDCLASSW, WS_CHILD,
    WS_CLIPSIBLINGS, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_VISIBLE,
};

use crate::config::LiveScene;
use crate::services::should_quit;
use crate::state::AppState;
use crate::theme::{Rgba, SurfacePalette};
use crate::win32::d2d::{Canvas, D2dEngine, HwndD2dSurface, Present, ScaledLayer};
use crate::win32::dpi::{self, MonitorRect};
use crate::win32::gpu_pref;
use crate::win32::gpu_scene::{GpuRenderer, GpuScene, GpuSurface, Params};

/// The soft scene layer is drawn at 1/LAYER_DIV of the monitor size.
const LAYER_DIV: u32 = 4;
/// Shader scenes draw at a quarter of the resolution; their thin edges are anti-aliased in the shader.
const GPU_LAYER_DIV: u32 = 4;
/// Shader key frames per second; displayed frames blend between them.
const KEY_FPS: f32 = 12.0;
const CHECK_EVERY: Duration = Duration::from_millis(750);
/// Frame rate cap while the frames are copied to the window (see `gpu_pref`).
const COPIED_MAX_FPS: u32 = 20;

pub fn spawn(state: AppState) {
    let _ = std::thread::Builder::new()
        .name("nm-wallpaper".into())
        .spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(state)));
        });
}

#[derive(Clone, Copy, PartialEq)]
struct Settings {
    enabled: bool,
    scene: LiveScene,
    fps: u32,
    pause_on_battery: bool,
    accent: (u32, u32, u32),
    light: bool,
}

struct Screen {
    mon: MonitorRect,
    hwnd: HWND,
    /// Pixel size of the window.
    w: u32,
    h: u32,
    /// The Direct2D target, made on first use: a shader scene drawn by
    /// Direct3D alone never needs one (and its graphics device).
    surface: Option<HwndD2dSurface>,
    layer: Option<ScaledLayer>,
    /// Shader scenes: the key frame before `layer`, and the low-res blend of the two.
    prev: Option<ScaledLayer>,
    mix: Option<ScaledLayer>,
    /// Scene time of `prev` (`layer` is one key interval later); NaN = none yet.
    key_t: f32,
    /// The faint stars, drawn once at full resolution.
    stars_layer: Option<ScaledLayer>,
    /// Shader scenes drawn straight by Direct3D (preferred over the D2D layers).
    gsurf: Option<GpuSurface>,
    gsurf_failed: bool,
    /// Consecutive failed GPU frames on this display.
    gpu_fails: u8,
    /// Which of the two key frames is the older one.
    key_older: usize,
    /// The D2D target must be rebuilt after a swap chain used the window.
    d2d_stale: bool,
    /// No swap chain on this window: its frames are drawn into a texture and
    /// copied over (a display is wired to a laptop's discrete GPU, see `gpu_pref`).
    software: bool,
    covered: bool,
    drawn: bool,
}

impl Screen {
    fn reset_layers(&mut self) {
        self.layer = None;
        self.prev = None;
        self.mix = None;
        self.stars_layer = None;
        self.key_t = f32::NAN;
        if self.gsurf.take().is_some() {
            self.d2d_stale = true;
        }
        self.gsurf_failed = false;
    }
}

fn read_settings(state: &AppState) -> Option<Settings> {
    let s = state.lock().ok()?;
    let c = &s.config;
    let pal = SurfacePalette::for_config(c);
    Some(Settings {
        enabled: c.live_wallpaper_enabled,
        scene: c.live_wallpaper_scene,
        fps: c.motion_mode.wallpaper_fps(),
        pause_on_battery: c.live_wallpaper_pause_on_battery,
        accent: (
            (pal.accent.r * 255.0) as u32,
            (pal.accent.g * 255.0) as u32,
            (pal.accent.b * 255.0) as u32,
        ),
        light: pal.is_light,
    })
}

fn run(state: AppState) {
    // Wait for the rest of the app to come up first.
    std::thread::sleep(Duration::from_millis(1500));
    // Made when the wallpaper is first switched on: a second Direct2D engine
    // (and its GPU driver threads) is not needed while it is off.
    let mut engine_slot: Option<D2dEngine> = None;
    register_class();
    // High-resolution timer: a plain millisecond wait rounds up to the 15.6 ms
    // system tick, which caps the scene near 30 fps and makes 60 fps uneven.
    let timer = unsafe {
        CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0).ok()
    };

    let mut screens: Vec<Screen> = Vec::new();
    let mut host: Option<Host> = None;
    let mut monitors: Vec<(i32, i32, i32, i32)> = Vec::new();
    // Whether the windows may be presented with acceleration (see `gpu_pref`).
    let mut copied = false;
    let mut cfg: Option<Settings> = None;
    let mut colors = Colors::from_accent((0x3B, 0x82, 0xF6), false);
    let stars = make_stars(520);
    let motes = make_motes(22);
    let mut anim_t = 0.0f64;
    let mut last_frame = Instant::now();
    let mut next_check = Instant::now();
    let mut paused_all = true;
    // Shader scenes: created on first use; `gpu_failed` stops retrying on a PC without a usable GPU.
    let mut gpu: Option<GpuRenderer> = None;
    let mut gpu_failed = false;
    let mut device_lost = false;
    // Diagnostics: keep animating even when windows cover the desktop (to measure the cost).
    let force_animate = std::env::var_os("IRIDIO_WALLPAPER_ALWAYS").is_some();
    // Diagnostics: behave as if the wallpaper were switched off after this many
    // seconds (to measure what switching it off gives back).
    let off_after = std::env::var("IRIDIO_WALLPAPER_OFF_AFTER")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(|s| Instant::now() + Duration::from_secs(s));

    loop {
        pump_messages();
        if should_quit(&state) {
            break;
        }
        let now = Instant::now();
        if now >= next_check {
            next_check = now + CHECK_EVERY;
            let new_cfg = read_settings(&state);
            let enabled = new_cfg.map(|c| c.enabled).unwrap_or(false)
                && off_after.map_or(true, |t| now < t);
            if !enabled {
                if !screens.is_empty() {
                    teardown(&mut screens, host);
                }
                // Switched off: give the graphics devices back as well. The
                // driver frees its memory only when the last device is gone.
                gpu = None;
                gpu_failed = false;
                engine_slot = None;
                crate::win32::d2d::release_copy_device();
                cfg = new_cfg.map(|c| Settings { enabled: false, ..c });
                wait(500);
                continue;
            }
            if engine_slot.is_none() {
                engine_slot = D2dEngine::new().ok();
            }
            if engine_slot.is_none() {
                wait(2000);
                continue;
            }
            let c = new_cfg.unwrap_or(Settings {
                enabled: true,
                scene: LiveScene::Aurora,
                fps: 15,
                pause_on_battery: true,
                accent: (0x3B, 0x82, 0xF6),
                light: false,
            });
            if cfg.map(|o| (o.accent, o.light, o.scene)) != Some((c.accent, c.light, c.scene)) {
                colors = Colors::from_accent(c.accent, c.light);
                // A window that had a flip-model swap chain can no longer show
                // Direct2D frames: make fresh windows for the D2D scenes.
                let leaving_d3d = shader_kind(c.scene).is_none() && screens.iter().any(|s| s.gsurf.is_some());
                if leaving_d3d {
                    teardown(&mut screens, host);
                }
                for s in &mut screens {
                    s.drawn = false;
                    // The layer size depends on the scene kind.
                    s.reset_layers();
                }
                // The windows stay: their old swap chains must be gone before
                // the next frame makes new ones, or the first display fails
                // and is left without a wallpaper.
                if let Some(g) = gpu.as_ref() {
                    g.flush();
                }
                // Keep only the graphics device the new scene draws with: each
                // one costs well over 100 MB in the driver.
                if c.scene.is_gpu() {
                    for s in &mut screens {
                        s.surface = None;
                    }
                    crate::win32::d2d::release_copy_device();
                } else {
                    gpu = None;
                    gpu_failed = false;
                }
            }
            cfg = Some(c);

            // (Re)attach when Explorer restarted or the monitors changed.
            let mons = dpi::all_monitors();
            let key: Vec<(i32, i32, i32, i32)> =
                mons.iter().map(|m| (m.left, m.top, m.right, m.bottom)).collect();
            // How the windows are presented depends on the GPU the displays are
            // wired to, and that changes when a display or a GPU comes or goes.
            let want_copied = gpu_pref::any_display_on_other_gpu();
            let host_ok = host.is_some_and(|h| unsafe { IsWindow(h.parent) }.as_bool());
            if !host_ok || key != monitors || want_copied != copied || screens.is_empty() {
                teardown(&mut screens, host);
                host = find_wallpaper_host();
                monitors = key;
                copied = want_copied;
                if let Some(h) = host {
                    screens = create_screens(h, &mons, copied);
                }
            }

            // Explorer can restack its desktop windows (wallpaper change, slideshow).
            if let Some(h) = host {
                fix_z_order(h, &screens);
            }

            // When to stop drawing
            let busy = fullscreen_busy();
            let battery = c.pause_on_battery && on_battery();
            paused_all = busy || battery;
            if !paused_all {
                let rects: Vec<RECT> = visible_window_rects();
                for s in &mut screens {
                    s.covered = monitor_covered(&s.mon, &rects);
                }
            }
        }

        let Some(c) = cfg.filter(|c| c.enabled) else {
            wait(250);
            continue;
        };
        let animate = force_animate || (!paused_all && screens.iter().any(|s| !s.covered));
        // A copied frame costs a full-screen copy on the CPU: 20 a second at most.
        let fps = if copied { c.fps.min(COPIED_MAX_FPS) } else { c.fps };
        let frame = Duration::from_secs_f64(1.0 / f64::from(fps));
        let since = now.saturating_duration_since(last_frame);
        let need_first = screens.iter().any(|s| !s.drawn);
        if (animate && since >= frame) || need_first {
            if animate {
                // Wrapped: the shader scenes repeat exactly every LOOP_SECONDS.
                anim_t = (anim_t + since.as_secs_f64().min(0.25)) % crate::win32::gpu_scene::LOOP_SECONDS;
            }
            last_frame = now;
            let mut reset_one = false;
            for s in &mut screens {
                if (animate && (force_animate || !s.covered)) || !s.drawn {
                    let Some(engine) = engine_slot.as_ref() else {
                        break;
                    };
                    if c.scene.is_gpu() && gpu.is_none() && !gpu_failed {
                        gpu = GpuRenderer::new();
                        gpu_failed = gpu.is_none();
                    }
                    let ok = render(engine, s, c.scene, &colors, anim_t as f32, &stars, &motes, gpu.as_mut());
                    if ok {
                        s.gpu_fails = 0;
                    } else if c.scene.is_gpu() {
                        // One display failing (a resize, a mode change) only
                        // rebuilds that display; a lost device, or a display
                        // that keeps failing, rebuilds everything.
                        s.gpu_fails = s.gpu_fails.saturating_add(1);
                        if s.gpu_fails >= 3 || gpu.as_ref().map_or(true, |g| g.is_lost()) {
                            device_lost = true;
                        } else {
                            let fails = s.gpu_fails;
                            s.reset_layers();
                            s.gpu_fails = fails;
                            reset_one = true;
                        }
                    }
                }
            }
            if reset_one && !device_lost {
                if let Some(g) = gpu.as_ref() {
                    g.flush();
                }
            }
            if device_lost {
                // Driver reset: drop the device and everything made on it; rebuilt next frame.
                device_lost = false;
                for s in &mut screens {
                    s.reset_layers();
                    s.gpu_fails = 0;
                }
                gpu = None;
            }
        }
        let pause = if animate {
            frame
                .saturating_sub(Instant::now().saturating_duration_since(last_frame))
                .clamp(Duration::from_micros(500), Duration::from_millis(100))
        } else {
            Duration::from_millis(250)
        };
        wait_for(timer, pause);
    }
    teardown(&mut screens, host);
    if let Some(t) = timer {
        unsafe {
            let _ = CloseHandle(t);
        }
    }
}

/// Sleep for `d` (or until a window message arrives) with sub-millisecond accuracy.
fn wait_for(timer: Option<HANDLE>, d: Duration) {
    let Some(t) = timer else {
        wait(d.as_millis().max(1) as u32);
        return;
    };
    unsafe {
        // Negative = relative, in 100 ns units.
        let due = -((d.as_nanos() / 100) as i64).max(1);
        if SetWaitableTimer(t, &due, 0, None, None, false).is_err() {
            wait(d.as_millis().max(1) as u32);
            return;
        }
        let _ = MsgWaitForMultipleObjects(Some(&[t]), false, INFINITE, QS_ALLINPUT);
    }
}

fn wait(ms: u32) {
    unsafe {
        let _ = MsgWaitForMultipleObjects(None, false, ms, QS_ALLINPUT);
    }
}

fn pump_messages() {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

// ---------------------------------------------------------------------------
// Windows: host, child windows, teardown
// ---------------------------------------------------------------------------

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn register_class() {
    unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else {
            return;
        };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: w!("IridioLiveWallpaper"),
            ..Default::default()
        };
        RegisterClassW(&wc);
    }
}

fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Where the wallpaper windows go.
#[derive(Clone, Copy)]
struct Host {
    /// Parent of the wallpaper windows.
    parent: HWND,
    /// Windows 11 24H2+ ("raised desktop"): Progman's icon view and WorkerW;
    /// the wallpaper must be a layered child placed between them.
    raised: Option<(HWND, HWND)>,
}

/// Explorer's window that sits under the desktop icons.
fn find_wallpaper_host() -> Option<Host> {
    unsafe {
        let progman = FindWindowW(w!("Progman"), PCWSTR::null()).ok()?;
        // Ask Explorer to create the WorkerW behind the icons.
        let mut res = 0usize;
        SendMessageTimeoutW(progman, 0x052C, WPARAM(0xD), LPARAM(1), SMTO_NORMAL, 1000, Some(&mut res));
        SendMessageTimeoutW(progman, 0x052C, WPARAM(0), LPARAM(0), SMTO_NORMAL, 1000, Some(&mut res));
        // Windows 11 24H2+: WorkerW is a child of Progman, below the icon view.
        if let Ok(wk) = FindWindowExW(progman, None, w!("WorkerW"), PCWSTR::null()) {
            if !wk.0.is_null() {
                let defview = FindWindowExW(progman, None, w!("SHELLDLL_DefView"), PCWSTR::null())
                    .unwrap_or_default();
                return Some(Host {
                    parent: progman,
                    raised: Some((defview, wk)),
                });
            }
        }
        // Older builds: the top-level WorkerW right after the one holding the icons.
        let mut found = HWND::default();
        unsafe extern "system" fn find_defview(h: HWND, lp: LPARAM) -> BOOL {
            let out = &mut *(lp.0 as *mut HWND);
            if let Ok(dv) = FindWindowExW(h, None, w!("SHELLDLL_DefView"), PCWSTR::null()) {
                if !dv.0.is_null() {
                    if let Ok(next) = FindWindowExW(None, h, w!("WorkerW"), PCWSTR::null()) {
                        *out = next;
                    }
                    return BOOL(0);
                }
            }
            BOOL(1)
        }
        let _ = EnumWindows(Some(find_defview), LPARAM(&mut found as *mut HWND as isize));
        (!found.0.is_null()).then_some(Host {
            parent: found,
            raised: None,
        })
    }
}

fn create_screens(host: Host, mons: &[MonitorRect], copied: bool) -> Vec<Screen> {
    let mut host_rc = RECT::default();
    unsafe {
        let _ = GetWindowRect(host.parent, &mut host_rc);
    }
    let ex = if host.raised.is_some() {
        WS_EX_NOACTIVATE | WS_EX_LAYERED
    } else {
        WS_EX_NOACTIVATE
    };
    let mut out = Vec::new();
    let Ok(hinst) = (unsafe { GetModuleHandleW(None) }) else {
        return out;
    };
    for m in mons {
        let (w, h) = (m.width(), m.height());
        let hwnd = unsafe {
            CreateWindowExW(
                ex,
                w!("IridioLiveWallpaper"),
                w!("Iridio Live Wallpaper"),
                WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
                m.left - host_rc.left,
                m.top - host_rc.top,
                w,
                h,
                host.parent,
                None,
                hinst,
                None,
            )
        };
        let Ok(hwnd) = hwnd else { continue };
        if host.raised.is_some() {
            unsafe {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            }
        }
        out.push(Screen {
                mon: *m,
                hwnd,
                w: w as u32,
                h: h as u32,
                surface: None,
                layer: None,
                prev: None,
                mix: None,
                key_t: f32::NAN,
                stars_layer: None,
                gsurf: None,
                gsurf_failed: false,
                gpu_fails: 0,
                key_older: 0,
                d2d_stale: false,
                software: copied,
                covered: false,
                drawn: false,
            });
    }
    fix_z_order(host, &out);
    out
}

/// Raised desktop: every wallpaper window sits just below the icons and above
/// Explorer's own wallpaper (WorkerW). Placing them one by one is not enough:
/// each "WorkerW below this window" call moves WorkerW above the windows placed
/// before, which hid the scene on every monitor but the last.
fn fix_z_order(host: Host, screens: &[Screen]) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindow, GW_CHILD, GW_HWNDNEXT, HWND_BOTTOM, HWND_TOP,
    };
    let Some((defview, workerw)) = host.raised else {
        return;
    };
    if screens.is_empty() {
        return;
    }
    unsafe {
        // Already right? Walk down from the icons: all our windows must come
        // before WorkerW.
        let mut seen = 0usize;
        let mut cur = GetWindow(host.parent, GW_CHILD).unwrap_or_default();
        let mut ok = false;
        let mut guard = 0;
        while !cur.0.is_null() && guard < 64 {
            guard += 1;
            if cur == workerw {
                ok = seen == screens.len();
                break;
            }
            if screens.iter().any(|s| s.hwnd == cur) {
                seen += 1;
            }
            cur = GetWindow(cur, GW_HWNDNEXT).unwrap_or_default();
        }
        if ok {
            return;
        }
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        for s in screens {
            if !defview.0.is_null() {
                let _ = SetWindowPos(s.hwnd, defview, 0, 0, 0, 0, flags);
            } else {
                let _ = SetWindowPos(s.hwnd, HWND_TOP, 0, 0, 0, 0, flags);
            }
        }
        let _ = SetWindowPos(workerw, HWND_BOTTOM, 0, 0, 0, 0, flags);
    }
}

fn teardown(screens: &mut Vec<Screen>, host: Option<Host>) {
    if screens.is_empty() {
        return;
    }
    for s in screens.drain(..) {
        drop(s.gsurf);
        drop(s.layer);
        drop(s.surface);
        unsafe {
            let _ = DestroyWindow(s.hwnd);
        }
    }
    // Let Explorer paint the normal wallpaper again.
    if let Some(h) = host {
        let target = h.raised.map(|(_, wk)| wk).unwrap_or(h.parent);
        unsafe {
            let _ = RedrawWindow(
                target,
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// When to pause
// ---------------------------------------------------------------------------

fn fullscreen_busy() -> bool {
    match unsafe { SHQueryUserNotificationState() } {
        Ok(s) => s == QUNS_BUSY || s == QUNS_RUNNING_D3D_FULL_SCREEN || s == QUNS_PRESENTATION_MODE,
        Err(_) => false,
    }
}

fn on_battery() -> bool {
    let mut st = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut st) }.is_ok() && st.ACLineStatus == 0
}

/// Rectangles of visible app windows (not ours, not the desktop / shell).
fn visible_window_rects() -> Vec<RECT> {
    struct Ctx {
        pid: u32,
        out: Vec<RECT>,
    }
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        let ctx = &mut *(lp.0 as *mut Ctx);
        if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid == ctx.pid {
            return BOOL(1);
        }
        let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        if ex & WS_EX_TOOLWINDOW.0 != 0 {
            return BOOL(1);
        }
        // A click-through layered overlay (screen dimmer, recorder frame,
        // game HUD) covers nothing the user is looking at.
        if ex & WS_EX_TRANSPARENT.0 != 0 && ex & WS_EX_LAYERED.0 != 0 {
            return BOOL(1);
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            h,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return BOOL(1);
        }
        let cls = class_of(h);
        if matches!(
            cls.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        ) {
            return BOOL(1);
        }
        let mut rc = RECT::default();
        if DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
        {
            let _ = GetWindowRect(h, &mut rc);
        }
        if rc.right - rc.left > 40 && rc.bottom - rc.top > 40 {
            ctx.out.push(rc);
        }
        BOOL(1)
    }
    let mut ctx = Ctx {
        pid: unsafe { GetCurrentProcessId() },
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.out
}

/// True when windows hide (almost) all of the monitor: checked on a 16x10 grid.
fn monitor_covered(m: &MonitorRect, rects: &[RECT]) -> bool {
    const GX: i32 = 16;
    const GY: i32 = 10;
    let mut hidden = 0;
    for gy in 0..GY {
        for gx in 0..GX {
            let px = m.left + (m.width() * (2 * gx + 1)) / (2 * GX);
            let py = m.top + (m.height() * (2 * gy + 1)) / (2 * GY);
            if rects
                .iter()
                .any(|r| px >= r.left && px < r.right && py >= r.top && py < r.bottom)
            {
                hidden += 1;
            }
        }
    }
    hidden * 100 >= GX * GY * 96
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

struct Colors {
    bg: Rgba,
    deep: Rgba,
    c: [Rgba; 3],
    neb: [Rgba; 2],
    light: bool,
}

impl Colors {
    /// Darkest tone, base, two accents and a highlight for the shaders.
    fn shader_colors(&self) -> [[f32; 4]; 5] {
        let v = |c: Rgba| [c.r, c.g, c.b, 1.0];
        let mix = |a: Rgba, b: Rgba, k: f32| Rgba {
            r: a.r + (b.r - a.r) * k,
            g: a.g + (b.g - a.g) * k,
            b: a.b + (b.b - a.b) * k,
            a: 1.0,
        };
        let white = Rgba { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
        if self.light {
            [
                v(mix(self.deep, self.c[0], 0.35)),
                v(self.deep),
                v(mix(self.c[0], white, 0.25)),
                v(mix(self.c[1], white, 0.35)),
                v(white),
            ]
        } else {
            [
                v(mix(self.bg, self.deep, 0.6)),
                v(mix(self.deep, self.c[0], 0.45)),
                v(self.c[0]),
                v(self.c[1]),
                v(mix(self.c[0], white, 0.65)),
            ]
        }
    }

    /// Shader slots: deep space, (unused), cool gas (accent), warm gas (its complement), hot core.
    fn nebula_colors(&self) -> [[f32; 4]; 5] {
        let v = |c: Rgba| [c.r, c.g, c.b, 1.0];
        [
            [0.008, 0.010, 0.022, 1.0],
            v(self.neb[0]),
            v(self.neb[0]),
            v(self.neb[1]),
            [1.0, 0.95, 0.92, 1.0],
        ]
    }

    fn from_accent(accent: (u32, u32, u32), light: bool) -> Self {
        let (h, s0, _) = rgb_to_hsl(
            accent.0 as f32 / 255.0,
            accent.1 as f32 / 255.0,
            accent.2 as f32 / 255.0,
        );
        // A grey accent (Obsidian) keeps the scene grey instead of tinting it.
        let grey = s0 < 0.15;
        let (sat, lum) = match (grey, light) {
            (true, true) => (0.06, 0.60),
            (true, false) => (0.06, 0.52),
            (false, true) => (0.70, 0.62),
            (false, false) => (0.72, 0.55),
        };
        let at = |dh: f32| hsl(h + dh, sat, lum);
        Self {
            bg: if light {
                Rgba::from_hex(0xEEF2F9)
            } else {
                Rgba::from_hex(0x05070D)
            },
            deep: if light {
                hsl(h, if grey { 0.05 } else { 0.55 }, 0.86)
            } else {
                hsl(h, if grey { 0.05 } else { 0.60 }, 0.13)
            },
            c: [at(0.0), at(48.0), at(-52.0)],
            // Accent gas and a warm complement, like emission and reflection nebulae.
            neb: if grey {
                [hsl(220.0, 0.08, 0.55), hsl(30.0, 0.10, 0.50)]
            } else {
                [hsl(h, 0.80, 0.50), {
                    // The complement, but never yellow-green (it reads as murky gas).
                    let c2 = (h + 165.0).rem_euclid(360.0);
                    let c2 = if (45.0..110.0).contains(&c2) { 18.0 } else { c2 };
                    hsl(c2, 0.78, 0.52)
                }]
            },
            light,
        }
    }
}

fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    if (max - min).abs() < 1e-5 {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0, s, l)
}

fn hsl(h: f32, s: f32, l: f32) -> Rgba {
    let h = h.rem_euclid(360.0) / 360.0;
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let f = |mut t: f32| {
        t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    Rgba {
        r: f(h + 1.0 / 3.0),
        g: f(h),
        b: f(h - 1.0 / 3.0),
        a: 1.0,
    }
}

struct Star {
    x: f32,
    y: f32,
    z: f32,
    tw: f32,
    ph: f32,
    /// Colour pick: blue-white, white or warm.
    hue: f32,
}

struct Mote {
    x: f32,
    y: f32,
    size: f32,
    speed: f32,
    ph: f32,
    color: usize,
}

struct Lcg(u32);
impl Lcg {
    fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 8) as f32 / (1u32 << 24) as f32
    }
}

fn make_stars(n: usize) -> Vec<Star> {
    let mut r = Lcg(0x5EED_1234);
    (0..n)
        .map(|_| Star {
            x: r.next(),
            y: r.next(),
            z: 0.25 + 0.75 * r.next() * r.next(),
            tw: 0.4 + 1.6 * r.next(),
            ph: r.next() * 6.283,
            hue: r.next(),
        })
        .collect()
}

fn make_motes(n: usize) -> Vec<Mote> {
    let mut r = Lcg(0xB0CE_0042);
    (0..n)
        .map(|i| Mote {
            x: r.next(),
            y: r.next() * 1.3,
            size: 0.03 + 0.08 * r.next(),
            speed: 0.004 + 0.010 * r.next(),
            ph: r.next() * 6.283,
            color: i % 3,
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn render(
    engine: &D2dEngine,
    s: &mut Screen,
    scene: LiveScene,
    col: &Colors,
    t: f32,
    stars: &[Star],
    motes: &[Mote],
    mut gpu: Option<&mut GpuRenderer>,
) -> bool {
    if let (Some(kind), Some(r)) = (shader_kind(scene), gpu.as_deref_mut()) {
        if let Some(ok) = render_gpu(s, kind, col, t, stars, r) {
            return ok;
        }
    }
    if s.surface.is_none() {
        let want = if s.software { Present::Copied } else { Present::Direct };
        s.surface = HwndD2dSurface::new_with(engine, s.hwnd, s.w, s.h, want).ok();
        s.d2d_stale = false;
    }
    // Out of the screen while drawing, so the layers can be borrowed beside it.
    let Some(mut surface) = s.surface.take() else {
        return false;
    };
    if s.d2d_stale {
        s.d2d_stale = false;
        let _ = surface.recreate(engine);
    }
    let mut gpu_ok = true;
    let mut sky_on_gpu = false;
    let (w, h) = (surface.width() as f32, surface.height() as f32);
    let div = if scene.is_gpu() && gpu.is_some() { GPU_LAYER_DIV } else { LAYER_DIV };
    if s.layer.is_none() {
        s.layer = surface
            .create_layer((w as u32 / div).max(1), (h as u32 / div).max(1))
            .ok();
    }
    if let Some(layer) = &s.layer {
        let (lw, lh) = (layer.width() as f32, layer.height() as f32);
        let shader = match scene {
            LiveScene::Silk => Some(GpuScene::Silk),
            LiveScene::Smoke => Some(GpuScene::Smoke),
            LiveScene::Pour => Some(GpuScene::Pour),
            LiveScene::Starfield => Some(GpuScene::Nebula),
            _ => None,
        };
        let mut drawn_on_gpu = false;
        if let (Some(kind), Some(r)) = (shader, gpu) {
            let params = |time: f32| Params {
                time,
                width: lw,
                height: lh,
                scene: kind as u32 as f32,
                colors: if kind == GpuScene::Nebula { col.nebula_colors() } else { col.shader_colors() },
                // Space stays dark in both themes.
                light: if col.light && kind != GpuScene::Nebula { 1.0 } else { 0.0 },
                _pad: [0.0; 3],
            };
            if s.prev.is_none() {
                s.prev = surface.create_layer(layer.width(), layer.height()).ok();
            }
            if s.mix.is_none() {
                s.mix = surface.create_layer(layer.width(), layer.height()).ok();
            }
            if let (Some(prev), Some(mix)) = (&s.prev, &s.mix) {
                // The scenes drift slowly, so the shader runs only KEY_FPS times a
                // second; every displayed frame blends the two nearest key frames.
                let step = 1.0 / KEY_FPS;
                let mut draw_key = |dst: &ScaledLayer, time: f32| -> bool {
                    let mut uploaded = false;
                    let ok = r.render(dst.width(), dst.height(), &params(time), |rows, pitch| {
                        uploaded = dst.upload(rows, pitch);
                    });
                    gpu_ok &= ok;
                    ok && uploaded
                };
                let mut ok = true;
                let fresh = s.key_t.is_nan() || t < s.key_t || t >= s.key_t + 2.0 * step;
                if fresh {
                    let k = (t / step).floor() * step;
                    ok = draw_key(prev, k) && draw_key(layer, k + step);
                    s.key_t = if ok { k } else { f32::NAN };
                } else if t >= s.key_t + step {
                    // The newer key becomes the older one; render the next.
                    let _ = prev.draw(engine, |c| layer.blit(c, 0.0, 0.0, lw, lh));
                    s.key_t += step;
                    ok = draw_key(layer, s.key_t + step);
                    if !ok {
                        s.key_t = f32::NAN;
                    }
                }
                if ok {
                    let a = ((t - s.key_t) / step).clamp(0.0, 1.0);
                    let _ = mix.draw(engine, |c| {
                        prev.blit(c, 0.0, 0.0, lw, lh);
                        layer.blit_alpha(c, 0.0, 0.0, lw, lh, a);
                    });
                    drawn_on_gpu = true;
                }
            }
            sky_on_gpu = drawn_on_gpu;
        }
        if !drawn_on_gpu {
            // D2D scenes, and the fallback for shader scenes without a GPU
            let _ = layer.draw(engine, |c| match scene {
                LiveScene::Waves => draw_waves(c, lw, lh, t, col),
                LiveScene::Starfield => draw_nebula(c, lw, lh, t, col),
                LiveScene::Bokeh => draw_bokeh(c, lw, lh, t, col, motes),
                _ => draw_aurora(c, lw, lh, t, col),
            });
        }
    }
    surface.begin_draw();
    {
        let c = surface.canvas(engine);
        let base = if sky_on_gpu { s.mix.as_ref() } else { s.layer.as_ref() };
        match base {
            Some(layer) => layer.blit(&c, 0.0, 0.0, w, h),
            None => c.fill_rect(0.0, 0.0, w, h, col.bg),
        }
        if scene == LiveScene::Starfield {
            if sky_on_gpu {
                // Faint stars: drawn once into a full-resolution layer.
                if s.stars_layer.is_none() {
                    s.stars_layer = surface.create_layer(w as u32, h as u32).ok();
                    if let Some(sl) = &s.stars_layer {
                        let _ = sl.draw(engine, |sc| {
                            sc.clear(Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.0 });
                            draw_stars(sc, w, h, 0.0, col, stars, s.mon.scale(), true, StarSet::Faint);
                        });
                    }
                }
                if let Some(sl) = &s.stars_layer {
                    sl.blit(&c, 0.0, 0.0, w, h);
                }
                draw_stars(&c, w, h, t, col, stars, s.mon.scale(), true, StarSet::Bright);
            } else {
                draw_stars(&c, w, h, t, col, stars, s.mon.scale(), false, StarSet::All);
            }
        }
    }
    match surface.end_draw() {
        Ok(()) => s.drawn = true,
        Err(e) if e.code() == D2DERR_RECREATE_TARGET => {
            s.reset_layers();
            let _ = surface.recreate(engine);
        }
        Err(_) => {}
    }
    s.surface = Some(surface);
    gpu_ok
}

fn shader_kind(scene: LiveScene) -> Option<GpuScene> {
    match scene {
        LiveScene::Silk => Some(GpuScene::Silk),
        LiveScene::Smoke => Some(GpuScene::Smoke),
        LiveScene::Pour => Some(GpuScene::Pour),
        LiveScene::Starfield => Some(GpuScene::Nebula),
        _ => None,
    }
}

/// Draw a shader scene with Direct3D only: key frames KEY_FPS times a second on
/// the GPU, one full-screen pass per displayed frame. `None` = no swap chain
/// for this window (use the D2D path); `Some(false)` = device lost.
fn render_gpu(
    s: &mut Screen,
    kind: GpuScene,
    col: &Colors,
    t: f32,
    stars: &[Star],
    r: &mut GpuRenderer,
) -> Option<bool> {
    let (w, h) = (s.w, s.h);
    if s.gsurf.is_none() {
        if s.gsurf_failed {
            return None;
        }
        let (kw, kh) = ((w / GPU_LAYER_DIV).max(1), (h / GPU_LAYER_DIV).max(1));
        s.gsurf = if s.software {
            // No swap chain on this window: same passes, copied to the window.
            r.create_copied_surface(s.hwnd, w, h, kw, kh)
        } else {
            r.create_surface(s.hwnd, w, h, kw, kh)
        };
        if s.gsurf.is_none() {
            s.gsurf_failed = true;
            return None;
        }
        s.key_t = f32::NAN;
    }
    let scale = s.mon.scale();
    let surf = s.gsurf.as_mut()?;
    if kind == GpuScene::Nebula && !surf.has_stars() {
        let (sw, sh) = surf.size();
        let baked = bake_stars(sw, sh, scale, stars);
        let _ = r.set_stars(surf, &baked);
    }
    let (kw, kh) = surf.key_size();
    let params = |time: f32| Params {
        time,
        width: kw as f32,
        height: kh as f32,
        scene: kind as u32 as f32,
        colors: if kind == GpuScene::Nebula { col.nebula_colors() } else { col.shader_colors() },
        light: if col.light && kind != GpuScene::Nebula { 1.0 } else { 0.0 },
        _pad: [0.0; 3],
    };
    let step = 1.0 / KEY_FPS;
    if s.key_t.is_nan() || t < s.key_t || t >= s.key_t + 2.0 * step {
        let k = (t / step).floor() * step;
        s.key_older = 0;
        r.render_key(surf, 0, &params(k));
        r.render_key(surf, 1, &params(k + step));
        s.key_t = k;
    } else if t >= s.key_t + step {
        // The newer key becomes the older one; the old slot gets the next key.
        let stale = s.key_older;
        s.key_older = 1 - stale;
        s.key_t += step;
        r.render_key(surf, stale, &params(s.key_t + step));
    }
    let blend = ((t - s.key_t) / step).clamp(0.0, 1.0);
    let ok = r.present(surf, s.key_older, blend, t);
    if ok {
        s.drawn = true;
    }
    Some(ok)
}

/// The star layer for the GPU path: premultiplied BGR, twinkle phase in alpha.
fn bake_stars(w: u32, h: u32, scale: f32, stars: &[Star]) -> Vec<u8> {
    let (wi, hi) = (w as i32, h as i32);
    let mut acc = vec![0f32; (w * h * 3) as usize];
    let mut phase = vec![0u8; (w * h) as usize];
    let mut splat = |x: i32, y: i32, rgb: [f32; 3], k: f32, ph: u8| {
        if x < 0 || y < 0 || x >= wi || y >= hi || k <= 0.002 {
            return;
        }
        let i = (y * wi + x) as usize;
        acc[i * 3] += rgb[2] * k;
        acc[i * 3 + 1] += rgb[1] * k;
        acc[i * 3 + 2] += rgb[0] * k;
        if k > 0.05 {
            phase[i] = ph;
        }
    };
    for (i, st) in stars.iter().enumerate() {
        let (cx, cy) = (st.x * w as f32, st.y * h as f32);
        let mag = st.z * st.z * st.z;
        let a = 0.35 + 0.65 * mag;
        let tint = if st.hue < 0.45 {
            [0.78, 0.88, 1.0]
        } else if st.hue < 0.85 {
            [1.0, 0.98, 0.95]
        } else {
            [1.0, 0.80, 0.62]
        };
        let ph = ((st.ph / std::f32::consts::TAU) * 255.0) as u8;
        let r = (0.45 + 1.6 * mag) * scale;
        let bright = i % 33 == 0;
        // Soft disc (and a wide halo for the bright ones).
        let reach = if bright { r * 6.0 } else { r + 1.5 };
        let (x0, x1) = ((cx - reach).floor() as i32, (cx + reach).ceil() as i32);
        let (y0, y1) = ((cy - reach).floor() as i32, (cy + reach).ceil() as i32);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                let core_r = if bright { r * 1.4 } else { r };
                let mut k = (core_r + 0.5 - d).clamp(0.0, 1.0) * a;
                if bright {
                    k = k.max(0.0) + 0.35 * a * (1.0 - d / reach).max(0.0).powi(2);
                }
                let col = if bright && d < core_r { [1.0, 1.0, 1.0] } else { tint };
                splat(x, y, col, k, ph);
            }
        }
        if bright {
            // Four diffraction spikes.
            let len = (9.0 + 16.0 * st.z) * scale;
            let half = 0.9 * scale;
            let n = len.ceil() as i32;
            for o in -n..=n {
                let fade = (1.0 - o.abs() as f32 / len).max(0.0);
                let k = 0.55 * a * fade * fade;
                for wv in -(half.ceil() as i32)..=(half.ceil() as i32) {
                    let kk = k * (1.0 - wv.abs() as f32 / (half + 1.0)).max(0.0);
                    splat(cx as i32 + o, cy as i32 + wv, tint, kk, ph);
                    if o != 0 {
                        splat(cx as i32 + wv, cy as i32 + o, tint, kk, ph);
                    }
                }
            }
        }
    }
    let mut out = vec![0u8; (w * h * 4) as usize];
    for i in 0..(w * h) as usize {
        out[i * 4] = (acc[i * 3].min(1.0) * 255.0) as u8;
        out[i * 4 + 1] = (acc[i * 3 + 1].min(1.0) * 255.0) as u8;
        out[i * 4 + 2] = (acc[i * 3 + 2].min(1.0) * 255.0) as u8;
        out[i * 4 + 3] = phase[i];
    }
    out
}

fn draw_aurora(c: &Canvas<'_>, w: f32, h: f32, t: f32, col: &Colors) {
    c.fill_rect(0.0, 0.0, w, h, col.bg);
    c.fill_radial_glow(w * 0.5, h * 1.05, w * 0.9, h * 0.7, col.deep, col.deep.with_alpha(0.0));
    let a = if col.light { 0.40 } else { 0.52 };
    for i in 0..5 {
        let fi = i as f32;
        let k = col.c[i % 3];
        let cx = w * (0.5 + 0.42 * (t * 0.021 * (1.0 + fi * 0.17) + fi * 1.9).sin());
        let cy = h * (0.38 + 0.22 * (t * 0.017 * (1.0 + fi * 0.23) + fi * 0.7).cos());
        let rx = w * (0.38 + 0.10 * (t * 0.013 + fi).sin());
        let ry = h * (0.30 + 0.08 * (t * 0.011 + fi * 2.1).cos());
        c.fill_radial_glow(cx, cy, rx, ry, k.with_alpha(a), k.with_alpha(0.0));
    }
}

fn draw_waves(c: &Canvas<'_>, w: f32, h: f32, t: f32, col: &Colors) {
    c.fill_rect(0.0, 0.0, w, h, col.bg);
    c.fill_radial_glow(w * 0.5, h * 0.05, w * 0.8, h * 0.6, col.deep, col.deep.with_alpha(0.0));
    let k1 = col.c[1];
    c.fill_radial_glow(
        w * (0.5 + 0.3 * (t * 0.02).sin()),
        h * 0.25,
        w * 0.45,
        h * 0.35,
        k1.with_alpha(0.22),
        k1.with_alpha(0.0),
    );
    const N: usize = 48;
    for i in 0..4 {
        let fi = i as f32;
        let base = h * (0.50 + 0.12 * fi);
        let amp = h * (0.045 + 0.015 * fi);
        let mut pts = Vec::with_capacity(N + 3);
        for j in 0..=N {
            let u = j as f32 / N as f32;
            let x = w * u;
            let y = base
                + amp
                    * (0.7 * (u * 6.283 * (1.1 + 0.3 * fi) + t * (0.10 + 0.04 * fi) + fi * 1.3).sin()
                        + 0.3 * (u * 6.283 * 2.3 - t * 0.08 * (1.0 + fi)).sin());
            pts.push((x, y));
        }
        pts.push((w, h));
        pts.push((0.0, h));
        let alpha = if col.light { 0.20 + 0.10 * fi } else { 0.26 + 0.12 * fi };
        c.fill_polygon(&pts, col.c[i % 3].with_alpha(alpha));
    }
}

fn draw_nebula(c: &Canvas<'_>, w: f32, h: f32, t: f32, col: &Colors) {
    let bg = if col.light { col.bg } else { Rgba::from_hex(0x03040A) };
    c.fill_rect(0.0, 0.0, w, h, bg);
    for i in 0..3 {
        let fi = i as f32;
        let k = col.c[i];
        let cx = w * (0.3 + 0.4 * fi / 2.0 + 0.08 * (t * 0.009 + fi * 2.0).sin());
        let cy = h * (0.45 + 0.2 * (t * 0.007 + fi * 1.4).cos());
        c.fill_radial_glow(
            cx,
            cy,
            w * 0.35,
            h * 0.32,
            k.with_alpha(if col.light { 0.22 } else { 0.20 }),
            k.with_alpha(0.0),
        );
    }
}

fn draw_stars(
    c: &Canvas<'_>,
    w: f32,
    h: f32,
    t: f32,
    col: &Colors,
    stars: &[Star],
    scale: f32,
    dark_sky: bool,
    set: StarSet,
) {
    for (i, s) in stars.iter().enumerate() {
        let bright = i % 33 == 0;
        match set {
            StarSet::Faint if bright => continue,
            StarSet::Bright if !bright => continue,
            _ => {}
        }
        // Over the nebula the stars stay put (the cached layer cannot move).
        let drift = if dark_sky { 0.0 } else { t * 0.0035 * s.z };
        let x = (s.x + drift).rem_euclid(1.0) * w;
        let y = s.y * h;
        let tw = 0.5 + 0.5 * (t * s.tw + s.ph).sin();
        if !dark_sky && col.light {
            let a = (0.30 + 0.70 * tw) * s.z;
            c.fill_circle(x, y, (0.55 + 1.35 * s.z) * scale, col.c[(s.ph as usize) % 3].with_alpha(a * 0.8));
            continue;
        }
        // Most stars are faint pin-pricks; a few are bright.
        let mag = s.z * s.z * s.z;
        let a = (0.35 + 0.65 * mag) * (0.75 + 0.25 * tw);
        let tint = if s.hue < 0.45 {
            Rgba { r: 0.78, g: 0.88, b: 1.0, a }
        } else if s.hue < 0.85 {
            Rgba { r: 1.0, g: 0.98, b: 0.95, a }
        } else {
            Rgba { r: 1.0, g: 0.80, b: 0.62, a }
        };
        let r = (0.45 + 1.6 * mag) * scale;
        // The ~3% brightest get a halo and four diffraction spikes.
        if bright {
            let len = (9.0 + 16.0 * s.z) * scale * (0.85 + 0.15 * tw);
            c.fill_radial_glow(x, y, r * 6.0, r * 6.0, tint.with_alpha(0.35 * a), tint.with_alpha(0.0));
            let spike = tint.with_alpha(0.55 * a);
            let thin = 0.9 * scale;
            c.draw_line(x - len, y, x + len, y, thin, spike);
            c.draw_line(x, y - len, x, y + len, thin, spike);
            c.fill_circle(x, y, r * 1.4, Rgba { r: 1.0, g: 1.0, b: 1.0, a });
        } else {
            c.fill_circle(x, y, r, tint);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StarSet {
    All,
    /// Everything but the bright, twinkling ones (cached).
    Faint,
    /// Only the bright ones with halo and spikes (drawn every frame).
    Bright,
}

fn draw_bokeh(c: &Canvas<'_>, w: f32, h: f32, t: f32, col: &Colors, motes: &[Mote]) {
    c.fill_rect(0.0, 0.0, w, h, col.bg);
    c.fill_radial_glow(w * 0.5, h * 1.0, w * 0.9, h * 0.8, col.deep, col.deep.with_alpha(0.0));
    for m in motes {
        let y = 1.15 - (m.y + t * m.speed).rem_euclid(1.3);
        let x = m.x + 0.03 * (t * 0.15 + m.ph).sin();
        let r = w * m.size;
        let k = col.c[m.color];
        let a = if col.light { 0.30 } else { 0.38 };
        c.fill_radial_glow(x * w, y * h, r, r, k.with_alpha(a), k.with_alpha(0.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsl_round_trip_and_grid_cover() {
        let (h, s, l) = rgb_to_hsl(0.231, 0.510, 0.965); // #3B82F6
        let c = hsl(h, s, l);
        assert!((c.r - 0.231).abs() < 0.01 && (c.g - 0.510).abs() < 0.01 && (c.b - 0.965).abs() < 0.01);
        let m = MonitorRect {
            left: 0,
            top: 0,
            right: 1600,
            bottom: 1000,
            ..dpi::primary_monitor()
        };
        let full = RECT { left: 0, top: 0, right: 1600, bottom: 960 };
        let half = RECT { left: 0, top: 0, right: 800, bottom: 1000 };
        assert!(!monitor_covered(&m, &[half]));
        assert!(monitor_covered(&m, &[full]), "a maximized window leaves only the taskbar strip");
        let other = RECT { left: 800, top: 0, right: 1600, bottom: 1000 };
        assert!(monitor_covered(&m, &[half, other]), "two snapped halves cover it");
    }
}
