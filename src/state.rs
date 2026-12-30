use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Local;

use crate::config::AppConfig;
use crate::theme::Rgba;

pub type AppState = Arc<Mutex<SharedState>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IslandTab {
    Music,
    Controls,
    Bluetooth,
    Notifications,
    Files,
    Clipboard,
    Timer,
    Calendar,
    System,
    Scratchpad,
    Agents,
    Mixer,
    Downloads,
    Tools,
}

impl IslandTab {
    pub const ALL: &'static [IslandTab] = &[
        IslandTab::Music,
        IslandTab::Controls,
        IslandTab::Bluetooth,
        IslandTab::Notifications,
        IslandTab::Files,
        IslandTab::Clipboard,
        IslandTab::Timer,
        IslandTab::Calendar,
        IslandTab::System,
        IslandTab::Scratchpad,
        IslandTab::Agents,
        IslandTab::Mixer,
        IslandTab::Downloads,
        IslandTab::Tools,
    ];

    pub fn label(self) -> &'static str {
        match self {
            IslandTab::Music => "Music",
            IslandTab::Controls => "Controls",
            IslandTab::Bluetooth => "Bluetooth",
            IslandTab::Notifications => "Alerts",
            IslandTab::Files => "Files",
            IslandTab::Clipboard => "Clip",
            IslandTab::Timer => "Timer",
            IslandTab::Calendar => "Calendar",
            IslandTab::System => "System",
            IslandTab::Scratchpad => "Notes",
            IslandTab::Agents => "Agents",
            IslandTab::Mixer => "Mixer",
            IslandTab::Downloads => "Downloads",
            IslandTab::Tools => "Tools",
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&t| t == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Self {
        let idx = Self::ALL.iter().position(|&t| t == self).unwrap_or(0);
        Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// What kind of thing a paired Bluetooth device is (picks its icon).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BtKind {
    Headphones,
    Speaker,
    Watch,
    Controller,
    Keyboard,
    Mouse,
    Phone,
    Computer,
    Other,
}

impl BtKind {
    pub fn label(self) -> &'static str {
        match self {
            BtKind::Headphones => "Headphones",
            BtKind::Speaker => "Speaker",
            BtKind::Watch => "Watch",
            BtKind::Controller => "Controller",
            BtKind::Keyboard => "Keyboard",
            BtKind::Mouse => "Mouse",
            BtKind::Phone => "Phone",
            BtKind::Computer => "Computer",
            BtKind::Other => "Device",
        }
    }
}

