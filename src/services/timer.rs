use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use chrono::Local;
use serde::{Deserialize, Serialize};

use crate::config::AppConfig;
use crate::services::{notifications, quick_tools, should_quit, tasks};
use crate::state::{Alarm, AppState, NoticeKind, PomodoroPhase, TimerMode};

#[link(name = "user32")]
extern "system" {
    fn MessageBeep(utype: u32) -> i32;
}

const MB_ICONASTERISK: u32 = 0x0000_0040;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct FocusStatsFile {
    date: String,
    sessions: u32,
    minutes: u32,
}

fn focus_stats_path() -> PathBuf {
    AppConfig::config_dir().join("focus_stats.json")
}

fn today_key() -> String {
    Local::now().format("%Y-%m-%d").to_string()
}

pub fn load_today_focus_stats() -> (u32, u32) {
    let today = today_key();
    if let Ok(raw) = fs::read_to_string(focus_stats_path()) {
        if let Ok(stats) = serde_json::from_str::<FocusStatsFile>(&raw) {
            if stats.date == today {
                return (stats.sessions, stats.minutes);
            }
        }
    }
    (0, 0)
}

fn save_today_focus_stats(sessions: u32, minutes: u32) {
    let dir = AppConfig::config_dir();
    let _ = fs::create_dir_all(&dir);
    let data = FocusStatsFile {
        date: today_key(),
        sessions,
        minutes,
    };
    if let Ok(json) = serde_json::to_string_pretty(&data) {
        crate::services::disk_writer::write_later(focus_stats_path(), json);
    }
}

fn alarms_path() -> PathBuf {
    AppConfig::config_dir().join("alarms.json")
}

/// Load saved manual alarms (soonest first). Empty under tests.
pub fn load_alarms() -> Vec<Alarm> {
    if cfg!(test) {
        return Vec::new();
    }
    let mut v: Vec<Alarm> = fs::read_to_string(alarms_path())
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    v.sort_by_key(|a| a.at_ms);
    v
}

/// Persist manual alarms so they survive a restart. No-op under tests.
pub fn save_alarms(alarms: &[Alarm]) {
    if cfg!(test) {
        return;
    }
    let _ = fs::create_dir_all(AppConfig::config_dir());
    if let Ok(json) = serde_json::to_string_pretty(alarms) {
        crate::services::disk_writer::write_later(alarms_path(), json);
    }
}

/// How long a fired alarm keeps its notice up and keeps chiming.
const ALARM_RING_SECS: u64 = 60;
/// Title prefix of a ringing alarm notice (used to stop the chime once dismissed).
const ALARM_NOTICE_PREFIX: &str = "Alarm";
/// Title prefix of a task reminder notice.
const TASK_NOTICE_PREFIX: &str = "Task";
/// Title prefix of a calendar reminder notice.
const EVENT_NOTICE_PREFIX: &str = "Event";

/// Play a subtle native Windows notification chime.
pub fn play_notification_beep() {
    unsafe {
        let _ = MessageBeep(MB_ICONASTERISK);
    }
}

/// Spawn the lightweight 1-second timer ticker, 20-20-20 eye-care tracker & notice expiration worker thread.
pub fn spawn(state: AppState) {
    let (sessions, minutes) = load_today_focus_stats();
    let alarms = load_alarms();
    let saved_tasks = tasks::load_tasks();
    if let Ok(mut s) = state.lock() {
        s.tasks = saved_tasks;
        s.focus_sessions_today = sessions;
        s.focus_minutes_today = minutes;
        s.timer.alarms = alarms;
    }
    let _ = thread::Builder::new()
        .name("nm-timer".into())
        .spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_loop(state);
            }));
        });
}

