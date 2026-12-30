//! Notes → Tasks: saved list and reminder times.

use std::fs;
use std::path::PathBuf;

use crate::config::AppConfig;
use crate::state::TasksState;

fn tasks_path() -> PathBuf {
    AppConfig::config_dir().join("tasks.json")
}

/// Load the saved task list. Empty under tests.
pub fn load_tasks() -> TasksState {
    if cfg!(test) {
        return TasksState::default();
    }
    fs::read_to_string(tasks_path())
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// Save the task list. No-op under tests.
pub fn save_tasks(tasks: &TasksState) {
    if cfg!(test) {
        return;
    }
    let _ = fs::create_dir_all(AppConfig::config_dir());
    if let Ok(json) = serde_json::to_string_pretty(tasks) {
        crate::services::disk_writer::write_later(tasks_path(), json);
    }
}

/// Reminder presets offered on a task: (menu label, minutes from now or a
/// fixed local time).
pub enum RemindPreset {
    InMinutes(i64),
    /// Today at this hour, or tomorrow if it already passed.
    At { hour: u32, minute: u32 },
    /// Tomorrow at this hour.
    TomorrowAt { hour: u32, minute: u32 },
}

pub fn preset_ms(preset: &RemindPreset, now: chrono::DateTime<chrono::Local>) -> i64 {
    use chrono::TimeZone;
    let at = |day: chrono::NaiveDate, h: u32, m: u32| {
        day.and_hms_opt(h, m, 0)
            .and_then(|nt| chrono::Local.from_local_datetime(&nt).earliest())
            .map(|t| t.timestamp_millis())
    };
    let today = now.date_naive();
    let tomorrow = today.succ_opt().unwrap_or(today);
    match *preset {
        RemindPreset::InMinutes(m) => now.timestamp_millis() + m * 60_000,
        RemindPreset::At { hour, minute } => {
            let t = at(today, hour, minute).unwrap_or(0);
            if t > now.timestamp_millis() {
                t
            } else {
                at(tomorrow, hour, minute).unwrap_or(t + 86_400_000)
            }
        }
        RemindPreset::TomorrowAt { hour, minute } => {
            at(tomorrow, hour, minute).unwrap_or(now.timestamp_millis() + 86_400_000)
        }
    }
}

/// "Today 20:00", "Tomorrow 09:00", "Fri 18:30".
pub fn when_label(at_ms: i64, now: chrono::DateTime<chrono::Local>) -> String {
    use chrono::TimeZone;
    let Some(t) = chrono::Local.timestamp_millis_opt(at_ms).single() else {
        return String::new();
    };
    let today = now.date_naive();
    if t.date_naive() == today {
        t.format("Today %H:%M").to_string()
    } else if Some(t.date_naive()) == today.succ_opt() {
        t.format("Tomorrow %H:%M").to_string()
    } else if Some(t.date_naive()) == today.pred_opt() {
        t.format("Yesterday %H:%M").to_string()
    } else {
        t.format("%a %d %b %H:%M").to_string()
    }
}
