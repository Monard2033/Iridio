//! Live notification-area icons.
//!
//! `Shell_NotifyIcon` finds the tray with `FindWindow("Shell_TrayWnd")` and
//! sends it a `WM_COPYDATA`. Iridio keeps a hidden window of that class at the
//! top of the z-order, reads each icon on the way, and forwards every message
//! unchanged to Explorer's real taskbar, so the native tray keeps working.
//! That gives us the icon an app draws right now (a battery level, an unread
//! count) instead of the static icon in its exe.
//!
//! Iridio's own code must reach the real taskbar through
//! [`native_tray_window`], never `FindWindow("Shell_TrayWnd")`.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::core::{w, GUID, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DispatchMessageW,
    FindWindowExW, FindWindowW, GetMessageW, GetPropW, RemovePropW, SetPropW, GetWindowRect, GetWindowThreadProcessId,
    InSendMessageEx, KillTimer, PostMessageW, RegisterClassExW, RegisterWindowMessageW,
    SendMessageTimeoutW, SetTimer, SetWindowPos, TranslateMessage, HICON, HWND_BROADCAST,
    HWND_TOPMOST, ISMEX_SEND, MSG, MSGFLT_ALLOW, SMTO_ABORTIFHUNG, SWP_NOACTIVATE,
    SWP_NOOWNERZORDER, WM_COMMAND, WM_COPYDATA, WM_TIMER, WM_USER, WNDCLASSEXW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

const TRAY_SIGNATURE: u32 = 0x3475_3423;
const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIF_ICON: u32 = 0x02;
const NIF_TIP: u32 = 0x04;
const NIF_GUID: u32 = 0x20;
/// Re-check the z-order and copy the real taskbar's rect this often.
const KEEP_TIMER: usize = 1;
const KEEP_MS: u32 = 1000;
/// How long a forwarded message may take in Explorer.
const FORWARD_TIMEOUT_MS: u32 = 4000;
/// Private message that closes the host (outside the forwarded range).
const WM_HOST_QUIT: u32 = 0x8000 + 0x51;

/// `NOTIFYICONDATAW` as `Shell_NotifyIcon` packs it (32-bit handles).
#[repr(C)]
struct NotifyData32 {
    cb_size: u32,
    hwnd: u32,
    uid: u32,
    flags: u32,
    callback_message: u32,
    hicon: u32,
    tip: [u16; 128],
    state: u32,
    state_mask: u32,
    info: [u16; 256],
    timeout_or_version: u32,
    info_title: [u16; 64],
    info_flags: u32,
    guid: GUID,
    balloon_icon: u32,
}

#[repr(C)]
struct TrayData {
    signature: u32,
    message: u32,
    nid: NotifyData32,
}

/// One tray icon as it looks right now.
#[derive(Clone)]
pub struct LiveTrayIcon {
    pub pid: u32,
    pub tip: String,
    pub icon_rgba: Option<(u32, u32, Vec<u8>)>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Key {
    Id(u32, u32),
    Guid(u128),
}

fn store() -> &'static Mutex<HashMap<Key, LiveTrayIcon>> {
    static S: OnceLock<Mutex<HashMap<Key, LiveTrayIcon>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

static SERIAL: AtomicU64 = AtomicU64::new(0);
static HOST: AtomicIsize = AtomicIsize::new(0);

/// Apps that crash or exit without `NIM_DELETE` would leave their icon here
/// for good, and a new process with the same id would get it.
fn prune_dead_icons() {
    let Ok(mut s) = store().lock() else {
        return;
    };
    let before = s.len();
    s.retain(|key, icon| unsafe {
        match key {
            Key::Id(h, _) => {
                let w = HWND(*h as usize as *mut c_void);
                let mut pid = 0u32;
                windows::Win32::UI::WindowsAndMessaging::IsWindow(w).as_bool()
                    && GetWindowThreadProcessId(w, Some(&mut pid)) != 0
                    && pid == icon.pid
            }
            Key::Guid(_) => {
                use windows::Win32::System::Threading::{
                    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
                };
                match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, icon.pid) {
                    Ok(p) => {
                        let _ = windows::Win32::Foundation::CloseHandle(p);
                        true
                    }
                    // Access denied means it exists (elevated app).
                    Err(e) => e.code() == windows::Win32::Foundation::E_ACCESSDENIED,
                }
            }
        }
    });
    if s.len() != before {
        SERIAL.fetch_add(1, Ordering::Relaxed);
    }
}