/// One paired Bluetooth device (classic and LE entries of the same name merged).
#[derive(Debug, Clone, PartialEq)]
pub struct BtDevice {
    pub name: String,
    pub kind: BtKind,
    pub connected: bool,
    /// Last battery level Windows reported (only meaningful while connected).
    pub battery: Option<u8>,
    /// Has an audio endpoint, so it can be connected / disconnected from here.
    pub audio: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BluetoothState {
    /// None until the radio was read, or when the PC has no Bluetooth.
    pub radio_on: Option<bool>,
    pub devices: Vec<BtDevice>,
    /// Device name being connected / disconnected right now.
    pub busy: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MediaCommand {
    PlayPause,
    Next,
    Prev,
    Stop,
    Seek(f64),
}

#[derive(Debug, Clone, Default)]
pub struct LyricsState {
    pub current_track_key: String,
    pub lines: Vec<(f64, String)>,
    pub plain_text: Option<String>,
    pub current_line: String,
    pub loading: bool,
}

#[derive(Debug, Clone, Default)]
pub struct MediaState {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub is_playing: bool,
    pub position_sec: f64,
    pub duration_sec: f64,
    pub has_session: bool,
    pub source_app: String,
    pub thumbnail_rgba: Option<(u32, u32, Vec<u8>)>,
    pub visualizer_bars: [f32; 12],
    pub lyrics: LyricsState,
    pub pending_commands: VecDeque<MediaCommand>,
}

impl MediaState {
    pub fn push_command(&mut self, cmd: MediaCommand) {
        self.pending_commands.push_back(cmd);
    }

    pub fn progress_ratio(&self) -> f32 {
        if self.duration_sec > 0.1 {
            (self.position_sec / self.duration_sec).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppAudioSession {
    pub id: String,
    pub pid: u32,
    pub name: String,
    pub volume: f32,
    pub muted: bool,
    pub peak: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AudioCommand {
    SetMasterVolume(f32),
    ToggleMasterMute,
    SetMasterMute(bool),
    ToggleMicMute,
    SetSessionVolume(u32, f32),
    ToggleSessionMute(u32),
}

#[derive(Debug, Clone)]
pub struct AudioState {
    pub master_volume: f32,
    pub master_muted: bool,
    pub mic_muted: bool,
    pub master_peak: f32,
    pub sessions: Vec<AppAudioSession>,
    pub pending_commands: VecDeque<AudioCommand>,
}

impl Default for AudioState {
    fn default() -> Self {
        Self {
            master_volume: 0.5,
            master_muted: false,
            mic_muted: false,
            master_peak: 0.0,
            sessions: Vec::new(),
            pending_commands: VecDeque::new(),
        }
    }
}

impl AudioState {
    pub fn push_command(&mut self, cmd: AudioCommand) {
        self.pending_commands.push_back(cmd);
    }
}

#[derive(Debug, Clone)]
pub struct ProcessEntry {
    pub pid: u32,
    pub name: String,
    pub cpu_percent: f32,
    pub memory_mb: f32,
}

#[derive(Debug, Clone)]
pub struct PortEntry {
    pub protocol: String,
    pub local_addr: String,
    pub port: u16,
    pub pid: u32,
    pub process_name: String,
    pub state: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetworkKind {
    #[default]
    Disconnected,
    Wifi,
    Ethernet,
    Cellular,
    Other,
}

/// Active network connection shown in the taskbar right zone.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetworkStatus {
    pub kind: NetworkKind,
    /// Wi-Fi SSID, or the adapter's friendly name for wired / other links.
    pub name: String,
    /// Wi-Fi signal quality 0..=100 (0 for wired).
    pub signal: u8,
    /// `true` when Windows reports Internet connectivity (not just a local link).
    pub internet: bool,
    /// Local IPv4 address of the active adapter, if any.
    pub ipv4: String,
}

/// Keyboard layout of the window the user is typing into.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InputLang {
    /// Short code shown in the bar ("ENG").
    pub code: String,
    /// Localized language name ("English (United States)").
    pub name: String,
}

/// Apps currently using the camera / microphone (privacy indicator dots).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrivacyState {
    pub camera_apps: Vec<String>,
    pub mic_apps: Vec<String>,
    /// A call app (Telegram, Viber, Teams, Skype...) holding the microphone.
    pub call: Option<CallInfo>,
}

/// Live call, inferred from a known call app using the microphone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallInfo {
    /// Display name ("Telegram").
    pub app: String,
    /// Executable path of a desktop app (empty for Store apps).
    pub exe_path: String,
    /// Capturing process (0 if unknown).
    pub pid: u32,
    /// The call's own window (0 if not found).
    pub window: isize,
    /// Contact / meeting name from the call window's title (may be empty).
    pub peer: String,
    /// Unix ms when the app took the microphone (call start).
    pub started_unix_ms: i64,
    /// The same app also has the camera: video call.
    pub video: bool,
}

impl CallInfo {
    /// "Telegram · Victor" (or "Telegram · Call" without a peer name).
    pub fn label(&self) -> String {
        let kind = if self.video { "Video call" } else { "Call" };
        if self.peer.is_empty() {
            format!("{} · {kind}", self.app)
        } else {
            format!("{} · {}", self.app, self.peer)
        }
    }

    /// Elapsed call time as `m:ss` or `h:mm:ss`.
    pub fn elapsed_label(&self, now_unix_ms: i64) -> String {
        let secs = ((now_unix_ms - self.started_unix_ms).max(0) / 1000) as u64;
        let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
        if h > 0 {
            format!("{h}:{m:02}:{s:02}")
        } else {
            format!("{m}:{s:02}")
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VpnEntry {
    pub name: String,
    pub connected: bool,
    pub busy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorBrightnessEntry {
    /// Stable Windows GDI display device name (e.g. `\\.\DISPLAY1`).
    pub device_name: String,
    /// 1-based physical display index sorted left-to-right (`1`, `2`, `3`).
    pub display_index: u8,
    /// True for internal laptop panel (WMI), false for external monitor (DDC/CI).
    pub is_internal: bool,
    /// True if this is the Windows primary display.
    pub is_primary: bool,
    /// Current brightness percentage (`0..=100`).
    pub percent: u32,
}

#[derive(Debug, Clone, Default)]
pub struct SystemStats {
    pub cpu_percent: f32,
    pub ram_used_gb: f32,
    pub ram_total_gb: f32,
    pub ram_percent: f32,
    pub gpu_percent: f32,
    pub net_down_kbps: f32,
    pub net_up_kbps: f32,
    pub disk_percent: f32,
    pub battery_percent: f32,
    pub battery_charging: bool,
    pub has_battery: bool,
    pub cpu_history: Vec<f32>,
    pub top_processes: Vec<ProcessEntry>,
    pub open_ports: Vec<PortEntry>,
    pub fps_estimate: f32,
    pub brightness_percent: Option<u32>,
    pub monitor_brightness: Vec<MonitorBrightnessEntry>,
    pub power_plan: Option<u8>,
}

#[derive(Debug, Clone)]
pub struct ClipboardItem {
    pub id: u64,
    pub text: String,
    pub preview: String,
    pub timestamp: String,
    pub updated_epoch_sec: i64,
    pub pinned: bool,
    pub color_hex: Option<String>,
    pub is_file_list: bool,
    pub image_thumb_rgba: Option<(u32, u32, Vec<u8>)>,
    pub image_png: Option<Vec<u8>>,
    pub image_dims: Option<(u32, u32)>,
}

#[derive(Debug, Clone)]
pub struct ShelfFile {
    pub path: String,
    pub name: String,
    pub size_bytes: u64,
    pub is_dir: bool,
}

#[derive(Debug, Clone)]
pub struct DownloadItem {
    pub path: String,
    pub name: String,
    pub size_bytes: u64,
    pub modified_label: String,
    pub modified_epoch_sec: i64,
    pub in_progress: bool,
    /// Measured growth rate of an in-progress download (bytes/s, 0 = unknown).
    pub speed_bps: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    Info,
    Success,
    Warning,
    Volume,
    Brightness,
    Media,
    Agent,
    Notification,
    Timer,
    Clipboard,
    Obs,
    Power,
    /// A Bluetooth device connected / disconnected.
    Bluetooth,
    /// A task reminder (Notes → Tasks).
    Task,
    /// A calendar event reminder.
    Calendar,
}

#[derive(Debug, Clone, Default)]
pub struct NotificationActivation {
    pub aumid: Option<String>,
    pub launch_args: Option<String>,
    pub activation_type: Option<String>,
    pub activator_clsid: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NotificationItem {
    pub id: u64,
    pub app: String,
    pub title: String,
    pub body: String,
    pub timestamp: String,
    pub kind: NoticeKind,
    pub accent_color: Option<Rgba>,
    pub activation: Option<NotificationActivation>,
}

#[derive(Debug, Clone)]
pub struct ActiveNotice {
    pub title: String,
    pub subtitle: String,
    pub value: Option<f32>,
    pub kind: NoticeKind,
    pub accent_color: Option<Rgba>,
    pub app_name: Option<String>,
    pub activation: Option<NotificationActivation>,
    pub expires_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerMode {
    Countdown,
    Pomodoro,
    Stopwatch,
    /// Manual wall-clock alarms ("ring at 20:00").
    Alarm,
}

/// One manual alarm, stored as an absolute local wall-clock instant.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Alarm {
    pub at_ms: i64,
    #[serde(default)]
    pub label: String,
}

impl Alarm {
    /// "20:00", or "Tue 20:00" when it is not today.
    pub fn short_label(&self, now: chrono::DateTime<Local>) -> String {
        use chrono::TimeZone;
        match Local.timestamp_millis_opt(self.at_ms).single() {
            Some(t) if t.date_naive() == now.date_naive() => t.format("%H:%M").to_string(),
            Some(t) if t.date_naive() == now.date_naive().succ_opt().unwrap_or(now.date_naive()) => {
                t.format("Tmrw %H:%M").to_string()
            }
            Some(t) => t.format("%a %H:%M").to_string(),
            None => "--:--".to_string(),
        }
    }
}

/// Next local instant (ms) with the given minute-of-day, strictly after `now`.
pub fn next_alarm_occurrence_ms(now: chrono::DateTime<Local>, minute_of_day: u16) -> i64 {
    let m = u32::from(minute_of_day % (24 * 60));
    let today = now.date_naive();
    for day in [today, today.succ_opt().unwrap_or(today)] {
        if let Some(t) = day
            .and_hms_opt(m / 60, m % 60, 0)
            .and_then(|nt| nt.and_local_timezone(Local).earliest())
        {
            if t > now {
                return t.timestamp_millis();
            }
        }
    }
    now.timestamp_millis() + 24 * 3600 * 1000
}

/// "in 4h 12m" / "in 7m" / "now".
pub fn alarm_eta_label(ms_left: i64) -> String {
    let mins = (ms_left.max(0) + 59_999) / 60_000;
    if mins <= 0 {
        "now".to_string()
    } else if mins < 60 {
        format!("in {mins}m")
    } else {
        format!("in {}h {:02}m", mins / 60, mins % 60)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PomodoroPhase {
    Focus,
    ShortBreak,
    LongBreak,
}

impl PomodoroPhase {
    pub fn label(self) -> &'static str {
        match self {
            PomodoroPhase::Focus => "Focus",
            PomodoroPhase::ShortBreak => "Short Break",
            PomodoroPhase::LongBreak => "Long Break",
        }
    }
}

#[derive(Debug, Clone)]
pub struct TimerState {
    pub mode: TimerMode,
    pub running: bool,
    pub remaining_sec: u32,
    pub total_sec: u32,
    pub elapsed_sec: u32,
    pub pomodoro_phase: PomodoroPhase,
    pub pomodoro_completed: u32,
    /// Pending manual alarms, soonest first.
    pub alarms: Vec<Alarm>,
    /// Alarm-mode editor value: minute of day (0..1440). None until first opened.
    pub alarm_draft_min: Option<u16>,
    /// Just-scheduled alarm (`at_ms`) and when to stop highlighting it.
    pub alarm_flash: Option<(i64, Instant)>,
}

impl Default for TimerState {
    fn default() -> Self {
        Self {
            mode: TimerMode::Pomodoro,
            running: false,
            remaining_sec: 25 * 60,
            total_sec: 25 * 60,
            elapsed_sec: 0,
            pomodoro_phase: PomodoroPhase::Focus,
            pomodoro_completed: 0,
            alarms: Vec::new(),
            alarm_draft_min: None,
            alarm_flash: None,
        }
    }
}

impl TimerState {
    pub fn toggle_running(&mut self) {
        self.running = !self.running;
    }

    pub fn set_mode(&mut self, mode: TimerMode) {
        self.mode = mode;
        self.running = false;
        self.elapsed_sec = 0;
        match mode {
            TimerMode::Countdown => {
                self.total_sec = 5 * 60;
                self.remaining_sec = 5 * 60;
            }
            TimerMode::Pomodoro => {
                self.pomodoro_phase = PomodoroPhase::Focus;
                self.total_sec = 25 * 60;
                self.remaining_sec = 25 * 60;
            }
            TimerMode::Stopwatch => {
                self.total_sec = 0;
                self.remaining_sec = 0;
            }
            TimerMode::Alarm => {
                self.total_sec = 0;
                self.remaining_sec = 0;
                if self.alarm_draft_min.is_none() {
                    use chrono::Timelike;
                    let now = Local::now();
                    // One hour from now, rounded up to the next 5 minutes.
                    let mins = now.hour() * 60 + now.minute() + 60;
                    let rounded = mins.div_ceil(5) * 5;
                    self.alarm_draft_min = Some((rounded % (24 * 60)) as u16);
                }
            }
        }
    }

    /// Move the alarm editor by `delta` minutes (wraps around midnight).
    pub fn alarm_adjust(&mut self, delta: i32) {
        let cur = i32::from(self.alarm_draft_min.unwrap_or(20 * 60));
        let next = (cur + delta).rem_euclid(24 * 60);
        self.alarm_draft_min = Some(next as u16);
    }

    /// Schedule the editor's time; returns false if that alarm already exists.
    pub fn alarm_add_from_draft(&mut self, now: chrono::DateTime<Local>) -> bool {
        let at_ms = next_alarm_occurrence_ms(now, self.alarm_draft_min.unwrap_or(20 * 60));
        if self.alarms.iter().any(|a| a.at_ms == at_ms) {
            return false;
        }
        self.alarms.push(Alarm {
            at_ms,
            label: String::new(),
        });
        self.alarms.sort_by_key(|a| a.at_ms);
        self.alarm_flash = Some((at_ms, Instant::now() + Duration::from_secs(4)));
        true
    }

    pub fn alarm_remove(&mut self, at_ms: i64) {
        self.alarms.retain(|a| a.at_ms != at_ms);
        if self.alarm_flash.map(|(f, _)| f == at_ms).unwrap_or(false) {
            self.alarm_flash = None;
        }
    }

    /// The alarm the editor's current time would create, if it is already scheduled.
    pub fn draft_alarm_scheduled(&self, now: chrono::DateTime<Local>) -> Option<i64> {
        let at = next_alarm_occurrence_ms(now, self.alarm_draft_min.unwrap_or(20 * 60));
        self.alarms.iter().find(|a| a.at_ms == at).map(|a| a.at_ms)
    }

    /// `at_ms` of the alarm still inside its "just set" highlight window.
    pub fn alarm_flash_active(&self) -> Option<i64> {
        self.alarm_flash
            .filter(|(_, until)| Instant::now() < *until)
            .map(|(at, _)| at)
    }

    /// Remove and return every alarm due at `now_ms`.
    pub fn take_due_alarms(&mut self, now_ms: i64) -> Vec<Alarm> {
        let (due, keep): (Vec<Alarm>, Vec<Alarm>) =
            std::mem::take(&mut self.alarms).into_iter().partition(|a| a.at_ms <= now_ms);
        self.alarms = keep;
        due
    }

    pub fn set_preset(&mut self, seconds: u32) {
        self.mode = TimerMode::Countdown;
        self.running = false;
        self.total_sec = seconds.max(1);
        self.remaining_sec = self.total_sec;
        self.elapsed_sec = 0;
    }

    pub fn reset(&mut self) {
        self.running = false;
        self.elapsed_sec = 0;
        match self.mode {
            TimerMode::Countdown => {
                self.remaining_sec = self.total_sec;
            }
            TimerMode::Pomodoro => {
                self.remaining_sec = match self.pomodoro_phase {
                    PomodoroPhase::Focus => 25 * 60,
                    PomodoroPhase::ShortBreak => 5 * 60,
                    PomodoroPhase::LongBreak => 15 * 60,
                };
                self.total_sec = self.remaining_sec;
            }
            TimerMode::Stopwatch => {
                self.remaining_sec = 0;
            }
            TimerMode::Alarm => {}
        }
    }

    /// Advance timer by 1 second. Returns `Some(message)` when a phase/countdown completes.
    pub fn tick_one_sec(&mut self) -> Option<String> {
        if !self.running {
            return None;
        }
        match self.mode {
            TimerMode::Alarm => None,
            TimerMode::Stopwatch => {
                self.elapsed_sec = self.elapsed_sec.saturating_add(1);
                None
            }
            TimerMode::Countdown => {
                if self.remaining_sec > 1 {
                    self.remaining_sec -= 1;
                    None
                } else {
                    self.remaining_sec = 0;
                    self.running = false;
                    Some("Countdown finished!".to_string())
                }
            }
            TimerMode::Pomodoro => {
                if self.remaining_sec > 1 {
                    self.remaining_sec -= 1;
                    None
                } else {
                    let msg = match self.pomodoro_phase {
                        PomodoroPhase::Focus => {
                            self.pomodoro_completed += 1;
                            if self.pomodoro_completed % 4 == 0 {
                                self.pomodoro_phase = PomodoroPhase::LongBreak;
                                self.total_sec = 15 * 60;
                            } else {
                                self.pomodoro_phase = PomodoroPhase::ShortBreak;
                                self.total_sec = 5 * 60;
                            }
                            "Focus session complete! Time for a break.".to_string()
                        }
                        PomodoroPhase::ShortBreak | PomodoroPhase::LongBreak => {
                            self.pomodoro_phase = PomodoroPhase::Focus;
                            self.total_sec = 25 * 60;
                            "Break complete! Back to focus.".to_string()
                        }
                    };
                    self.remaining_sec = self.total_sec;
                    self.running = false;
                    Some(msg)
                }
            }
        }
    }

    pub fn formatted_time(&self) -> String {
        if self.mode == TimerMode::Alarm {
            let m = self.alarm_draft_min.unwrap_or(20 * 60);
            return format!("{:02}:{:02}", m / 60, m % 60);
        }
        let secs = match self.mode {
            TimerMode::Stopwatch => self.elapsed_sec,
            TimerMode::Countdown | TimerMode::Pomodoro | TimerMode::Alarm => self.remaining_sec,
        };
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        let s = secs % 60;
        if h > 0 {
            format!("{h:02}:{m:02}:{s:02}")
        } else {
            format!("{m:02}:{s:02}")
        }
    }

    pub fn progress_ratio(&self) -> f32 {
        match self.mode {
            TimerMode::Alarm => 0.0,
            TimerMode::Stopwatch => ((self.elapsed_sec % 60) as f32) / 60.0,
            TimerMode::Countdown | TimerMode::Pomodoro => {
                if self.total_sec > 0 {
                    1.0 - (self.remaining_sec as f32 / self.total_sec as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScratchTab {
    pub title: String,
    pub content: String,
}

/// One task in Notes → Tasks.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TaskItem {
    pub id: u64,
    pub text: String,
    #[serde(default)]
    pub done: bool,
    /// Local wall-clock reminder (unix ms). Cleared once it fired.
    #[serde(default)]
    pub remind_at_ms: Option<i64>,
    /// When its reminder fired and it is still open: shown as due, with +10 min.
    #[serde(default)]
    pub due_since_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TasksState {
    pub items: Vec<TaskItem>,
    #[serde(default)]
    pub next_id: u64,
}

impl TasksState {
    /// Add one task; returns its id. Empty text is ignored.
    pub fn add(&mut self, text: &str) -> Option<u64> {
        let (text, done) = clean_task_line(text)?;
        self.next_id = self.next_id.max(self.items.iter().map(|t| t.id).max().unwrap_or(0)) + 1;
        let id = self.next_id;
        self.items.push(TaskItem {
            id,
            text,
            done,
            remind_at_ms: None,
            due_since_ms: None,
        });
        Some(id)
    }

    /// Add every non-empty line of a pasted list; returns how many were added.
    pub fn add_lines(&mut self, text: &str) -> usize {
        text.lines().filter(|l| self.add(l).is_some()).count()
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut TaskItem> {
        self.items.iter_mut().find(|t| t.id == id)
    }

    pub fn toggle(&mut self, id: u64) {
        if let Some(t) = self.get_mut(id) {
            t.done = !t.done;
            if t.done {
                t.due_since_ms = None;
            }
        }
    }

    pub fn remove(&mut self, id: u64) {
        self.items.retain(|t| t.id != id);
    }

    pub fn clear_done(&mut self) -> usize {
        let before = self.items.len();
        self.items.retain(|t| !t.done);
        before - self.items.len()
    }

    pub fn open_count(&self) -> usize {
        self.items.iter().filter(|t| !t.done).count()
    }

    /// Open tasks first (due ones on top), done ones at the end.
    pub fn sorted(&self) -> Vec<TaskItem> {
        let mut v = self.items.clone();
        v.sort_by_key(|t| (t.done, t.due_since_ms.is_none(), t.id));
        v
    }

    /// Plain-text list, one "- [ ] task" per line.
    pub fn as_markdown(&self) -> String {
        self.sorted()
            .iter()
            .map(|t| format!("- [{}] {}", if t.done { "x" } else { " " }, t.text))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Mark reminders that are due at `now_ms`; returns the tasks that just became due.
    pub fn take_due(&mut self, now_ms: i64) -> Vec<TaskItem> {
        let mut out = Vec::new();
        for t in &mut self.items {
            if let Some(at) = t.remind_at_ms {
                if at <= now_ms {
                    t.remind_at_ms = None;
                    if !t.done {
                        t.due_since_ms = Some(now_ms);
                        out.push(t.clone());
                    }
                }
            }
        }
        out
    }
}

/// Strip list markers ("- [ ] ", "- [x] ", "* ", "• ", "1. ") from a pasted line.
pub fn clean_task_line(line: &str) -> Option<(String, bool)> {
    let mut s = line.trim();
    let mut done = false;
    for (prefix, d) in [("- [ ]", false), ("- [x]", true), ("- [X]", true), ("[ ]", false), ("[x]", true)] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim_start();
            done = d;
            break;
        }
    }
    for prefix in ["- ", "* ", "• ", "– "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim_start();
            break;
        }
    }
    if let Some(dot) = s.find(". ") {
        if dot <= 3 && s[..dot].chars().all(|c| c.is_ascii_digit()) {
            s = s[dot + 2..].trim_start();
        }
    }
    let s: String = s.chars().take(300).collect();
    if s.trim().is_empty() {
        None
    } else {
        Some((s.trim().to_string(), done))
    }
}

#[derive(Debug, Clone)]
pub struct ScratchpadState {
    pub tabs: Vec<ScratchTab>,
    pub active_tab: usize,
}

impl Default for ScratchpadState {
    fn default() -> Self {
        Self {
            tabs: vec![
                ScratchTab {
                    title: "Quick Note".to_string(),
                    content: String::new(),
                },
                ScratchTab {
                    title: "Tasks".to_string(),
                    content: "- [ ] Try Iridio tabs\n".to_string(),
                },
            ],
            active_tab: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AgentSession {
    pub source: String,
    pub status: String,
    pub detail: String,
    pub last_event: String,
    pub updated_at: Instant,
    pub needs_attention: bool,
}

#[derive(Debug, Clone)]
pub struct RunningApp {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
    pub exe_path: String,
    pub exe_name: String,
    pub is_active: bool,
    pub is_minimized: bool,
    /// Stable key of the display that currently hosts this window (per-monitor
    /// taskbar button filtering).
    pub monitor_key: i64,
    pub icon_rgba: Option<(u32, u32, Vec<u8>)>,
}

#[derive(Debug, Clone)]
pub struct BackgroundApp {
    pub pid: u32,
    pub name: String,
    pub exe_path: String,
    /// Best window of the process used to bring it back to the foreground.
    pub hwnd: isize,
    pub icon_rgba: Option<(u32, u32, Vec<u8>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PetAction {
    Walk,
    Sit,
    Blink,
    Nap,
}

#[derive(Debug, Clone)]
pub struct PetState {
    pub x_norm: f32,
    pub facing_right: bool,
    pub action: PetAction,
    pub frame: u32,
    pub action_timer: f32,
}

impl Default for PetState {
    fn default() -> Self {
        Self {
            x_norm: 0.5,
            facing_right: true,
            action: PetAction::Walk,
            frame: 0,
            action_timer: 4.0,
        }
    }
}

impl PetState {
    pub fn step(&mut self, dt: f32) {
        let dt = dt.clamp(0.0, 0.2);
        self.action_timer -= dt;
        self.frame = self.frame.wrapping_add(1);

        if self.action == PetAction::Walk {
            let speed = 0.085;
            if self.facing_right {
                self.x_norm += speed * dt;
                if self.x_norm >= 0.88 {
                    self.x_norm = 0.88;
                    self.facing_right = false;
                }
            } else {
                self.x_norm -= speed * dt;
                if self.x_norm <= 0.12 {
                    self.x_norm = 0.12;
                    self.facing_right = true;
                }
            }
        }

        if self.action_timer <= 0.0 {
            self.action = match self.action {
                PetAction::Walk => PetAction::Sit,
                PetAction::Sit => PetAction::Blink,
                PetAction::Blink => PetAction::Walk,
                PetAction::Nap => PetAction::Walk,
            };
            self.action_timer = match self.action {
                PetAction::Walk => 6.0,
                PetAction::Sit => 2.5,
                PetAction::Blink => 0.8,
                PetAction::Nap => 5.0,
            };
        }
    }
}

/// Authoritative per-monitor window state keyed by `monitor_key` (`(left << 32) ^ top`).
/// Every Island and Taskbar instance MUST read only its own monitor via `SharedState::monitor_state(my_key)`
/// so actions on one display never leak onto other displays.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MonitorWindowState {
    pub monitor_key: i64,
    /// Topmost normal window on THIS monitor covers the full monitor (video/app/game).
    pub fullscreen: bool,
    /// Topmost normal window on THIS monitor is maximized (not fullscreen).
    pub maximized: bool,
    /// Topmost normal window on THIS monitor is a real 3D/fullscreen game.
    pub gaming_fullscreen: bool,
}

pub struct SharedState {
    pub config: AppConfig,
    pub active_tab: IslandTab,
    pub island_expanded: bool,
    pub island_hovered: bool,
    pub media: MediaState,
    pub audio: AudioState,
    pub stats: SystemStats,
    pub clipboard: Vec<ClipboardItem>,
    pub shelf_files: Vec<ShelfFile>,
    pub downloads: Vec<DownloadItem>,
    pub notifications: Vec<NotificationItem>,
    pub active_notice: Option<ActiveNotice>,
    pub seen_notification_apps: Vec<String>,
    pub timer: TimerState,
    pub scratchpad: ScratchpadState,
    pub agents: Vec<AgentSession>,
    pub running_apps: Vec<RunningApp>,
    /// Tray / background apps (apps that keep running without a taskbar button).
    pub background_apps: Vec<BackgroundApp>,
    pub pet: PetState,
    /// Authoritative per-monitor fullscreen/maximized/gaming state (sorted by `monitor_key`).
    pub monitor_states: Vec<MonitorWindowState>,
    /// True only when EVERY active Island display is hidden by a fullscreen game (e.g. single-monitor
    /// gaming), allowing background services to suspend polling without freezing a visible 2nd monitor.
    pub all_islands_hidden_by_gaming: bool,
    pub island_current_width: f32,
    /// Live Island body width per display key so each Taskbar uses its own monitor's island.
    pub island_widths: Vec<(i64, f32)>,
    /// Per-display pending expand/collapse requests (monitor key, expand, optional tab).
    pub island_expand_requests: Vec<(i64, bool, Option<IslandTab>)>,
    /// Expanded state per display key; used to know whether any island is open.
    pub island_expanded_by_monitor: Vec<(i64, bool)>,
    /// Tab each display's Island is showing (every Island keeps its own).
    pub island_tab_by_monitor: Vec<(i64, IslandTab)>,
    /// Displays that have a Taskbar instance (set when the windows are created).
    pub taskbar_monitor_keys: Vec<i64>,
    /// Hovered state per display key; prevents multi-monitor instances from overwriting each other.
    pub island_hovered_by_monitor: Vec<(i64, bool)>,

    // Dirty flags for ultra-low-CPU event-driven redraws
    pub dirty_island: bool,
    pub dirty_taskbar: bool,
    pub dirty_settings: bool,
    pub dirty_overlay: bool,

    // Window & lifecycle signals
    pub request_open_settings: bool,
    /// Island body on screen `[x, y, w, h]` (physical px) when Settings is opened
    /// from the Island: the Settings window then drips out of the island.
    pub settings_drop_origin: Option<[f32; 4]>,
    pub request_color_picker: bool,
    pub request_quit: bool,

    // Service status / tool outputs
    pub obs_connected: bool,
    pub obs_streaming: bool,
    pub obs_recording: bool,
    pub send_to_phone_url: Option<String>,
    pub color_picker_result: Option<String>,
    pub keep_awake_active: bool,
    /// Focus / Do Not Disturb mode (suppresses non-critical Island toast popups).
    pub dnd_active: bool,
    /// Optional upcoming local calendar meeting within the next ~15 min: `(title, minutes_until)`.
    pub upcoming_meeting: Option<(String, i64)>,
    /// Daily Pomodoro/focus stats (persisted by `services::timer`).
    pub focus_sessions_today: u32,
    pub focus_minutes_today: u32,
    /// 20-20-20 eye-care state.
    pub eye_care_elapsed_sec: u32,
    pub eye_care_break_remaining_sec: u32,
    /// Live search query for Clipboard Pro history filtering.
    pub clipboard_search: String,
    pub vpn_entries: Vec<VpnEntry>,
    pub network: NetworkStatus,
    pub privacy: PrivacyState,
    pub input_lang: InputLang,
    /// Paired Bluetooth devices and the radio state.
    pub bluetooth: BluetoothState,
    /// Notes → Tasks (saved in tasks.json).
    pub tasks: TasksState,
    /// Friendly name of the default sound output ("Speakers (Realtek(R) Audio)").
    pub audio_output_name: Option<String>,

    next_id: u64,
}

impl SharedState {
    pub fn new(config: AppConfig) -> Self {
        let keep_awake_active = config.keep_awake_enabled;
        let dnd_active = config.dnd_active;
        Self {
            config,
            active_tab: IslandTab::Music,
            island_expanded: false,
            island_hovered: false,
            media: MediaState::default(),
            audio: AudioState::default(),
            stats: SystemStats::default(),
            clipboard: Vec::new(),
            shelf_files: crate::services::files_shelf::load_shelf(),
            downloads: Vec::new(),
            notifications: Vec::new(),
            active_notice: None,
            seen_notification_apps: vec![
                "Telegram".to_string(),
                "Viber".to_string(),
                "Discord".to_string(),
                "WhatsApp".to_string(),
                "Brave".to_string(),
                "Chrome".to_string(),
                "Microsoft Edge".to_string(),
                "Slack".to_string(),
                "Microsoft Teams".to_string(),
                "Outlook".to_string(),
                "Steam".to_string(),
            ],
            timer: TimerState::default(),
            scratchpad: ScratchpadState::default(),
            agents: Vec::new(),
            running_apps: Vec::new(),
            background_apps: Vec::new(),
            pet: PetState::default(),
            monitor_states: Vec::new(),
            all_islands_hidden_by_gaming: false,
            island_current_width: 0.0,
            island_widths: Vec::new(),
            island_expand_requests: Vec::new(),
            island_expanded_by_monitor: Vec::new(),
            island_tab_by_monitor: Vec::new(),
            taskbar_monitor_keys: Vec::new(),
            island_hovered_by_monitor: Vec::new(),
            dirty_island: true,
            dirty_taskbar: true,
            dirty_settings: false,
            dirty_overlay: true,
            request_open_settings: false,
            settings_drop_origin: None,
            request_color_picker: false,
            request_quit: false,
            obs_connected: false,
            obs_streaming: false,
            obs_recording: false,
            send_to_phone_url: None,
            color_picker_result: None,
            keep_awake_active,
            dnd_active,
            upcoming_meeting: None,
            focus_sessions_today: 0,
            focus_minutes_today: 0,
            eye_care_elapsed_sec: 0,
            eye_care_break_remaining_sec: 0,
            clipboard_search: String::new(),
            vpn_entries: Vec::new(),
            network: NetworkStatus::default(),
            privacy: PrivacyState::default(),
            input_lang: InputLang::default(),
            bluetooth: BluetoothState::default(),
            tasks: TasksState::default(),
            audio_output_name: None,
            next_id: 1,
        }
    }

    pub fn new_shared(config: AppConfig) -> AppState {
        Arc::new(Mutex::new(Self::new(config)))
    }

    pub fn next_uid(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        id
    }

    pub fn mark_all_dirty(&mut self) {
        self.dirty_island = true;
        self.dirty_taskbar = true;
        self.dirty_settings = true;
        self.dirty_overlay = true;
    }

    /// Publish the live island body width for a specific display.
    pub fn set_island_width(&mut self, monitor_key: i64, width: f32) {
        if let Some(entry) = self
            .island_widths
            .iter_mut()
            .find(|(key, _)| *key == monitor_key)
        {
            if (entry.1 - width).abs() > 0.05 {
                entry.1 = width;
                self.island_current_width = width;
                self.dirty_taskbar = true;
            }
        } else {
            self.island_widths.push((monitor_key, width));
            self.island_current_width = width;
            self.dirty_taskbar = true;
        }
    }

    /// Width of the island on a specific display (falls back to the last live width).
    pub fn island_width_for(&self, monitor_key: i64) -> Option<f32> {
        self.island_widths
            .iter()
            .find(|(key, _)| *key == monitor_key)
            .map(|(_, width)| *width)
    }

    /// Queue an island expand request for one display (optionally switching its tab).
    /// Whether the Island on `monitor_key` is currently expanded.
    pub fn island_expanded_for(&self, monitor_key: i64) -> bool {
        self.island_expanded_by_monitor
            .iter()
            .any(|(k, e)| *k == monitor_key && *e)
    }

    /// Taskbar buttons that open an Island tab behave as open/close toggles:
    /// a second click while that tab is showing collapses the Island.
    pub fn toggle_island_tab(&mut self, monitor_key: i64, tab: IslandTab) {
        // Compare with the tab THIS display's Island shows: the other display's
        // Island may be on another tab.
        let showing = self
            .island_tab_by_monitor
            .iter()
            .find(|(k, _)| *k == monitor_key)
            .map(|(_, t)| *t)
            .unwrap_or(self.active_tab);
        if self.island_expanded_for(monitor_key) && showing == tab {
            self.island_expand_requests.push((monitor_key, false, None));
        } else {
            self.active_tab = tab;
            self.request_island_expand(monitor_key, Some(tab));
        }
        self.dirty_island = true;
    }

    /// Record which tab a display's Island is on.
    pub fn set_island_tab_for(&mut self, monitor_key: i64, tab: IslandTab) {
        match self.island_tab_by_monitor.iter_mut().find(|(k, _)| *k == monitor_key) {
            Some(entry) => entry.1 = tab,
            None => self.island_tab_by_monitor.push((monitor_key, tab)),
        }
    }

    /// The display showing a fullscreen app, if any.
    pub fn fullscreen_monitor_key(&self) -> Option<i64> {
        self.monitor_states.iter().find(|m| m.fullscreen).map(|m| m.monitor_key)
    }

    pub fn request_island_expand(&mut self, monitor_key: i64, tab: Option<IslandTab>) {
        self.island_expand_requests.push((monitor_key, true, tab));
    }

    /// Record per-display expanded state and recompute the aggregate flag.
    pub fn set_island_expanded_for(&mut self, monitor_key: i64, expanded: bool) {
        if let Some(entry) = self
            .island_expanded_by_monitor
            .iter_mut()
            .find(|(key, _)| *key == monitor_key)
        {
            entry.1 = expanded;
        } else {
            self.island_expanded_by_monitor
                .push((monitor_key, expanded));
        }
        self.island_expanded = self
            .island_expanded_by_monitor
            .iter()
            .any(|(_, expanded)| *expanded);
    }

    /// Return the authoritative fullscreen/maximized/gaming state for a single monitor.
    pub fn monitor_state(&self, monitor_key: i64) -> MonitorWindowState {
        self.monitor_states
            .iter()
            .copied()
            .find(|m| m.monitor_key == monitor_key)
            .unwrap_or(MonitorWindowState {
                monitor_key,
                ..MonitorWindowState::default()
            })
    }

    /// Replace per-monitor window states if changed, marking UI surfaces dirty.
    pub fn update_monitor_states(&mut self, next: Vec<MonitorWindowState>) -> bool {
        if self.monitor_states == next {
            return false;
        }
        self.monitor_states = next;
        self.dirty_island = true;
        self.dirty_taskbar = true;
        self.dirty_overlay = true;
        true
    }

    /// True if any connected monitor currently has a fullscreen app/video/game.
    pub fn any_fullscreen(&self) -> bool {
        self.monitor_states.iter().any(|m| m.fullscreen)
    }

    /// True if any connected monitor currently has a real 3D/fullscreen game.
    pub fn any_gaming_fullscreen(&self) -> bool {
        self.monitor_states.iter().any(|m| m.gaming_fullscreen)
    }

    /// Record per-display hovered state and recompute the aggregate flag.
    pub fn set_island_hovered_for(&mut self, monitor_key: i64, hovered: bool) {
        if let Some(entry) = self
            .island_hovered_by_monitor
            .iter_mut()
            .find(|(key, _)| *key == monitor_key)
        {
            entry.1 = hovered;
        } else {
            self.island_hovered_by_monitor.push((monitor_key, hovered));
        }
        self.island_hovered = self
            .island_hovered_by_monitor
            .iter()
            .any(|(_, hovered)| *hovered);
    }

    /// Remove per-display island state when an Island instance is destroyed.
    pub fn clear_island_presence(&mut self, monitor_key: i64) {
        self.island_widths.retain(|(key, _)| *key != monitor_key);
        self.island_expanded_by_monitor
            .retain(|(key, _)| *key != monitor_key);
        self.island_hovered_by_monitor
            .retain(|(key, _)| *key != monitor_key);
        self.island_expanded = self
            .island_expanded_by_monitor
            .iter()
            .any(|(_, expanded)| *expanded);
        self.island_hovered = self
            .island_hovered_by_monitor
            .iter()
            .any(|(_, hovered)| *hovered);
    }

    /// Show a temporary pill/toast notice inside the Dynamic Island.
    pub fn push_notice(
        &mut self,
        title: impl Into<String>,
        subtitle: impl Into<String>,
        value: Option<f32>,
        kind: NoticeKind,
    ) {
        self.push_notice_with_color(title, subtitle, value, kind, None);
    }

    /// Show a temporary pill/toast notice with an optional app-derived border accent color.
    pub fn push_notice_with_color(
        &mut self,
        title: impl Into<String>,
        subtitle: impl Into<String>,
        value: Option<f32>,
        kind: NoticeKind,
        accent_color: Option<Rgba>,
    ) {
        let base_secs = match kind {
            NoticeKind::Volume | NoticeKind::Brightness => 2,
            _ => self.config.notification_time_sec.max(2) as u64,
        };
        let duration_secs = if self.config.keep_notices_longer {
            base_secs.saturating_mul(2)
        } else {
            base_secs
        };
        self.active_notice = Some(ActiveNotice {
            title: normalize_notification_text(&title.into()),
            subtitle: normalize_notification_text(&subtitle.into()),
            value,
            kind,
            accent_color,
            app_name: None,
            activation: None,
            expires_at: Instant::now() + Duration::from_secs(duration_secs),
        });
        self.dirty_island = true;
    }

    /// Record a notification in the history list and optionally trigger an island notice.
    pub fn push_notification(
        &mut self,
        app: impl Into<String>,
        title: impl Into<String>,
        body: impl Into<String>,
        kind: NoticeKind,
    ) {
        self.push_notification_with_color(app, title, body, kind, None);
    }

    /// Record a notification with optional app-icon accent color, honoring per-app exclusions.
    pub fn push_notification_with_color(
        &mut self,
        app: impl Into<String>,
        title: impl Into<String>,
        body: impl Into<String>,
        kind: NoticeKind,
        accent_color: Option<Rgba>,
    ) {
        self.push_notification_with_activation(app, title, body, kind, accent_color, None);
    }

    /// Record a notification with optional accent color and Windows toast activation metadata.
    pub fn push_notification_with_activation(
        &mut self,
        app: impl Into<String>,
        title: impl Into<String>,
        body: impl Into<String>,
        kind: NoticeKind,
        accent_color: Option<Rgba>,
        activation: Option<NotificationActivation>,
    ) {
        let app_str = app.into();
        let trimmed_app = app_str.trim();
        if !trimmed_app.is_empty()
            && !self
                .seen_notification_apps
                .iter()
                .any(|a| a.eq_ignore_ascii_case(trimmed_app))
        {
            self.seen_notification_apps.push(trimmed_app.to_string());
            self.dirty_settings = true;
        }
        if self.config.is_notification_app_excluded(&app_str) {
            return;
        }

        let id = self.next_uid();
        let title_str = normalize_notification_text(&title.into());
        let body_str = normalize_notification_text(&body.into());
        let timestamp = if self.config.notifications_clock_times {
            Local::now().format("%H:%M").to_string()
        } else {
            "now".to_string()
        };

        self.notifications.insert(
            0,
            NotificationItem {
                id,
                app: app_str.clone(),
                title: title_str.clone(),
                body: body_str.clone(),
                timestamp,
                kind,
                accent_color,
                activation: activation.clone(),
            },
        );
        if self.notifications.len() > 60 {
            self.notifications.truncate(60);
        }

        if self.config.mirror_notifications && !self.dnd_active {
            let sub = if body_str.is_empty() {
                app_str.clone()
            } else {
                body_str
            };
            self.push_notice_with_color(title_str, sub, None, kind, accent_color);
            if let Some(ref mut notice) = self.active_notice {
                notice.app_name = Some(app_str);
                notice.activation = activation;
            }
        }
        self.dirty_island = true;
    }

    /// Backfill historical notifications (e.g., from Windows Notification Center `wpndatabase.db`)
    /// into `self.notifications` (up to 50 items, preserving newest-first order, assigning unique
    /// monotonic IDs, and deduplicating by `(app, title, body, timestamp)`), **without** setting
    /// `self.active_notice` (so startup never triggers popup spam).
    pub fn seed_notification_history(&mut self, items: Vec<NotificationItem>) {
        let mut added = false;
        let mut seen: std::collections::HashSet<(String, String, String, String)> = self
            .notifications
            .iter()
            .map(|n| {
                (
                    n.app.to_ascii_lowercase(),
                    n.title.clone(),
                    n.body.clone(),
                    n.timestamp.clone(),
                )
            })
            .collect();

        for mut item in items {
            if self.notifications.len() >= 50 {
                break;
            }
            let trimmed_app = item.app.trim();
            if !trimmed_app.is_empty()
                && !self
                    .seen_notification_apps
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case(trimmed_app))
            {
                self.seen_notification_apps.push(trimmed_app.to_string());
                self.dirty_settings = true;
            }
            if self.config.is_notification_app_excluded(&item.app) {
                continue;
            }

            item.title = normalize_notification_text(&item.title);
            item.body = normalize_notification_text(&item.body);
            if item.title.is_empty() && item.body.is_empty() {
                continue;
            }

            let key = (
                item.app.to_ascii_lowercase(),
                item.title.clone(),
                item.body.clone(),
                item.timestamp.clone(),
            );
            if !seen.insert(key) {
                continue;
            }

            item.id = self.next_uid();
            self.notifications.push(item);
            added = true;
        }

        if added {
            self.dirty_island = true;
        }
    }

    /// Expire active notice if its deadline passed. Returns `true` if cleared.
    /// App notifications (`NoticeKind::Notification`) are paused while any monitor's
    /// island is hovered so the user can read long messages without them vanishing.
    pub fn expire_notice_if_needed(&mut self) -> bool {
        if let Some(ref notice) = self.active_notice {
            if notice.kind == NoticeKind::Notification
                && (self.island_hovered || self.island_hovered_by_monitor.iter().any(|(_, h)| *h))
            {
                return false;
            }
            if Instant::now() >= notice.expires_at {
                self.active_notice = None;
                self.dirty_island = true;
                return true;
            }
        }
        false
    }

    /// Add a newly copied clipboard entry with deduplication and color detection.
    pub fn add_clipboard_item(&mut self, text: String, is_file_list: bool) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let now_epoch = chrono::Utc::now().timestamp();
        let now_label = Local::now().format("%H:%M").to_string();
        if let Some(existing_idx) = self
            .clipboard
            .iter()
            .position(|c| c.image_png.is_none() && c.text == text)
        {
            if let Some(existing) = self.clipboard.get_mut(existing_idx) {
                existing.updated_epoch_sec = now_epoch;
                existing.timestamp = now_label;
            }
            if existing_idx == 0 {
                self.dirty_island = true;
                return;
            }
            let item = self.clipboard.remove(existing_idx);
            self.clipboard.insert(0, item);
            self.dirty_island = true;
            return;
        }

        let preview: String = trimmed
            .lines()
            .next()
            .unwrap_or(trimmed)
            .chars()
            .take(80)
            .collect();

        let color_hex = detect_hex_color(trimmed);
        let id = self.next_uid();

        self.clipboard.insert(
            0,
            ClipboardItem {
                id,
                text,
                preview,
                timestamp: now_label,
                updated_epoch_sec: now_epoch,
                pinned: false,
                color_hex,
                is_file_list,
                image_thumb_rgba: None,
                image_png: None,
                image_dims: None,
            },
        );

        self.trim_clipboard();
        self.dirty_island = true;
    }

    /// Add a newly copied clipboard image entry with PNG deduplication.
    pub fn add_clipboard_image(
        &mut self,
        dims: (u32, u32),
        thumb_rgba: (u32, u32, Vec<u8>),
        png_bytes: Vec<u8>,
    ) {
        if dims.0 == 0 || dims.1 == 0 || png_bytes.is_empty() {
            return;
        }
        let now_epoch = chrono::Utc::now().timestamp();
        let now_label = Local::now().format("%H:%M").to_string();
        if let Some(existing_idx) = self
            .clipboard
            .iter()
            .position(|c| c.image_png.as_deref() == Some(png_bytes.as_slice()))
        {
            if let Some(existing) = self.clipboard.get_mut(existing_idx) {
                existing.updated_epoch_sec = now_epoch;
                existing.timestamp = now_label;
            }
            if existing_idx == 0 {
                self.dirty_island = true;
                return;
            }
            let item = self.clipboard.remove(existing_idx);
            self.clipboard.insert(0, item);
            self.dirty_island = true;
            return;
        }

        let id = self.next_uid();
        let preview = format!("Image · {}×{}", dims.0, dims.1);

        self.clipboard.insert(
            0,
            ClipboardItem {
                id,
                text: String::new(),
                preview,
                timestamp: now_label,
                updated_epoch_sec: now_epoch,
                pinned: false,
                color_hex: None,
                is_file_list: false,
                image_thumb_rgba: Some(thumb_rgba),
                image_png: Some(png_bytes),
                image_dims: Some(dims),
            },
        );

        self.trim_clipboard();
        self.dirty_island = true;
    }

    /// Promote the clipboard item at `idx` to index 0 (active / latest ready for paste)
    /// and refresh its timestamp. Returns the promoted clone if `idx` is valid.
    pub fn promote_clipboard_item(&mut self, idx: usize) -> Option<ClipboardItem> {
        if idx >= self.clipboard.len() {
            return None;
        }
        let mut item = if idx == 0 {
            self.clipboard[0].clone()
        } else {
            self.clipboard.remove(idx)
        };
        item.updated_epoch_sec = chrono::Utc::now().timestamp();
        item.timestamp = Local::now().format("%H:%M").to_string();
        if idx == 0 {
            self.clipboard[0] = item.clone();
        } else {
            self.clipboard.insert(0, item.clone());
        }
        self.dirty_island = true;
        Some(item)
    }

    fn trim_clipboard(&mut self) {
        let max_items = self.config.clipboard_max_items.max(10);
        while self.clipboard.len() > max_items {
            if let Some(pos) = self.clipboard.iter().rposition(|c| !c.pinned) {
                self.clipboard.remove(pos);
            } else {
                break;
            }
        }
        // Copied images keep their full PNG so they can be pasted back. The
        // count limit alone let a few dozen screenshots hold gigabytes: the
        // oldest unpinned images go once all of them pass this size.
        const MAX_IMAGE_BYTES_TOTAL: usize = 96 * 1024 * 1024;
        let png_len = |c: &ClipboardItem| c.image_png.as_ref().map_or(0, |p| p.len());
        let mut total: usize = self.clipboard.iter().map(png_len).sum();
        while total > MAX_IMAGE_BYTES_TOTAL {
            let Some(pos) = self
                .clipboard
                .iter()
                .enumerate()
                .skip(1)
                .rev()
                .find(|(_, c)| !c.pinned && c.image_png.is_some())
                .map(|(i, _)| i)
            else {
                break;
            };
            total -= png_len(&self.clipboard[pos]);
            self.clipboard.remove(pos);
        }
    }

    /// Add a file or folder path to the Files shelf.
    pub fn add_shelf_file(&mut self, path: impl Into<String>) {
        let path_str = path.into();
        if self
            .shelf_files
            .iter()
            .any(|f| f.path.eq_ignore_ascii_case(&path_str))
        {
            return;
        }
        let p = Path::new(&path_str);
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path_str.clone());
        let (size_bytes, is_dir) = std::fs::metadata(p)
            .map(|m| (m.len(), m.is_dir()))
            .unwrap_or((0, false));

        self.shelf_files.insert(
            0,
            ShelfFile {
                path: path_str,
                name,
                size_bytes,
                is_dir,
            },
        );
        if self.shelf_files.len() > 32 {
            self.shelf_files.truncate(32);
        }
        self.dirty_island = true;
        crate::services::files_shelf::save_shelf(&self.shelf_files);
    }

    pub fn remove_shelf_file(&mut self, idx: usize) {
        if idx < self.shelf_files.len() {
            self.shelf_files.remove(idx);
            self.dirty_island = true;
            crate::services::files_shelf::save_shelf(&self.shelf_files);
        }
    }

    pub fn clear_shelf_files(&mut self) {
        self.shelf_files.clear();
        self.dirty_island = true;
        crate::services::files_shelf::save_shelf(&self.shelf_files);
    }

    /// Insert or update an AI Agent live session keyed by `(source, workspace_hint)` when a
    /// workspace path is present in `detail`, so parallel instances on different projects remain
    /// separate cards. Always keeps the most recently active session at index `0`.
    pub fn upsert_agent_session(
        &mut self,
        source: String,
        status: String,
        detail: String,
        last_event: String,
        needs_attention: bool,
    ) {
        let now = Instant::now();
        let ws_hint = extract_workspace_hint(&detail);
        let pos = self.agents.iter().position(|a| {
            if !a.source.eq_ignore_ascii_case(&source) {
                return false;
            }
            match (&ws_hint, extract_workspace_hint(&a.detail)) {
                (Some(new_ws), Some(old_ws)) => new_ws.eq_ignore_ascii_case(&old_ws),
                _ => true,
            }
        });
        if let Some(pos) = pos {
            let mut existing = self.agents.remove(pos);
            existing.status = status.clone();
            existing.detail = detail.clone();
            existing.last_event = last_event;
            existing.updated_at = now;
            existing.needs_attention = needs_attention;
            self.agents.insert(0, existing);
        } else {
            self.agents.insert(
                0,
                AgentSession {
                    source: source.clone(),
                    status: status.clone(),
                    detail: detail.clone(),
                    last_event,
                    updated_at: now,
                    needs_attention,
                },
            );
            if self.agents.len() > 24 {
                self.agents.truncate(24);
            }
        }

        if self.config.ai_notify_on_finish
            && !self.dnd_active
            && (needs_attention
                || status.eq_ignore_ascii_case("finished")
                || status.eq_ignore_ascii_case("done")
                || status.eq_ignore_ascii_case("waiting"))
        {
            let sub = if detail.is_empty() { status } else { detail };
            self.push_notice(format!("Agent: {source}"), sub, None, NoticeKind::Agent);
            if let Some(ref mut n) = self.active_notice {
                n.app_name = Some(source);
            }
        }
        self.dirty_island = true;
        self.dirty_taskbar = true;
    }

    /// Remove all `finished` / `error` AI agent sessions, keeping active `running` / `waiting` ones.
    pub fn clear_finished_agents(&mut self) {
        let before = self.agents.len();
        self.agents.retain(|a| {
            a.status.eq_ignore_ascii_case("running") || a.status.eq_ignore_ascii_case("waiting")
        });
        if self.agents.len() != before {
            self.dirty_island = true;
            self.dirty_taskbar = true;
        }
    }

    /// Auto-transition stale `running` / `waiting` agent sessions to `finished` when no
    /// hook update has arrived for a prolonged period (prevents stuck `running` badges
    /// after an agent completes or closes without sending a Stop hook).
    pub fn expire_stale_agents(&mut self) {
        let now = Instant::now();
        let mut changed = false;
        for a in &mut self.agents {
            let age_secs = now.saturating_duration_since(a.updated_at).as_secs();
            if a.status.eq_ignore_ascii_case("running") && age_secs >= 180 {
                a.status = "finished".to_string();
                a.needs_attention = false;
                changed = true;
            } else if a.status.eq_ignore_ascii_case("waiting") && age_secs >= 300 {
                a.status = "finished".to_string();
                a.needs_attention = false;
                changed = true;
            }
        }
        if changed {
            self.dirty_island = true;
        }
    }
}

fn extract_workspace_hint(detail: &str) -> Option<String> {
    for raw in detail.split(|c: char| matches!(c, '|' | ';' | '\n' | '\r' | ',')) {
        let s = raw.trim().trim_matches('"');
        let bytes = s.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/')
        {
            let p = Path::new(s);
            if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                let n = name.trim();
                if !n.is_empty() {
                    return Some(n.to_ascii_lowercase());
                }
            }
        }
    }
    None
}

fn detect_hex_color(s: &str) -> Option<String> {
    if s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit()) {
        return Some(s.to_uppercase());
    }
    if s.len() == 4 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit()) {
        let mut chars = s[1..].chars();
        let r = chars.next()?;
        let g = chars.next()?;
        let b = chars.next()?;
        return Some(format!("#{r}{r}{g}{g}{b}{b}").to_uppercase());
    }
    None
}

/// Clean notification text for the compact Island banner:
/// keeps intentional line breaks, collapses runaway whitespace, turns interior
/// dot runs into a single ellipsis, and drops trailing filler dots so the banner
/// never renders as `joc-ul........`.
fn normalize_notification_text(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(normalized.len().min(340));
    let mut chars = normalized.chars().peekable();
    let mut pending_space = false;
    let mut newlines = 0usize;
    while let Some(c) = chars.next() {
        match c {
            '\n' => {
                while out.ends_with(' ') {
                    out.pop();
                }
                newlines += 1;
                if newlines <= 2 {
                    out.push('\n');
                }
                pending_space = false;
            }
            '.' | '…' => {
                let was_ellipsis = c == '…';
                let mut count = 1usize;
                while matches!(chars.peek(), Some('.') | Some('…')) {
                    chars.next();
                    count += 1;
                }
                let trailing =
                    chars.peek().is_none() || chars.peek().is_some_and(|n| n.is_whitespace());
                if trailing {
                    // A normal sentence period stays; filler runs (".....") are dropped
                    // because the banner adds its own single ellipsis when clipped.
                    if !was_ellipsis && count == 1 {
                        out.push('.');
                    }
                } else if was_ellipsis || count >= 2 {
                    out.push('…');
                } else {
                    out.push('.');
                }
                newlines = 0;
                pending_space = false;
            }
            _ if c.is_whitespace() => {
                if !out.ends_with(' ') && !out.ends_with('\n') {
                    pending_space = true;
                }
            }
            _ => {
                if pending_space && !out.is_empty() && !out.ends_with('\n') {
                    out.push(' ');
                }
                pending_space = false;
                out.push(c);
                newlines = 0;
            }
        }
    }
    while out.ends_with(' ') || out.ends_with('\n') {
        out.pop();
    }
    if out.chars().count() > 320 {
        out = out.chars().take(320).collect();
        while out.ends_with(' ') {
            out.pop();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{
        alarm_eta_label, next_alarm_occurrence_ms, normalize_notification_text, Alarm,
        MonitorWindowState, SharedState, TimerState,
    };
    use chrono::Local;
    use crate::config::AppConfig;

    #[test]
    fn tasks_paste_remind_and_sort() {
        use super::{clean_task_line, TasksState};
        assert_eq!(clean_task_line("- [ ] Buy milk"), Some(("Buy milk".into(), false)));
        assert_eq!(clean_task_line("- [x] Book flights"), Some(("Book flights".into(), true)));
        assert_eq!(clean_task_line("2. Call the dentist"), Some(("Call the dentist".into(), false)));
        assert_eq!(clean_task_line("• Back up the laptop"), Some(("Back up the laptop".into(), false)));
        assert_eq!(clean_task_line("   "), None);
        let mut t = TasksState::default();
        assert_eq!(t.add_lines("- [ ] a\n\n- [x] b\n* c\n"), 3);
        assert_eq!(t.open_count(), 2);
        let c = t.items.iter().find(|i| i.text == "c").unwrap().id;
        t.get_mut(c).unwrap().remind_at_ms = Some(1_000);
        assert!(t.take_due(999).is_empty());
        let due = t.take_due(1_000);
        assert_eq!(due.len(), 1);
        assert_eq!(t.sorted()[0].text, "c", "due task first");
        assert_eq!(t.sorted().last().unwrap().text, "b", "done task last");
        t.toggle(c);
        assert!(t.get_mut(c).unwrap().due_since_ms.is_none());
        assert_eq!(t.clear_done(), 2);
        assert_eq!(t.as_markdown(), "- [ ] a");
    }

    #[test]
    fn alarm_next_occurrence_today_or_tomorrow() {
        use chrono::TimeZone;
        let now = Local.with_ymd_and_hms(2026, 12, 24, 15, 30, 0).unwrap();
        let today_20 = Local.with_ymd_and_hms(2026, 12, 24, 20, 0, 0).unwrap();
        let tmrw_9 = Local.with_ymd_and_hms(2026, 12, 25, 9, 0, 0).unwrap();
        assert_eq!(next_alarm_occurrence_ms(now, 20 * 60), today_20.timestamp_millis());
        assert_eq!(next_alarm_occurrence_ms(now, 9 * 60), tmrw_9.timestamp_millis());
        // Exactly now rolls to tomorrow.
        let tmrw_1530 = Local.with_ymd_and_hms(2026, 12, 25, 15, 30, 0).unwrap();
        assert_eq!(next_alarm_occurrence_ms(now, 15 * 60 + 30), tmrw_1530.timestamp_millis());
        let a = Alarm { at_ms: today_20.timestamp_millis(), label: String::new() };
        assert_eq!(a.short_label(now), "20:00");
        let b = Alarm { at_ms: tmrw_9.timestamp_millis(), label: String::new() };
        assert_eq!(b.short_label(now), "Tmrw 09:00");
    }

    #[test]
    fn alarm_editor_add_remove_and_due() {
        use chrono::TimeZone;
        let now = Local.with_ymd_and_hms(2026, 12, 24, 15, 30, 0).unwrap();
        let mut t = TimerState::default();
        t.alarm_draft_min = Some(23 * 60 + 55);
        t.alarm_adjust(10);
        assert_eq!(t.alarm_draft_min, Some(5));
        t.alarm_adjust(-10);
        assert_eq!(t.alarm_draft_min, Some(23 * 60 + 55));
        t.alarm_draft_min = Some(20 * 60);
        assert!(t.alarm_add_from_draft(now));
        assert!(!t.alarm_add_from_draft(now), "duplicate alarm ignored");
        t.alarm_draft_min = Some(16 * 60);
        assert!(t.alarm_add_from_draft(now));
        assert_eq!(t.alarms.len(), 2);
        assert!(t.alarms[0].at_ms < t.alarms[1].at_ms, "sorted soonest first");
        let first = t.alarms[0].at_ms;
        assert!(t.take_due_alarms(first - 1).is_empty());
        let due = t.take_due_alarms(first);
        assert_eq!(due.len(), 1);
        assert_eq!(t.alarms.len(), 1);
        let left = t.alarms[0].at_ms;
        t.alarm_remove(left);
        assert!(t.alarms.is_empty());
        assert_eq!(alarm_eta_label(0), "now");
        assert_eq!(alarm_eta_label(7 * 60_000), "in 7m");
        assert_eq!(alarm_eta_label((4 * 60 + 12) * 60_000), "in 4h 12m");
    }

    #[test]
    fn normalizes_chat_previews_and_dot_runs() {
        assert_eq!(normalize_notification_text("joc-ul....."), "joc-ul");
        assert_eq!(normalize_notification_text("a...b"), "a…b");
        assert_eq!(
            normalize_notification_text("line1\r\nline2"),
            "line1\nline2"
        );
        assert_eq!(
            normalize_notification_text("too    many   spaces"),
            "too many spaces"
        );
        assert_eq!(normalize_notification_text("end…"), "end");
    }

    #[test]
    fn monitor_window_states_are_strictly_isolated_per_monitor_key() {
        let mut s = SharedState::new(AppConfig::default());
        let mon1 = (-2560i64) << 32;
        let mon2 = 0i64;
        assert!(s.update_monitor_states(vec![
            MonitorWindowState {
                monitor_key: mon1,
                fullscreen: true,
                maximized: false,
                gaming_fullscreen: true,
            },
            MonitorWindowState {
                monitor_key: mon2,
                fullscreen: false,
                maximized: true,
                gaming_fullscreen: false,
            },
        ]));

        // Monitor 1 has a 3D fullscreen game; Monitor 2 must NEVER inherit gaming or fullscreen.
        let st1 = s.monitor_state(mon1);
        let st2 = s.monitor_state(mon2);
        assert!(st1.fullscreen && st1.gaming_fullscreen && !st1.maximized);
        assert!(!st2.fullscreen && !st2.gaming_fullscreen && st2.maximized);

        // Hover / expanded states are also tracked independently per monitor.
        s.set_island_hovered_for(mon1, true);
        s.set_island_hovered_for(mon2, false);
        assert!(s.island_hovered);
        s.set_island_hovered_for(mon1, false);
        assert!(!s.island_hovered);
    }

    #[test]
    fn notification_does_not_expire_while_island_hovered() {
        use super::NoticeKind;
        use std::time::{Duration, Instant};

        let mut s = SharedState::new(AppConfig::default());
        s.push_notification(
            "Telegram",
            "Team Chat",
            "Long message body",
            NoticeKind::Notification,
        );
        assert!(s.active_notice.is_some());

        // Force notice past its expiration deadline
        if let Some(ref mut n) = s.active_notice {
            n.expires_at = Instant::now() - Duration::from_secs(5);
        }

        // Hovering any monitor pauses auto-dismiss for NoticeKind::Notification
        s.set_island_hovered_for(0, true);
        assert!(!s.expire_notice_if_needed());
        assert!(s.active_notice.is_some());

        // Unhovering allows normal expiration
        s.set_island_hovered_for(0, false);
        assert!(s.expire_notice_if_needed());
        assert!(s.active_notice.is_none());
    }

    #[test]
    fn seed_notification_history_populates_without_popup_and_deduplicates() {
        use super::{NoticeKind, NotificationItem};

        let mut s = SharedState::new(AppConfig::default());
        s.dirty_island = false;

        let make_item = |app: &str, title: &str, body: &str, ts: &str| NotificationItem {
            id: 0,
            app: app.to_string(),
            title: title.to_string(),
            body: body.to_string(),
            timestamp: ts.to_string(),
            kind: NoticeKind::Notification,
            accent_color: None,
            activation: None,
        };

        s.seed_notification_history(vec![
            make_item("Telegram", "Sergiu", "Ok", "10:15"),
            make_item("Telegram", "Sergiu", "Ok", "10:15"), // exact duplicate
            make_item("Antigravity", "Build", "Release ready", "09:42"),
        ]);

        assert!(
            s.active_notice.is_none(),
            "seeding history must NOT pop active_notice"
        );
        assert!(s.dirty_island);
        assert_eq!(s.notifications.len(), 2);
        assert_eq!(s.notifications[0].app, "Telegram");
        assert_eq!(s.notifications[1].app, "Antigravity");
        assert_ne!(s.notifications[0].id, s.notifications[1].id);
        assert!(s.notifications[0].id > 0 && s.notifications[1].id > 0);
    }
}