fn run_loop(state: AppState) {
    let mut last_sec_tick = Instant::now();
    let mut applied_keep_awake = false;
    let mut alarm_ring_until: Option<Instant> = None;
    // Calendar reminders fire for moments after this (never for ones missed while off).
    let mut last_event_check = Local::now();
    let mut alarm_ring_tick: u32 = 0;

    loop {
        if should_quit(&state) {
            if applied_keep_awake {
                quick_tools::apply_keep_awake(false);
            }
            break;
        }

        // Expire transient Island notices promptly (~250ms resolution)
        notifications::tick_notice_expiry(&state);

        // Keep execution state synchronized on this persistent worker thread
        let want_keep_awake = state.lock().map(|s| s.keep_awake_active).unwrap_or(false);
        if want_keep_awake != applied_keep_awake {
            quick_tools::apply_keep_awake(want_keep_awake);
            applied_keep_awake = want_keep_awake;
        }

        // 1-second timer + 20-20-20 eye-care tick
        let now = Instant::now();
        if now.duration_since(last_sec_tick) >= Duration::from_secs(1) {
            last_sec_tick = now;

            let mut persist_stats: Option<(u32, u32)> = None;
            let mut persist_alarms: Option<Vec<Alarm>> = None;
            let mut persist_tasks: Option<crate::state::TasksState> = None;
            let mut alarm_chime = false;
            let completed_msg = if let Ok(mut s) = state.lock() {
                let mut alert: Option<String> = None;

                if let Some((_, until)) = s.timer.alarm_flash {
                    if Instant::now() >= until {
                        s.timer.alarm_flash = None;
                        s.dirty_island = true;
                    }
                }
                // Keep the "rings in …" countdown in the Alarm editor fresh.
                if s.timer.mode == TimerMode::Alarm && Local::now().timestamp() % 30 == 0 {
                    s.dirty_island = true;
                }

                // Manual alarms: fire every alarm whose time has come.
                let now_local = Local::now();
                let now_ms = now_local.timestamp_millis();
                let due = s.timer.take_due_alarms(now_ms);
                if !due.is_empty() {
                    for a in &due {
                        let when = a.short_label(now_local);
                        let late_min = (now_ms - a.at_ms) / 60_000;
                        let body = if late_min >= 2 {
                            format!("Missed while Iridio was off ({when})")
                        } else if a.label.trim().is_empty() {
                            "Your alarm is ringing".to_string()
                        } else {
                            a.label.trim().to_string()
                        };
                        let title = format!("{ALARM_NOTICE_PREFIX} · {when}");
                        s.push_notification("Alarm", title.clone(), body.clone(), NoticeKind::Timer);
                        s.push_notice(title, body, None, NoticeKind::Timer);
                        if let Some(n) = s.active_notice.as_mut() {
                            n.expires_at = Instant::now() + Duration::from_secs(ALARM_RING_SECS);
                        }
                    }
                    s.dirty_island = true;
                    s.dirty_taskbar = true;
                    persist_alarms = Some(s.timer.alarms.clone());
                    alarm_ring_until = Some(Instant::now() + Duration::from_secs(ALARM_RING_SECS));
                    alarm_ring_tick = 0;
                }
                // Calendar event reminders (own events; meetings with a link).
                if (now_local - last_event_check).num_seconds() >= 5 {
                    let due_events =
                        crate::services::my_events::due_between(last_event_check, now_local);
                    last_event_check = now_local;
                    for e in &due_events {
                        let when = e.start.format("%H:%M").to_string();
                        let title = if e.minutes_before <= 0 {
                            format!("{EVENT_NOTICE_PREFIX} · now · {when}")
                        } else {
                            format!("{EVENT_NOTICE_PREFIX} · in {} min · {when}", e.minutes_before)
                        };
                        let body = if e.link.is_some() {
                            format!("{} — Join from Calendar", e.title)
                        } else {
                            e.title.clone()
                        };
                        s.push_notification("Calendar", title.clone(), body.clone(), NoticeKind::Calendar);
                        s.push_notice(title, body, None, NoticeKind::Calendar);
                        if let Some(n) = s.active_notice.as_mut() {
                            n.expires_at = Instant::now() + Duration::from_secs(ALARM_RING_SECS);
                        }
                    }
                    if !due_events.is_empty() {
                        s.dirty_island = true;
                        alarm_ring_until =
                            Some(Instant::now() + Duration::from_secs(ALARM_RING_SECS));
                        alarm_ring_tick = 0;
                    }
                }

                // Task reminders (Notes → Tasks): ring like an alarm.
                let due_tasks = s.tasks.take_due(now_ms);
                if !due_tasks.is_empty() {
                    for t in &due_tasks {
                        s.push_notification("Tasks", "Task due", t.text.clone(), NoticeKind::Task);
                        s.push_notice(
                            format!("{TASK_NOTICE_PREFIX} · due now"),
                            t.text.clone(),
                            None,
                            NoticeKind::Task,
                        );
                        if let Some(n) = s.active_notice.as_mut() {
                            n.expires_at = Instant::now() + Duration::from_secs(ALARM_RING_SECS);
                        }
                    }
                    s.dirty_island = true;
                    persist_tasks = Some(s.tasks.clone());
                    alarm_ring_until = Some(Instant::now() + Duration::from_secs(ALARM_RING_SECS));
                    alarm_ring_tick = 0;
                }
                if let Some(until) = alarm_ring_until {
                    let still_shown = s
                        .active_notice
                        .as_ref()
                        .map(|n| {
                            (n.kind == NoticeKind::Timer && n.title.starts_with(ALARM_NOTICE_PREFIX))
                                || (n.kind == NoticeKind::Task && n.title.starts_with(TASK_NOTICE_PREFIX))
                                || (n.kind == NoticeKind::Calendar
                                    && n.title.starts_with(EVENT_NOTICE_PREFIX))
                        })
                        .unwrap_or(false);
                    if Instant::now() >= until || !still_shown {
                        alarm_ring_until = None;
                    } else {
                        // Chime every 2 seconds while the alarm notice is up.
                        alarm_chime = alarm_ring_tick % 2 == 0;
                        alarm_ring_tick = alarm_ring_tick.wrapping_add(1);
                    }
                }

                if s.timer.running {
                    let was_pomodoro_focus = s.timer.mode == TimerMode::Pomodoro
                        && s.timer.pomodoro_phase == PomodoroPhase::Focus;
                    let focus_mins = (s.timer.total_sec / 60).max(1);
                    let msg = s.timer.tick_one_sec();
                    s.dirty_island = true;
                    s.dirty_taskbar = true;
                    if let Some(ref text) = msg {
                        if was_pomodoro_focus {
                            s.focus_sessions_today = s.focus_sessions_today.saturating_add(1);
                            s.focus_minutes_today =
                                s.focus_minutes_today.saturating_add(focus_mins);
                            persist_stats = Some((s.focus_sessions_today, s.focus_minutes_today));
                        }
                        s.push_notification(
                            "Timer",
                            "Timer Complete",
                            text.clone(),
                            NoticeKind::Timer,
                        );
                        s.push_notice("Timer Complete", text.clone(), None, NoticeKind::Timer);
                    }
                    alert = msg;
                }

                // 20-20-20 Eye-Care reminder (pauses during fullscreen games & DND)
                if s.config.eye_care_enabled && !s.all_islands_hidden_by_gaming && !s.dnd_active {
                    let interval_sec = s.config.eye_care_interval_min.max(5) * 60;
                    if s.eye_care_break_remaining_sec > 0 {
                        s.eye_care_break_remaining_sec =
                            s.eye_care_break_remaining_sec.saturating_sub(1);
                        if s.eye_care_break_remaining_sec == 0 {
                            s.eye_care_elapsed_sec = 0;
                            s.push_notice(
                                "Eye break done",
                                "Back to focus!",
                                None,
                                NoticeKind::Success,
                            );
                        }
                        s.dirty_island = true;
                    } else {
                        s.eye_care_elapsed_sec = s.eye_care_elapsed_sec.saturating_add(1);
                        if s.eye_care_elapsed_sec >= interval_sec {
                            s.eye_care_elapsed_sec = 0;
                            s.eye_care_break_remaining_sec = 20;
                            s.push_notice(
                                "Eye break · 20s",
                                "Look 20 ft away to rest your eyes",
                                Some(1.0),
                                NoticeKind::Timer,
                            );
                            if alert.is_none() {
                                alert = Some("Eye break".to_string());
                            }
                            s.dirty_island = true;
                        }
                    }
                } else if !s.config.eye_care_enabled
                    && (s.eye_care_elapsed_sec > 0 || s.eye_care_break_remaining_sec > 0)
                {
                    s.eye_care_elapsed_sec = 0;
                    s.eye_care_break_remaining_sec = 0;
                }

                alert
            } else {
                None
            };

            if let Some((sessions, minutes)) = persist_stats {
                save_today_focus_stats(sessions, minutes);
            }

            if let Some(alarms) = persist_alarms {
                save_alarms(&alarms);
            }
            if let Some(t) = persist_tasks {
                tasks::save_tasks(&t);
            }

            if completed_msg.is_some() || alarm_chime {
                play_notification_beep();
            }
        }

        thread::sleep(Duration::from_millis(250));
    }
}
