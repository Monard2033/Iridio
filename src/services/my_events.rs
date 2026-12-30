//! Your own calendar events (made in the Island's Calendar tab): one-off or
//! repeating, with a reminder and an optional meeting link. Saved in
//! `%APPDATA%\Iridio\events.json` and merged into every calendar view.

use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use chrono::{DateTime, Datelike, Local, NaiveDate, TimeDelta, TimeZone, Weekday};
use serde::{Deserialize, Serialize};

use crate::config::AppConfig;
use crate::services::calendar::CalendarEvent;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Repeat {
    #[default]
    Never,
    Daily,
    Weekdays,
    Weekly,
    Monthly,
    Yearly,
}

impl Repeat {
    pub const ALL: [Repeat; 6] = [
        Repeat::Never,
        Repeat::Daily,
        Repeat::Weekdays,
        Repeat::Weekly,
        Repeat::Monthly,
        Repeat::Yearly,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Repeat::Never => "Never",
            Repeat::Daily => "Every day",
            Repeat::Weekdays => "Weekdays",
            Repeat::Weekly => "Every week",
            Repeat::Monthly => "Every month",
            Repeat::Yearly => "Every year",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MyEvent {
    pub id: u64,
    pub title: String,
    /// First (or only) day.
    #[serde(with = "ymd")]
    pub date: NaiveDate,
    /// Minute of day it starts; None = all day.
    pub start_min: Option<u16>,
    #[serde(default = "default_duration")]
    pub duration_min: u16,
    /// Minutes before the start to remind; None = no reminder.
    #[serde(default)]
    pub remind_min: Option<u16>,
    #[serde(default)]
    pub repeat: Repeat,
    /// Meeting link (Teams, Zoom, Meet, Discord, …) for the Join button.
    #[serde(default)]
    pub link: String,
}

/// NaiveDate as "YYYY-MM-DD" (chrono is built without its serde feature).
mod ymd {
    use chrono::NaiveDate;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(d: &NaiveDate, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&d.format("%Y-%m-%d").to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<NaiveDate, D::Error> {
        let s = String::deserialize(d)?;
        NaiveDate::parse_from_str(&s, "%Y-%m-%d").map_err(serde::de::Error::custom)
    }
}

fn default_duration() -> u16 {
    60
}

impl MyEvent {
    pub fn occurs_on(&self, d: NaiveDate) -> bool {
        if d < self.date {
            return false;
        }
        match self.repeat {
            Repeat::Never => d == self.date,
            Repeat::Daily => true,
            Repeat::Weekdays => !matches!(d.weekday(), Weekday::Sat | Weekday::Sun),
            Repeat::Weekly => (d - self.date).num_days() % 7 == 0,
            Repeat::Monthly => d.day() == self.date.day(),
            Repeat::Yearly => d.day() == self.date.day() && d.month() == self.date.month(),
        }
    }

    /// The occurrence on `d` as a CalendarEvent (link carried in `location`).
    pub fn on(&self, d: NaiveDate) -> Option<CalendarEvent> {
        let (start, end, all_day) = match self.start_min {
            None => {
                let s = local_at(d, 0)?;
                (s, s + TimeDelta::days(1), true)
            }
            Some(m) => {
                let s = local_at(d, m)?;
                (s, s + TimeDelta::minutes(i64::from(self.duration_min.max(5))), false)
            }
        };
        Some(CalendarEvent {
            title: self.title.clone(),
            start_local: start,
            end_local: end,
            all_day,
            location: self.link.clone(),
        })
    }
}

fn local_at(d: NaiveDate, minute_of_day: u16) -> Option<DateTime<Local>> {
    let m = u32::from(minute_of_day.min(24 * 60 - 1));
    d.and_hms_opt(m / 60, m % 60, 0)
        .and_then(|nt| Local.from_local_datetime(&nt).earliest())
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Store {
    events: Vec<MyEvent>,
    #[serde(default)]
    next_id: u64,
}

static STORE: OnceLock<Mutex<Store>> = OnceLock::new();

fn path() -> PathBuf {
    AppConfig::config_dir().join("events.json")
}

fn store() -> &'static Mutex<Store> {
    STORE.get_or_init(|| {
        let s = if cfg!(test) {
            Store::default()
        } else {
            fs::read_to_string(path())
                .ok()
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_default()
        };
        Mutex::new(s)
    })
}

fn save(s: &Store) {
    if cfg!(test) {
        return;
    }
    let _ = fs::create_dir_all(AppConfig::config_dir());
    if let Ok(json) = serde_json::to_string_pretty(s) {
        crate::services::disk_writer::write_later(path(), json);
    }
}

pub fn all() -> Vec<MyEvent> {
    store().lock().map(|s| s.events.clone()).unwrap_or_default()
}

pub fn get(id: u64) -> Option<MyEvent> {
    store().lock().ok()?.events.iter().find(|e| e.id == id).cloned()
}

/// Add (id 0) or replace an event; returns its id.
pub fn upsert(mut ev: MyEvent) -> u64 {
    let Ok(mut s) = store().lock() else {
        return 0;
    };
    if ev.id == 0 {
        s.next_id = s.next_id.max(s.events.iter().map(|e| e.id).max().unwrap_or(0)) + 1;
        ev.id = s.next_id;
        s.events.push(ev.clone());
    } else if let Some(slot) = s.events.iter_mut().find(|e| e.id == ev.id) {
        *slot = ev.clone();
    } else {
        s.events.push(ev.clone());
    }
    save(&s);
    ev.id
}

pub fn remove(id: u64) {
    if let Ok(mut s) = store().lock() {
        s.events.retain(|e| e.id != id);
        save(&s);
    }
}

/// Own events on `d`, with their ids, sorted by start.
pub fn for_day(d: NaiveDate) -> Vec<(u64, CalendarEvent)> {
    let mut v: Vec<(u64, CalendarEvent)> = all()
        .iter()
        .filter(|e| e.occurs_on(d))
        .filter_map(|e| e.on(d).map(|c| (e.id, c)))
        .collect();
    v.sort_by(|a, b| a.1.start_local.cmp(&b.1.start_local));
    v
}

/// Own event occurrences between two days (inclusive), for month views.
pub fn occurrences_between(from: NaiveDate, to: NaiveDate) -> Vec<CalendarEvent> {
    let evs = all();
    let mut out = Vec::new();
    let mut d = from;
    while d <= to {
        for e in &evs {
            if e.occurs_on(d) {
                if let Some(c) = e.on(d) {
                    out.push(c);
                }
            }
        }
        match d.succ_opt() {
            Some(n) => d = n,
            None => break,
        }
    }
    out
}

/// Meeting link in an event's text (own events keep it in `location`).
pub fn join_link(ev: &CalendarEvent) -> Option<String> {
    const HOSTS: [&str; 9] = [
        "teams.microsoft.com",
        "teams.live.com",
        "zoom.us",
        "meet.google.com",
        "discord.gg",
        "discord.com",
        "webex.com",
        "whereby.com",
        "meet.jit.si",
    ];
    for text in [ev.location.as_str(), ev.title.as_str()] {
        for word in text.split_whitespace() {
            let w = word.trim_matches(|c: char| c == '<' || c == '>' || c == '(' || c == ')' || c == '"');
            if !(w.starts_with("https://") || w.starts_with("http://")) {
                continue;
            }
            let lower = w.to_ascii_lowercase();
            if HOSTS.iter().any(|h| lower.contains(h)) || std::ptr::eq(text, ev.location.as_str()) {
                return Some(w.to_string());
            }
        }
    }
    None
}

/// A reminder that came due.
#[derive(Debug, Clone)]
pub struct DueReminder {
    pub title: String,
    pub start: DateTime<Local>,
    pub minutes_before: i64,
    pub link: Option<String>,
}

/// Reminders whose moment falls in `(prev, now]`: own events by their own
/// setting; Windows / .ics events with a meeting link 10 minutes before.
pub fn due_between(prev: DateTime<Local>, now: DateTime<Local>) -> Vec<DueReminder> {
    let mut out = Vec::new();
    if now <= prev {
        return out;
    }
    let today = now.date_naive();
    let days = [today, today.succ_opt().unwrap_or(today)];
    for e in all() {
        let Some(before) = e.remind_min else { continue };
        for d in days {
            if !e.occurs_on(d) {
                continue;
            }
            let Some(occ) = e.on(d) else { continue };
            let at = occ.start_local - TimeDelta::minutes(i64::from(before));
            if at > prev && at <= now {
                out.push(DueReminder {
                    title: occ.title.clone(),
                    start: occ.start_local,
                    minutes_before: i64::from(before),
                    link: join_link(&occ),
                });
            }
        }
    }
    for d in days {
        for occ in crate::services::calendar::events_for_day_external(d) {
            if occ.all_day {
                continue;
            }
            let Some(link) = join_link(&occ) else { continue };
            let at = occ.start_local - TimeDelta::minutes(10);
            if at > prev && at <= now && occ.start_local.date_naive() == d {
                out.push(DueReminder {
                    title: occ.title.clone(),
                    start: occ.start_local,
                    minutes_before: 10,
                    link: Some(link),
                });
            }
        }
    }
    out
}

/// Open a meeting link in the default browser / app.
pub fn open_link(url: &str) {
    crate::services::bluetooth::open_uri(url);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(date: NaiveDate, repeat: Repeat) -> MyEvent {
        MyEvent {
            id: 1,
            title: "Standup".into(),
            date,
            start_min: Some(10 * 60),
            duration_min: 30,
            remind_min: Some(10),
            repeat,
            link: String::new(),
        }
    }

    #[test]
    fn repeats_land_on_the_right_days() {
        let d = NaiveDate::from_ymd_opt(2026, 12, 29).unwrap(); // Tuesday
        let day = |n: u32| NaiveDate::from_ymd_opt(2027, 1, n).unwrap();
        assert!(ev(d, Repeat::Never).occurs_on(d));
        assert!(!ev(d, Repeat::Never).occurs_on(day(5)));
        assert!(!ev(d, Repeat::Daily).occurs_on(d.pred_opt().unwrap()));
        assert!(ev(d, Repeat::Weekly).occurs_on(day(5)));
        assert!(!ev(d, Repeat::Weekly).occurs_on(day(6)));
        assert!(!ev(d, Repeat::Weekdays).occurs_on(day(2))); // Saturday
        assert!(ev(d, Repeat::Weekdays).occurs_on(day(4))); // Monday
        assert!(ev(d, Repeat::Monthly).occurs_on(NaiveDate::from_ymd_opt(2027, 2, 28).unwrap()) == false);
        assert!(ev(d, Repeat::Monthly).occurs_on(NaiveDate::from_ymd_opt(2027, 3, 29).unwrap()));
        assert!(ev(d, Repeat::Yearly).occurs_on(NaiveDate::from_ymd_opt(2027, 12, 29).unwrap()));
        let occ = ev(d, Repeat::Never).on(d).unwrap();
        assert_eq!(occ.start_local.format("%H:%M").to_string(), "10:00");
        assert_eq!((occ.end_local - occ.start_local).num_minutes(), 30);
    }

    #[test]
    fn finds_meeting_links() {
        let mk = |title: &str, loc: &str| CalendarEvent {
            title: title.into(),
            start_local: Local::now(),
            end_local: Local::now(),
            all_day: false,
            location: loc.into(),
        };
        assert_eq!(
            join_link(&mk("Sync", "https://teams.microsoft.com/l/meetup-join/abc")),
            Some("https://teams.microsoft.com/l/meetup-join/abc".into())
        );
        assert_eq!(
            join_link(&mk("Call https://zoom.us/j/123 now", "")),
            Some("https://zoom.us/j/123".into())
        );
        assert_eq!(join_link(&mk("Read https://example.com", "")), None);
        assert_eq!(join_link(&mk("x", "https://example.com/room")), Some("https://example.com/room".into()));
    }
}
