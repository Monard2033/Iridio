use std::time::{Duration, Instant};

use crate::state::AppState;

pub mod ai_agents;
pub mod audio;
pub mod audio_output;
pub mod bluetooth;
pub mod brightness;
pub mod calendar;
pub mod clipboard;
pub mod clipboard_smart;
pub mod currency;
pub mod disk_writer;
pub mod downloads;
pub mod files_shelf;
pub mod git_context;
pub mod input_lang;
pub mod lyrics;
pub mod media;
pub mod my_events;
pub mod network;
pub mod notifications;
pub mod ocr;
pub mod pet;
pub mod privacy;
pub mod quick_tools;
pub mod scratchpad;
pub mod snippets;
pub mod system_monitor;
pub mod tasks;
pub mod timer;
pub mod virtual_desktop;
pub mod vpn;
pub mod window_snap;
pub mod wpn_activate;

/// Check whether the application has signaled shutdown.
#[inline]
pub(crate) fn should_quit(state: &AppState) -> bool {
    state.lock().map(|s| s.request_quit).unwrap_or(true)
}

fn quit_signal() -> &'static (std::sync::Mutex<bool>, std::sync::Condvar) {
    static Q: std::sync::OnceLock<(std::sync::Mutex<bool>, std::sync::Condvar)> = std::sync::OnceLock::new();
    Q.get_or_init(|| (std::sync::Mutex::new(false), std::sync::Condvar::new()))
}

/// Wake every sleeping worker: the app is quitting. Called by the main loop
/// as soon as it sees `request_quit`.
pub(crate) fn signal_quit() {
    let (lock, cv) = quit_signal();
    if let Ok(mut q) = lock.lock() {
        *q = true;
    }
    cv.notify_all();
}

/// Sleep for `total`, ending early when the app quits. Returns `true` if
/// shutdown was requested. The thread sleeps on the quit signal instead of
/// waking every 150 ms to look (a dozen services did that, ~50 wake-ups a
/// second); a 1 s check of `request_quit` stays as a safety net.
pub(crate) fn sleep_interruptible(state: &AppState, total: Duration) -> bool {
    let deadline = Instant::now() + total;
    let (lock, cv) = quit_signal();
    loop {
        if should_quit(state) {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let slice = (deadline - now).min(Duration::from_millis(1000));
        let Ok(guard) = lock.lock() else {
            std::thread::sleep(slice.min(Duration::from_millis(150)));
            continue;
        };
        if *guard {
            return true;
        }
        match cv.wait_timeout(guard, slice) {
            Ok((g, _)) if *g => return true,
            _ => {}
        }
    }
}

/// RAII guard for COM initialization on background worker threads.
pub(crate) struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    pub fn init_mta() -> Self {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self {
            initialized: hr.is_ok(),
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

/// Spawn all lightweight background service worker threads.
/// Each thread sleeps efficiently (<0.5% idle CPU) and exits cleanly when `request_quit` is true.
pub fn spawn_all(state: AppState) {
    // Load persisted scratchpad notes into state before workers start
    let loaded_pad = scratchpad::load_scratchpad();
    let initial_keep_awake = if let Ok(mut s) = state.lock() {
        s.scratchpad = loaded_pad;
        s.keep_awake_active
    } else {
        false
    };

    if initial_keep_awake {
        quick_tools::apply_keep_awake(true);
    }

    media::spawn(state.clone());
    lyrics::spawn(state.clone());
    audio::spawn(state.clone());
    bluetooth::spawn(state.clone());
    brightness::spawn(state.clone());
    system_monitor::spawn(state.clone());
    clipboard::spawn(state.clone());
    files_shelf::spawn_send_to_phone(state.clone());
    timer::spawn(state.clone());
    downloads::spawn(state.clone());
    notifications::spawn(state.clone());
    vpn::spawn(state.clone());
    network::spawn(state.clone());
    privacy::spawn(state.clone());
    input_lang::spawn(state.clone());
    calendar::spawn(state.clone());
    crate::ui::wallpaper::spawn(state.clone());
    crate::ui::menu::set_state(state.clone());
    ai_agents::spawn(state);
}