/// Changes whenever a tray icon is added, changed or removed.
pub fn serial() -> u64 {
    SERIAL.load(Ordering::Relaxed)
}

/// Live icon of process `pid`, if it has one in the notification area.
pub fn icon_for_pid(pid: u32) -> Option<LiveTrayIcon> {
    if pid == 0 {
        return None;
    }
    let s = store().lock().ok()?;
    s.values()
        .find(|i| i.pid == pid && i.icon_rgba.is_some())
        .cloned()
}

/// What process `pid` shows when its notification-area icon is hovered (its
/// status line, such as a battery level), if it has set one.
pub fn tip_for_pid(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let s = store().lock().ok()?;
    s.values()
        .filter(|i| i.pid == pid)
        .map(|i| i.tip.trim())
        .find(|t| !t.is_empty())
        .map(str::to_string)
}

/// Window property that marks a host window (readable from any process).
const HOST_PROP: PCWSTR = w!("IridioTrayHost");

/// Explorer's real `Shell_TrayWnd`, skipping any Iridio host window.
pub fn native_tray_window() -> windows::core::Result<HWND> {
    let mut prev = HWND::default();
    loop {
        let h = unsafe { FindWindowExW(HWND::default(), prev, w!("Shell_TrayWnd"), PCWSTR::null()) }?;
        if h.0.is_null() {
            return Err(windows::core::Error::from_win32());
        }
        if unsafe { GetPropW(h, HOST_PROP) }.0.is_null() {
            return Ok(h);
        }
        prev = h;
    }
}

