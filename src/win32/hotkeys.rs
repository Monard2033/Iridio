use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Mutex;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_NOREPEAT, MOD_SHIFT,
    VK_SPACE,
};

use crate::config::TaskbarPosition;

/// `Alt+Space` — Toggle Dynamic Island expanded/collapsed state.
pub const HOTKEY_TOGGLE_ISLAND: i32 = 1;
/// `Alt+Shift+T` — Cycle taskbar dock position (Top -> Detached -> Bottom -> Left -> Right).
pub const HOTKEY_CYCLE_TASKBAR: i32 = 2;
/// `Alt+Shift+S` — Open Settings window.
pub const HOTKEY_OPEN_SETTINGS: i32 = 3;
/// `Alt+Shift+C` — Activate screen Color Picker tool.
pub const HOTKEY_COLOR_PICKER: i32 = 4;
/// `Alt+Shift+X` — Activate Snip / Screenshot tool.
pub const HOTKEY_SNIP: i32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    ToggleIsland,
    CycleTaskbar,
    OpenSettings,
    ColorPicker,
    Snip,
}

impl HotkeyAction {
    /// Map a `WM_HOTKEY` `wparam` ID to a typed `HotkeyAction`.
    pub fn from_id(id: i32) -> Option<Self> {
        match id {
            HOTKEY_TOGGLE_ISLAND => Some(Self::ToggleIsland),
            HOTKEY_CYCLE_TASKBAR => Some(Self::CycleTaskbar),
            HOTKEY_OPEN_SETTINGS => Some(Self::OpenSettings),
            HOTKEY_COLOR_PICKER => Some(Self::ColorPicker),
            HOTKEY_SNIP => Some(Self::Snip),
            _ => None,
        }
    }
}

/// Cycle taskbar position in the canonical shortcut order:
/// `Top -> Detached -> Bottom -> Left -> Right -> Top`.
pub fn cycle_taskbar_position(pos: TaskbarPosition) -> TaskbarPosition {
    match pos {
        TaskbarPosition::Top => TaskbarPosition::Detached,
        TaskbarPosition::Detached => TaskbarPosition::Bottom,
        TaskbarPosition::Bottom => TaskbarPosition::Left,
        TaskbarPosition::Left => TaskbarPosition::Right,
        TaskbarPosition::Right => TaskbarPosition::Top,
    }
}

struct HotkeySpec {
    id: i32,
    modifiers: HOT_KEY_MODIFIERS,
    vk: u32,
}

const HOTKEY_SPECS: &[HotkeySpec] = &[
    HotkeySpec {
        id: HOTKEY_TOGGLE_ISLAND,
        modifiers: HOT_KEY_MODIFIERS(MOD_ALT.0 | MOD_NOREPEAT.0),
        vk: VK_SPACE.0 as u32,
    },
    HotkeySpec {
        id: HOTKEY_CYCLE_TASKBAR,
        modifiers: HOT_KEY_MODIFIERS(MOD_ALT.0 | MOD_SHIFT.0 | MOD_NOREPEAT.0),
        vk: b'T' as u32,
    },
    HotkeySpec {
        id: HOTKEY_OPEN_SETTINGS,
        modifiers: HOT_KEY_MODIFIERS(MOD_ALT.0 | MOD_SHIFT.0 | MOD_NOREPEAT.0),
        vk: b'S' as u32,
    },
    HotkeySpec {
        id: HOTKEY_COLOR_PICKER,
        modifiers: HOT_KEY_MODIFIERS(MOD_ALT.0 | MOD_SHIFT.0 | MOD_NOREPEAT.0),
        vk: b'C' as u32,
    },
    HotkeySpec {
        id: HOTKEY_SNIP,
        modifiers: HOT_KEY_MODIFIERS(MOD_ALT.0 | MOD_SHIFT.0 | MOD_NOREPEAT.0),
        vk: b'X' as u32,
    },
];

/// RAII guard that registers Iridio's global hotkeys on `hwnd` and automatically
/// unregisters all successfully registered hotkeys on drop.
pub struct HotkeyGuard {
    hwnd: HWND,
    registered_ids: Vec<i32>,
}

impl HotkeyGuard {
    /// Register all Iridio global hotkeys on the given window.
    /// Individual failures (e.g. conflict with another app) are skipped gracefully.
    pub fn register(hwnd: HWND) -> Self {
        let mut registered_ids = Vec::with_capacity(HOTKEY_SPECS.len());
        if !hwnd.0.is_null() {
            unsafe {
                for spec in HOTKEY_SPECS {
                    if RegisterHotKey(hwnd, spec.id, spec.modifiers, spec.vk).is_ok() {
                        registered_ids.push(spec.id);
                    }
                }
            }
        }
        Self {
            hwnd,
            registered_ids,
        }
    }

    /// Return the slice of hotkey IDs that were successfully registered.
    pub fn registered_ids(&self) -> &[i32] {
        &self.registered_ids
    }

