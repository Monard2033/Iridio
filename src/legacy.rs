//! One-time move from the app's previous name to Iridio.
//!
//! This is the only place that knows the old names: the old data folder,
//! autostart entries, the AI-agent hook markers, the single-instance quit
//! event and the old saved value of the cutout shape. Everything else in the
//! code uses Iridio only.

use std::fs;
use std::path::{Path, PathBuf};

const OLD_DATA_DIR: &str = "NotchMonard";
const OLD_QUIT_EVENT: &str = "Local\\NotchMonardQuitEvent";
const OLD_RUN_VALUES: &[&str] = &["Win11Notch", "NotchMonard"];
const OLD_STARTUP_TASK: &str = "Win11Notch";
/// Saved values of `IslandShape::Cutout` before the rename (the two shape settings).
const OLD_CUTOUT_VALUES: &[(&str, &str)] = &[
    ("\"shape\": \"Notch\"", "\"shape\": \"Cutout\""),
    ("\"taskbar_style\": \"Notch\"", "\"taskbar_style\": \"Cutout\""),
];
/// Old hook texts written into AI agents' config files, and their new form.
const OLD_HOOK_TEXT: &[(&str, &str)] = &[
    ("X-NotchMonard", "X-Iridio"),
    ("# BEGIN NotchMonard Hook", "# BEGIN Iridio Hook"),
    ("# END NotchMonard Hook", "# END Iridio Hook"),
    ("notchmonard_webhook", "iridio_webhook"),
];

/// Run before the configuration is loaded.
pub fn migrate_data() {
    stop_old_instance();
    let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) else {
        return;
    };
    let old = appdata.join(OLD_DATA_DIR);
    let new = crate::config::AppConfig::config_dir();
    // The old folder is deleted once moved, so it only exists before the move.
    // Its files win over anything already in the new folder (defaults written by
    // a test run, a cache file).
    if old.is_dir() {
        let moved = !new.exists() && fs::rename(&old, &new).is_ok();
        // Only drop the old folder once everything is safely copied.
        if !moved && merge_dir(&old, &new).is_ok() {
            let _ = fs::remove_dir_all(&old);
        }
        rewrite_agent_hooks();
    }
    let cfg = new.join("config.json");
    if let Ok(text) = fs::read_to_string(&cfg) {
        if OLD_CUTOUT_VALUES.iter().any(|(old, _)| text.contains(old)) {
            let mut out = text;
            for (old, new) in OLD_CUTOUT_VALUES {
                out = out.replace(old, new);
            }
            let _ = fs::write(&cfg, out);
        }
    }
}

/// Run once the app is up: moves "start with Windows" to the new name.
pub fn migrate_autostart() {
    let had_old = remove_old_run_values() | remove_old_startup_task();
    if had_old {
        let _ = crate::services::quick_tools::set_run_at_startup(true);
    }
}

/// An instance still running under the old name would replace the taskbar
/// too: ask it to quit, like `--quit` does.
fn stop_old_instance() {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};
    unsafe {
        if let Ok(ev) = OpenEventW(EVENT_MODIFY_STATE, false, &HSTRING::from(OLD_QUIT_EVENT)) {
            let _ = SetEvent(ev);
            let _ = CloseHandle(ev);
            std::thread::sleep(std::time::Duration::from_millis(1500));
        }
    }
}

/// Copy `from` into `to`; the old files win, since they are the user's data.
fn merge_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            merge_dir(&entry.path(), &dest)?;
        } else {
            fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

/// Hooks connected under the old name keep working and are recognised as Iridio's.
fn rewrite_agent_hooks() {
    for path in crate::services::ai_agents::agent_config_files() {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if !OLD_HOOK_TEXT.iter().any(|(old, _)| text.contains(old)) {
            continue;
        }
        let mut backup = path.clone().into_os_string();
        backup.push(".iridio-backup");
        if fs::copy(&path, PathBuf::from(backup)).is_err() {
            continue;
        }
        let mut out = text;
        for (old, new) in OLD_HOOK_TEXT {
            out = out.replace(old, new);
        }
        let _ = fs::write(&path, out);
    }
}

fn remove_old_run_values() -> bool {
    use windows::core::HSTRING;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE,
    };
    let mut found = false;
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            windows::core::w!(r"Software\Microsoft\Windows\CurrentVersion\Run"),
            0,
            KEY_SET_VALUE,
            &mut key,
        )
        .is_ok()
        {
            for name in OLD_RUN_VALUES {
                if RegDeleteValueW(key, &HSTRING::from(*name)).is_ok() {
                    found = true;
                }
            }
            let _ = RegCloseKey(key);
        }
    }
    found
}

fn remove_old_startup_task() -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let exists = std::process::Command::new("schtasks.exe")
        .args(["/Query", "/TN", OLD_STARTUP_TASK])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if exists {
        let _ = std::process::Command::new("schtasks.exe")
            .args(["/Delete", "/TN", OLD_STARTUP_TASK, "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    exists
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "changes the APPDATA variable of the test process"]
    fn old_folder_wins_over_defaults_in_the_new_one() {
        let root = std::env::temp_dir().join(format!("iridio_migrate_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let old = root.join(OLD_DATA_DIR);
        let new = root.join("Iridio");
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(&new).unwrap();
        fs::write(old.join("config.json"), "{\"shape\": \"Notch\", \"mine\": 1}").unwrap();
        fs::write(old.join("tasks.json"), "[1]").unwrap();
        fs::write(new.join("config.json"), "{\"defaults\": true}").unwrap();
        fs::write(new.join("fx_rates.json"), "{}").unwrap();
        std::env::set_var("APPDATA", &root);
        migrate_data();
        assert!(!old.exists());
        let cfg = fs::read_to_string(new.join("config.json")).unwrap();
        assert!(cfg.contains("\"mine\": 1") && cfg.contains("\"Cutout\""), "{cfg}");
        assert_eq!(fs::read_to_string(new.join("tasks.json")).unwrap(), "[1]");
        assert!(new.join("fx_rates.json").exists());
        let _ = fs::remove_dir_all(&root);
    }
}