unsafe fn wide_to_string(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// Record what an `NIM_*` message says about an icon.
unsafe fn record(data: &TrayData) {
    let nid = &data.nid;
    let hwnd = HWND(nid.hwnd as i32 as isize as *mut c_void);
    let key = if nid.flags & NIF_GUID != 0 {
        Key::Guid(nid.guid.to_u128())
    } else {
        Key::Id(nid.hwnd, nid.uid)
    };
    match data.message {
        NIM_DELETE => {
            if let Ok(mut s) = store().lock() {
                if s.remove(&key).is_some() {
                    SERIAL.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        NIM_ADD | NIM_MODIFY => {
            // Read the bitmap now: the app may destroy this HICON right after.
            let icon = if nid.flags & NIF_ICON != 0 && nid.hicon != 0 {
                let h = HICON(nid.hicon as i32 as isize as *mut c_void);
                Some(crate::win32::taskbar_ctrl::hicon_to_rgba32(h))
            } else {
                None
            };
            let tip = (nid.flags & NIF_TIP != 0).then(|| wide_to_string(&nid.tip));
            let mut pid = 0u32;
            if !hwnd.0.is_null() {
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
            }
            if let Ok(mut s) = store().lock() {
                let e = s.entry(key).or_insert(LiveTrayIcon {
                    pid,
                    tip: String::new(),
                    icon_rgba: None,
                });
                if pid != 0 {
                    e.pid = pid;
                }
                if let Some(i) = icon {
                    e.icon_rgba = i;
                }
                if let Some(t) = tip {
                    e.tip = t;
                }
                SERIAL.fetch_add(1, Ordering::Relaxed);
            }
        }
        _ => {}
    }
}

/// Stay the first `Shell_TrayWnd` in z-order, with the real taskbar's rect
/// (apps that read the taskbar position from this window see the right one).
unsafe fn keep_on_top(host: HWND) {
    let mut rc = RECT::default();
    if let Ok(real) = native_tray_window() {
        let _ = GetWindowRect(real, &mut rc);
    }
    let first = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).unwrap_or_default();
    let mut flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER;
    if first == host {
        // Already found first: only keep the rect in step.
        flags |= windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER;
    }
    let _ = SetWindowPos(
        host,
        HWND_TOPMOST,
        rc.left,
        rc.top,
        (rc.right - rc.left).max(1),
        (rc.bottom - rc.top).max(1),
        flags,
    );
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_TIMER && wp.0 == KEEP_TIMER {
        keep_on_top(hwnd);
        prune_dead_icons();
        return LRESULT(0);
    }
    if msg == WM_HOST_QUIT {
        let _ = RemovePropW(hwnd, HOST_PROP);
        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
        return LRESULT(0);
    }
    if msg == windows::Win32::UI::WindowsAndMessaging::WM_DESTROY {
        windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
        return LRESULT(0);
    }
    if msg == windows::Win32::UI::WindowsAndMessaging::WM_CLOSE {
        // Only `stop` may remove the host.
        return LRESULT(0);
    }
    if msg == WM_COPYDATA {
        let cds = lp.0 as *const COPYDATASTRUCT;
        if !cds.is_null() {
            let c = &*cds;
            // Older apps send a shorter record: copy what came into a zeroed
            // full-size one so every field read stays inside the buffer.
            let full = std::mem::size_of::<TrayData>();
            let min = 8 + 24 + 256; // header .. end of szTip
            if c.dwData == 1 && !c.lpData.is_null() && c.cbData as usize >= min {
                let mut data: TrayData = std::mem::zeroed();
                let n = (c.cbData as usize).min(full);
                std::ptr::copy_nonoverlapping(
                    c.lpData as *const u8,
                    &mut data as *mut TrayData as *mut u8,
                    n,
                );
                if (c.cbData as usize) < 8 + 952 {
                    data.nid.flags &= !NIF_GUID;
                }
                if data.signature == TRAY_SIGNATURE {
                    record(&data);
                }
            }
        }
    }
    // Everything meant for the taskbar goes on to Explorer, unchanged.
    let forward = msg == WM_COPYDATA || msg == WM_COMMAND || (WM_USER..0x8000).contains(&msg);
    if forward {
        let Ok(real) = native_tray_window() else {
            return LRESULT(0);
        };
        let sent = InSendMessageEx(None) & ISMEX_SEND != 0;
        if msg == WM_COPYDATA || sent {
            let mut result = 0usize;
            let ok = SendMessageTimeoutW(
                real,
                msg,
                wp,
                lp,
                SMTO_ABORTIFHUNG,
                FORWARD_TIMEOUT_MS,
                Some(&mut result),
            );
            return LRESULT(if ok.0 != 0 { result as isize } else { 0 });
        }
        let _ = PostMessageW(real, msg, wp, lp);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// Start the host on its own thread (so a busy UI never delays an app's
/// `Shell_NotifyIcon`), then ask every app to add its icons again.
pub fn start() {
    if HOST.load(Ordering::SeqCst) != 0 {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("iridio-tray-host".into())
        .spawn(|| unsafe {
            let Ok(hinst) = GetModuleHandleW(None) else {
                return;
            };
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                lpszClassName: w!("Shell_TrayWnd"),
                ..Default::default()
            };
            if RegisterClassExW(&wc) == 0 {
                return;
            }
            let Ok(host) = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                w!("Shell_TrayWnd"),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                hinst,
                None,
            ) else {
                return;
            };
            // Elevated apps must still reach the tray through us.
            let _ = ChangeWindowMessageFilterEx(host, WM_COPYDATA, MSGFLT_ALLOW, None);
            let _ = SetPropW(host, HOST_PROP, HANDLE(1 as *mut c_void));
            HOST.store(host.0 as isize, Ordering::SeqCst);
            keep_on_top(host);
            SetTimer(host, KEEP_TIMER, KEEP_MS, None);
            // Apps add their icons again on TaskbarCreated (what they do after
            // an Explorer restart); Explorer ignores the duplicates.
            let created = RegisterWindowMessageW(w!("TaskbarCreated"));
            if created != 0 {
                let _ = PostMessageW(HWND_BROADCAST, created, WPARAM(0), LPARAM(0));
            }
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
            let _ = KillTimer(host, KEEP_TIMER);
        });
}

/// Remove the host so `Shell_NotifyIcon` goes straight to Explorer again.
pub fn stop() {
    let h = HOST.swap(0, Ordering::SeqCst);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(HWND(h as *mut c_void), WM_HOST_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}