    /// Explicitly unregister all hotkeys held by this guard.
    pub fn unregister_all(&mut self) {
        if self.hwnd.0.is_null() {
            self.registered_ids.clear();
            return;
        }
        unsafe {
            for &id in &self.registered_ids {
                let _ = UnregisterHotKey(self.hwnd, id);
            }
        }
        self.registered_ids.clear();
    }
}

impl Drop for HotkeyGuard {
    fn drop(&mut self) {
        self.unregister_all();
    }
}

/// Register all Iridio global hotkeys directly without an RAII guard.
pub fn register_hotkeys(hwnd: HWND) -> Vec<i32> {
    let mut ids = Vec::with_capacity(HOTKEY_SPECS.len());
    if hwnd.0.is_null() {
        return ids;
    }
    unsafe {
        for spec in HOTKEY_SPECS {
            if RegisterHotKey(hwnd, spec.id, spec.modifiers, spec.vk).is_ok() {
                ids.push(spec.id);
            }
        }
    }
    ids
}

/// Unregister all Iridio global hotkeys from `hwnd`.
pub fn unregister_hotkeys(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        for spec in HOTKEY_SPECS {
            let _ = UnregisterHotKey(hwnd, spec.id);
        }
    }
}

// --- Sound-output keys (set in Controls → Sound) ---

/// `WM_HOTKEY` ids from here up are sound-output keys: id - base = index in
/// `AppConfig::output_hotkeys`.
pub const HOTKEY_OUTPUT_BASE: i32 = 100;

static HOST: AtomicIsize = AtomicIsize::new(0);
/// Per configured key: did Windows accept it (false = another app holds it).
static OUTPUT_KEYS: Mutex<Vec<bool>> = Mutex::new(Vec::new());

/// The window that receives `WM_HOTKEY` (call once, on its own thread).
pub fn set_host(hwnd: HWND) {
    HOST.store(hwnd.0 as isize, Ordering::Relaxed);
}

/// Replace the registered sound-output keys with `keys` (`(mods, vk)` each).
/// Must run on the host window's thread.
pub fn apply_output_hotkeys(keys: &[(u32, u32)]) {
    let hwnd = HWND(HOST.load(Ordering::Relaxed) as *mut core::ffi::c_void);
    if hwnd.0.is_null() {
        return;
    }
    let Ok(mut held) = OUTPUT_KEYS.lock() else {
        return;
    };
    unsafe {
        for i in 0..held.len() {
            let _ = UnregisterHotKey(hwnd, HOTKEY_OUTPUT_BASE + i as i32);
        }
        held.clear();
        for (i, &(mods, vk)) in keys.iter().enumerate() {
            let ok = vk != 0
                && RegisterHotKey(
                    hwnd,
                    HOTKEY_OUTPUT_BASE + i as i32,
                    HOT_KEY_MODIFIERS((mods & 0xF) | MOD_NOREPEAT.0),
                    vk,
                )
                .is_ok();
            held.push(ok);
        }
    }
}

/// Whether the `i`-th sound-output key is registered.
pub fn output_hotkey_ok(i: usize) -> bool {
    OUTPUT_KEYS.lock().ok().and_then(|h| h.get(i).copied()).unwrap_or(false)
}

/// "Ctrl+Alt+F8" style name of a key.
pub fn hotkey_label(mods: u32, vk: u32) -> String {
    let mut s = String::new();
    for (bit, name) in [(2, "Ctrl+"), (1, "Alt+"), (4, "Shift+"), (8, "Win+")] {
        if mods & bit != 0 {
            s.push_str(name);
        }
    }
    let key = match vk {
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x30..=0x39 | 0x41..=0x5A => ((vk as u8) as char).to_string(),
        0x60..=0x69 => format!("Num{}", vk - 0x60),
        0x20 => "Space".into(),
        0x21 => "PgUp".into(),
        0x22 => "PgDn".into(),
        0x23 => "End".into(),
        0x24 => "Home".into(),
        0x25 => "Left".into(),
        0x26 => "Up".into(),
        0x27 => "Right".into(),
        0x28 => "Down".into(),
        0x2D => "Ins".into(),
        0x13 => "Pause".into(),
        0x91 => "ScrLk".into(),
        0x6A => "Num*".into(),
        0x6B => "Num+".into(),
        0x6D => "Num-".into(),
        0x6F => "Num/".into(),
        other => format!("Key{other:02X}"),
    };
    s.push_str(&key);
    s
}

#[cfg(test)]
mod output_key_tests {
    use super::hotkey_label;

    #[test]
    fn labels() {
        assert_eq!(hotkey_label(0, 0x77), "F8");
        assert_eq!(hotkey_label(3, 0x79), "Ctrl+Alt+F10");
        assert_eq!(hotkey_label(4, 0x41), "Shift+A");
    }
}
