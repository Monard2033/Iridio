//! Calendar tab: a month grid on the left, the chosen day's events on the
//! right (yours, Windows and .ics), and an editor for your own events with a
//! reminder, repeat and a meeting link (Join).

use chrono::{DateTime, Datelike, Local, NaiveDate, TimeDelta};

use crate::services::calendar::{self, CalendarEvent};
use crate::services::my_events::{self, MyEvent, Repeat};
use crate::theme::{Rgba, SurfacePalette};
use crate::ui::icons::IconId;
use crate::win32::d2d::{Canvas, TextAlign};

use super::tabs_secondary::{draw_icon_pill, draw_icon_text_pill, draw_small_pill};
use super::{is_hovered, push_hit, HitAction, HitRegion, LocalUiView};

/// Event rows visible at once in the day list.
pub(super) const DAY_ROWS: usize = 5;

pub(super) const DURATIONS: [u16; 8] = [15, 30, 45, 60, 90, 120, 180, 240];
pub(super) const REMINDERS: [Option<u16>; 8] = [
    None,
    Some(0),
    Some(5),
    Some(10),
    Some(15),
    Some(30),
    Some(60),
    Some(1440),
];

pub(super) fn duration_label(m: u16) -> String {
    match (m / 60, m % 60) {
        (0, mm) => format!("{mm} min"),
        (h, 0) => format!("{h} h"),
        (h, mm) => format!("{h} h {mm}"),
    }
}

pub(super) fn remind_label(r: Option<u16>) -> String {
    match r {
        None => "No reminder".into(),
        Some(0) => "At start".into(),
        Some(1440) => "1 day before".into(),
        Some(60) => "1 h before".into(),
        Some(m) => format!("{m} min before"),
    }
}

fn hm(min: u16) -> String {
    format!("{:02}:{:02}", min / 60, min % 60)
}

/// A new event on `date`: next full hour today (else 09:00), 1 h, reminder 10 min before.
pub(super) fn new_draft(date: NaiveDate) -> MyEvent {
    let now = Local::now();
    let start = if date == now.date_naive() {
        ((now.hour_u16() + 1).min(23)) * 60
    } else {
        9 * 60
    };
    MyEvent {
        id: 0,
        title: String::new(),
        date,
        start_min: Some(start),
        duration_min: 60,
        remind_min: Some(10),
        repeat: Repeat::Never,
        link: String::new(),
    }
}

trait HourU16 {
    fn hour_u16(&self) -> u16;
}
impl HourU16 for DateTime<Local> {
    fn hour_u16(&self) -> u16 {
        chrono::Timelike::hour(self) as u16
    }
}

/// "Tue 29 Dec · 10:00 · reminder 10 min before".
pub(super) fn saved_summary(d: &MyEvent) -> String {
    let mut s = d.date.format("%a %d %b").to_string();
    match d.start_min {
        Some(m) => s.push_str(&format!(" · {}", hm(m))),
        None => s.push_str(" · All day"),
    }
    if d.repeat != Repeat::Never {
        s.push_str(&format!(" · {}", d.repeat.label().to_lowercase()));
    }
    if d.remind_min.is_some() {
        s.push_str(&format!(" · reminder {}", remind_label(d.remind_min).to_lowercase()));
    }
    s
}

/// One event shown in the day list.
pub(super) struct DayRow {
    pub own_id: Option<u64>,
    pub ev: CalendarEvent,
    pub repeat: Repeat,
    pub remind: Option<u16>,
    pub link: Option<String>,
}

/// The day's events: your own (editable) and Windows / .ics ones.
pub(super) fn day_rows(d: NaiveDate) -> Vec<DayRow> {
    let mut rows: Vec<DayRow> = my_events::all()
        .into_iter()
        .filter(|e| e.occurs_on(d))
        .filter_map(|e| {
            let occ = e.on(d)?;
            let link = (!e.link.trim().is_empty()).then(|| e.link.trim().to_string());
            Some(DayRow {
                own_id: Some(e.id),
                ev: occ,
                repeat: e.repeat,
                remind: e.remind_min,
                link,
            })
        })
        .collect();
    for ev in calendar::events_for_day_external(d) {
        let link = my_events::join_link(&ev);
        rows.push(DayRow {
            own_id: None,
            ev,
            repeat: Repeat::Never,
            remind: None,
            link,
        });
    }
    rows.sort_by(|a, b| {
        (!a.ev.all_day, a.ev.start_local).cmp(&(!b.ev.all_day, b.ev.start_local))
    });
    rows
}

/// Which days of the month have at least one event (index = day of month).
fn event_days(year: i32, month: u32) -> [bool; 32] {
    let mut out = [false; 32];
    for ev in calendar::events_for_month(year, month) {
        let start = ev.start_local.date_naive();
        let last = (ev.end_local - TimeDelta::seconds(1)).date_naive().max(start);
        let mut d = start;
        while d <= last {
            if d.year() == year && d.month() == month {
                out[d.day() as usize] = true;
            }
            match d.succ_opt() {
                Some(n) => d = n,
                None => break,
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn draw_accent_pill(
    canvas: &Canvas<'_>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    label: &str,
    scale: f32,
    palette: &SurfacePalette,
    font: &str,
    hover_pos: Option<(f32, f32)>,
    hits: &mut Option<&mut Vec<HitRegion>>,
    action: HitAction,
) {
    let hov = is_hovered(hover_pos, x, y, w, h);
    let r = (h * 0.40).min(10.0 * scale);
    canvas.fill_rounded_rect(
        x,
        y,
        w,
        h,
        r,
        r,
        palette.accent.with_alpha(if hov { 1.0 } else { 0.88 }),
    );
    canvas.draw_text(
        label,
        x + 3.0 * scale,
        y,
        (w - 6.0 * scale).max(4.0),
        h,
        font,
        9.8 * scale,
        true,
        Rgba::WHITE,
        TextAlign::Center,
    );
    push_hit(hits, x, y, w, h, action);
}

#[allow(clippy::too_many_arguments)]
fn draw_input(
    canvas: &Canvas<'_>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    text: &str,
    placeholder: &str,
    focused: bool,
    scale: f32,
    palette: &SurfacePalette,
    font: &str,
    hover_pos: Option<(f32, f32)>,
) {
    let r = 8.0 * scale;
    let hov = is_hovered(hover_pos, x, y, w, h);
    canvas.fill_rounded_rect(
        x,
        y,
        w,
        h,
        r,
        r,
        if focused {
            palette.ink(0.09)
        } else if hov {
            palette.ink(0.07)
        } else {
            palette.ink(0.05)
        },
    );
    canvas.stroke_rounded_rect(
        x,
        y,
        w,
        h,
        r,
        r,
        if focused { 1.2 * scale } else { (0.75 * scale).max(0.5) },
        if focused {
            palette.accent.with_alpha(0.75)
        } else {
            palette.ink(0.14)
        },
    );
    let tx = x + 9.0 * scale;
    let tw = w - 18.0 * scale;
    let fs = 10.0 * scale;
    if text.is_empty() {
        canvas.draw_text(
            placeholder,
            tx,
            y,
            tw,
            h,
            font,
            fs,
            false,
            palette.text_muted,
            TextAlign::Left,
        );
        if focused {
            canvas.draw_line(
                tx - 2.0 * scale,
                y + 6.0 * scale,
                tx - 2.0 * scale,
                y + h - 6.0 * scale,
                1.2 * scale,
                palette.text_primary,
            );
        }
        return;
    }
    // Keep the end of a long text in view.
    let mut shown = text.to_string();
    while shown.chars().count() > 1 {
        let (mw, _) = canvas.measure_text(&shown, font, fs, false, 4000.0, h);
        if mw <= tw - 6.0 * scale {
            break;
        }
        shown = shown.chars().skip(1).collect();
    }
    canvas.draw_text(
        &shown,
        tx,
        y,
        tw,
        h,
        font,
        fs,
        false,
        palette.text_primary,
        TextAlign::Left,
    );
    if focused {
        let (mw, _) = canvas.measure_text(&shown, font, fs, false, 4000.0, h);
        let cx = (tx + mw + 1.0 * scale).min(x + w - 8.0 * scale);
        canvas.draw_line(
            cx,
            y + 6.0 * scale,
            cx,
            y + h - 6.0 * scale,
            1.2 * scale,
            palette.text_primary,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_tab_calendar(
    canvas: &Canvas<'_>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    scale: f32,
    palette: &SurfacePalette,
    font: &str,
    view: &LocalUiView<'_>,
    hover_pos: Option<(f32, f32)>,
    hits: &mut Option<&mut Vec<HitRegion>>,
) {
    let today = Local::now().date_naive();
    let (year, month) = (view.cal_year, view.cal_month);
    let selected = view.cal_selected;

    // ---- Left: month grid ----
    let cell_w = ((w * 0.44) / 7.0).floor();
    let grid_w = cell_w * 7.0;
    let head_h = 22.0 * scale;
    let first = NaiveDate::from_ymd_opt(year, month, 1).unwrap_or(today);
    canvas.draw_text(
        &first.format("%B %Y").to_string(),
        x + 2.0 * scale,
        y,
        grid_w - 96.0 * scale,
        head_h,
        font,
        11.0 * scale,
        true,
        palette.text_primary,
        TextAlign::Left,
    );
    let nav_w = 22.0 * scale;
    let nav_h = 20.0 * scale;
    let today_w = 44.0 * scale;
    let ny = y + (head_h - nav_h) * 0.5;
    let mut nx = x + grid_w - nav_w;
    draw_icon_pill(
        canvas, nx, ny, nav_w, nav_h, IconId::ChevronRight, false, scale, palette, hover_pos,
        hits, HitAction::CalMonth(1),
    );
    nx -= nav_w + 3.0 * scale;
    draw_icon_pill(
        canvas, nx, ny, nav_w, nav_h, IconId::ChevronLeft, false, scale, palette, hover_pos, hits,
        HitAction::CalMonth(-1),
    );
    nx -= today_w + 5.0 * scale;
    let showing_today = today.year() == year && today.month() == month && selected == today;
    draw_small_pill(
        canvas,
        nx,
        ny,
        today_w,
        nav_h,
        "Today",
        showing_today,
        scale,
        palette,
        font,
        hover_pos,
        hits,
        HitAction::CalToday,
    );

    let wd_y = y + head_h + 4.0 * scale;
    let wd_h = 14.0 * scale;
    for (i, lbl) in ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"].iter().enumerate() {
        canvas.draw_text(
            lbl,
            x + i as f32 * cell_w,
            wd_y,
            cell_w,
            wd_h,
            font,
            8.4 * scale,
            true,
            if i >= 5 {
                palette.text_muted
            } else {
                palette.text_secondary
            },
            TextAlign::Center,
        );
    }
    let grid_y = wd_y + wd_h + 2.0 * scale;
    let cell_h = ((y + h - grid_y) / 6.0).min(cell_w).max(18.0 * scale);
    let marks = event_days(year, month);
    let lead = first.weekday().num_days_from_monday() as i64;
    let start = first - TimeDelta::days(lead);
    for i in 0..42i64 {
        let d = start + TimeDelta::days(i);
        let col = (i % 7) as f32;
        let row = (i / 7) as f32;
        let cx0 = x + col * cell_w;
        let cy0 = grid_y + row * cell_h;
        let ccx = cx0 + cell_w * 0.5;
        let ccy = cy0 + cell_h * 0.5;
        let r = (cell_w.min(cell_h) * 0.42).max(6.0 * scale);
        let in_month = d.month() == month;
        let is_sel = d == selected;
        let is_today = d == today;
        let hov = is_hovered(hover_pos, cx0, cy0, cell_w, cell_h);
        if is_sel {
            canvas.fill_circle(ccx, ccy, r, palette.accent);
        } else if hov {
            canvas.fill_circle(ccx, ccy, r, palette.ink(0.09));
        }
        if is_today && !is_sel {
            canvas.stroke_circle(ccx, ccy, r - 0.5 * scale, 1.3 * scale, palette.accent);
        }
        let fg = if is_sel {
            Rgba::WHITE
        } else if !in_month {
            palette.text_muted.with_alpha(0.55)
        } else if is_today {
            palette.accent
        } else {
            palette.text_primary
        };
        canvas.draw_text(
            &d.day().to_string(),
            cx0,
            cy0 - 1.5 * scale,
            cell_w,
            cell_h,
            font,
            9.6 * scale,
            is_sel || is_today,
            fg,
            TextAlign::Center,
        );
        if in_month && marks[d.day() as usize] {
            canvas.fill_circle(
                ccx,
                ccy + r * 0.62,
                (1.6 * scale).max(1.0),
                if is_sel { Rgba::WHITE } else { palette.accent },
            );
        }
        push_hit(hits, cx0, cy0, cell_w, cell_h, HitAction::CalSelectDay(d));
    }

    // Divider
    let div_x = x + grid_w + 8.0 * scale;
    canvas.draw_line(div_x, y + 2.0 * scale, div_x, y + h - 2.0 * scale, (0.75 * scale).max(0.5), palette.ink(0.10));

    let rx = div_x + 9.0 * scale;
    let rw = (x + w - rx).max(60.0);
    match view.cal_draft {
        Some(d) => render_editor(canvas, rx, y, rw, h, scale, palette, font, view, d, hover_pos, hits),
        None => render_day(canvas, rx, y, rw, h, scale, palette, font, view, today, hover_pos, hits),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_day(
    canvas: &Canvas<'_>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    scale: f32,
    palette: &SurfacePalette,
    font: &str,
    view: &LocalUiView<'_>,
    today: NaiveDate,
    hover_pos: Option<(f32, f32)>,
    hits: &mut Option<&mut Vec<HitRegion>>,
) {
    let d = view.cal_selected;
    let head_h = 22.0 * scale;
    let new_w = 84.0 * scale;
    let mut title = d.format("%A, %d %b").to_string();
    if d == today {
        title.push_str(" · Today");
    } else if Some(d) == today.succ_opt() {
        title.push_str(" · Tomorrow");
    }
    let rows = day_rows(d);
    let page_w = if rows.len() > DAY_ROWS { 50.0 * scale } else { 0.0 };
    canvas.draw_text(
        &title,
        x,
        y,
        w - new_w - page_w - 8.0 * scale,
        head_h,
        font,
        11.0 * scale,
        true,
        palette.text_primary,
        TextAlign::Left,
    );
    draw_accent_pill(
        canvas,
        x + w - new_w,
        y + 1.0 * scale,
        new_w,
        head_h - 2.0 * scale,
        "+ New event",
        scale,
        palette,
        font,
        hover_pos,
        hits,
        HitAction::CalNewEvent,
    );
    if page_w > 0.0 {
        let pw = 22.0 * scale;
        let py = y + 1.0 * scale;
        let px = x + w - new_w - 6.0 * scale - pw;
        draw_icon_pill(
            canvas, px, py, pw, head_h - 2.0 * scale, IconId::ChevronRight, false, scale, palette,
            hover_pos, hits, HitAction::CalPage(1),
        );
        draw_icon_pill(
            canvas, px - pw - 3.0 * scale, py, pw, head_h - 2.0 * scale, IconId::ChevronLeft,
            false, scale, palette, hover_pos, hits, HitAction::CalPage(-1),
        );
    }

    let list_y = y + head_h + 6.0 * scale;
    if rows.is_empty() {
        canvas.draw_text(
            "No events this day",
            x,
            list_y + 30.0 * scale,
            w,
            18.0 * scale,
            font,
            10.5 * scale,
            true,
            palette.text_secondary,
            TextAlign::Center,
        );
        canvas.draw_text(
            "Press + New event to add one with a reminder.",
            x,
            list_y + 50.0 * scale,
            w,
            16.0 * scale,
            font,
            9.0 * scale,
            false,
            palette.text_muted,
            TextAlign::Center,
        );
        canvas.draw_text(
            "Your events also show in the taskbar calendar.",
            x,
            list_y + 66.0 * scale,
            w,
            16.0 * scale,
            font,
            9.0 * scale,
            false,
            palette.text_muted,
            TextAlign::Center,
        );
        return;
    }

    let now = Local::now();
    let gap = 4.0 * scale;
    let row_h = (((y + h) - list_y - gap * (DAY_ROWS as f32 - 1.0)) / DAY_ROWS as f32)
        .clamp(28.0 * scale, 36.0 * scale);
    let start = view.cal_offset.min(rows.len().saturating_sub(DAY_ROWS));
    for (slot, r) in rows.iter().skip(start).take(DAY_ROWS).enumerate() {
        let ry = list_y + slot as f32 * (row_h + gap);
        let hov = is_hovered(hover_pos, x, ry, w, row_h);
        let ended = r.ev.end_local <= now;
        let live = !ended && r.ev.start_local - TimeDelta::minutes(10) <= now && !r.ev.all_day;
        canvas.fill_rounded_rect(
            x,
            ry,
            w,
            row_h,
            8.0 * scale,
            8.0 * scale,
            if live {
                palette.accent.with_alpha(0.14)
            } else if hov && r.own_id.is_some() {
                palette.ink(0.08)
            } else {
                palette.ink(0.04)
            },
        );
        let bar = if r.own_id.is_some() {
            palette.accent
        } else {
            palette.ink(0.35)
        };
        canvas.fill_rounded_rect(
            x + 4.0 * scale,
            ry + 6.0 * scale,
            3.0 * scale,
            row_h - 12.0 * scale,
            1.5 * scale,
            1.5 * scale,
            if ended { bar.with_alpha(0.4) } else { bar },
        );
        if let Some(id) = r.own_id {
            push_hit(hits, x, ry, w, row_h, HitAction::CalEditEvent(id));
        }

        // Right buttons
        let bh = 22.0 * scale;
        let by = ry + (row_h - bh) * 0.5;
        let mut right = x + w - 5.0 * scale;
        if let Some(id) = r.own_id {
            right -= bh;
            draw_icon_pill(
                canvas, right, by, bh, bh, IconId::Trash, false, scale, palette, hover_pos, hits,
                HitAction::CalDeleteEvent(id),
            );
        }
        if let (Some(link), false) = (&r.link, ended) {
            let jw = 44.0 * scale;
            right -= jw + 4.0 * scale;
            if live {
                draw_accent_pill(
                    canvas, right, by, jw, bh, "Join", scale, palette, font, hover_pos, hits,
                    HitAction::CalJoin(link.clone()),
                );
            } else {
                draw_small_pill(
                    canvas, right, by, jw, bh, "Join", false, scale, palette, font, hover_pos,
                    hits, HitAction::CalJoin(link.clone()),
                );
            }
        }

        // Text
        let tx = x + 13.0 * scale;
        let tw = (right - tx - 6.0 * scale).max(30.0);
        let time = if r.ev.all_day {
            "All day".to_string()
        } else {
            format!(
                "{} – {}",
                r.ev.start_local.format("%H:%M"),
                r.ev.end_local.format("%H:%M")
            )
        };
        let mut sub = time;
        if r.own_id.is_some() {
            if r.repeat != Repeat::Never {
                sub.push_str(&format!(" · {}", r.repeat.label()));
            }
            if r.remind.is_some() {
                sub.push_str(&format!(" · 🔔 {}", remind_label(r.remind)));
            }
        } else {
            sub.push_str(" · Windows calendar");
        }
        canvas.draw_text(
            &r.ev.title,
            tx,
            ry + 2.0 * scale,
            tw,
            row_h * 0.55,
            font,
            10.0 * scale,
            live,
            if ended {
                palette.text_muted
            } else {
                palette.text_primary
            },
            TextAlign::Left,
        );
        canvas.draw_text(
            &sub,
            tx,
            ry + row_h * 0.50,
            tw,
            row_h * 0.44,
            font,
            8.4 * scale,
            false,
            if live {
                palette.accent
            } else {
                palette.text_secondary
            },
            TextAlign::Left,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn render_editor(
    canvas: &Canvas<'_>,
    x: f32,
    y: f32,
    w: f32,
    _h: f32,
    scale: f32,
    palette: &SurfacePalette,
    font: &str,
    view: &LocalUiView<'_>,
    d: &MyEvent,
    hover_pos: Option<(f32, f32)>,
    hits: &mut Option<&mut Vec<HitRegion>>,
) {
    let head_h = 22.0 * scale;
    let heading = if d.id == 0 { "New event" } else { "Edit event" };
    let (hw, _) = canvas.measure_text(heading, font, 11.0 * scale, true, w, head_h);
    canvas.draw_text(
        heading,
        x,
        y,
        w,
        head_h,
        font,
        11.0 * scale,
        true,
        palette.text_primary,
        TextAlign::Left,
    );
    canvas.draw_text(
        &format!("· {}  (click a day to move it)", d.date.format("%a %d %b %Y")),
        x + hw + 6.0 * scale,
        y,
        (w - hw - 6.0 * scale).max(10.0),
        head_h,
        font,
        9.0 * scale,
        false,
        palette.text_secondary,
        TextAlign::Left,
    );

    // Title
    let in_h = 26.0 * scale;
    let ty = y + head_h + 6.0 * scale;
    draw_input(
        canvas,
        x,
        ty,
        w,
        in_h,
        &d.title,
        "Event title, e.g. Call with Mihail",
        view.cal_focus == Some(0),
        scale,
        palette,
        font,
        hover_pos,
    );
    push_hit(hits, x, ty, w, in_h, HitAction::CalFocus(0));

    // Time: [−1h][−15] 10:00 [+15][+1h]   [All day]
    let row_h = 22.0 * scale;
    let ry = ty + in_h + 6.0 * scale;
    let bw = 30.0 * scale;
    let val_w = 50.0 * scale;
    let mut cx = x;
    for (lbl, delta) in [("−1h", -60), ("−15", -15)] {
        draw_small_pill(
            canvas, cx, ry, bw, row_h, lbl, false, scale, palette, font, hover_pos, hits,
            HitAction::CalTimeAdjust(delta),
        );
        cx += bw + 3.0 * scale;
    }
    let all_day = d.start_min.is_none();
    canvas.fill_rounded_rect(cx, ry, val_w, row_h, 7.0 * scale, 7.0 * scale, palette.ink(0.08));
    canvas.draw_text(
        &match d.start_min {
            Some(m) => hm(m),
            None => "All day".into(),
        },
        cx,
        ry,
        val_w,
        row_h,
        font,
        11.0 * scale,
        true,
        if all_day {
            palette.text_secondary
        } else {
            palette.text_primary
        },
        TextAlign::Center,
    );
    cx += val_w + 3.0 * scale;
    for (lbl, delta) in [("+15", 15), ("+1h", 60)] {
        draw_small_pill(
            canvas, cx, ry, bw, row_h, lbl, false, scale, palette, font, hover_pos, hits,
            HitAction::CalTimeAdjust(delta),
        );
        cx += bw + 3.0 * scale;
    }
    let ad_w = (x + w - cx - 4.0 * scale).clamp(40.0 * scale, 60.0 * scale);
    draw_small_pill(
        canvas,
        x + w - ad_w,
        ry,
        ad_w,
        row_h,
        "All day",
        all_day,
        scale,
        palette,
        font,
        hover_pos,
        hits,
        HitAction::CalToggleAllDay,
    );

    // Duration · Reminder · Repeat (each opens a menu)
    let oy = ry + row_h + 6.0 * scale;
    let gap = 4.0 * scale;
    let ow = (w - gap * 2.0) / 3.0;
    let dur = if all_day {
        "All day".to_string()
    } else {
        duration_label(d.duration_min)
    };
    draw_icon_text_pill(
        canvas, x, oy, ow, row_h, IconId::Clock, &dur, false, scale, palette, font, hover_pos,
        hits, HitAction::CalDurationMenu,
    );
    draw_icon_text_pill(
        canvas,
        x + ow + gap,
        oy,
        ow,
        row_h,
        IconId::Bell,
        &remind_label(d.remind_min),
        d.remind_min.is_some(),
        scale,
        palette,
        font,
        hover_pos,
        hits,
        HitAction::CalRemindMenu,
    );
    draw_icon_text_pill(
        canvas,
        x + (ow + gap) * 2.0,
        oy,
        ow,
        row_h,
        IconId::Restart,
        d.repeat.label(),
        d.repeat != Repeat::Never,
        scale,
        palette,
        font,
        hover_pos,
        hits,
        HitAction::CalRepeatMenu,
    );

    // Meeting link
    let ly = oy + row_h + 6.0 * scale;
    let paste_w = 50.0 * scale;
    let lw = w - paste_w - 5.0 * scale;
    draw_input(
        canvas,
        x,
        ly,
        lw,
        in_h,
        &d.link,
        "Meeting link (Teams, Zoom, Meet) — optional",
        view.cal_focus == Some(1),
        scale,
        palette,
        font,
        hover_pos,
    );
    push_hit(hits, x, ly, lw, in_h, HitAction::CalFocus(1));
    draw_small_pill(
        canvas,
        x + lw + 5.0 * scale,
        ly,
        paste_w,
        in_h,
        "Paste",
        false,
        scale,
        palette,
        font,
        hover_pos,
        hits,
        HitAction::CalPasteLink,
    );

    // Save · Cancel · Delete
    let by = ly + in_h + 8.0 * scale;
    let bh = 24.0 * scale;
    let save_w = 70.0 * scale;
    draw_accent_pill(
        canvas, x, by, save_w, bh, "Save", scale, palette, font, hover_pos, hits,
        HitAction::CalSave,
    );
    let cancel_w = 62.0 * scale;
    draw_small_pill(
        canvas,
        x + save_w + 6.0 * scale,
        by,
        cancel_w,
        bh,
        "Cancel",
        false,
        scale,
        palette,
        font,
        hover_pos,
        hits,
        HitAction::CalCancel,
    );
    if d.id != 0 {
        let del_w = 62.0 * scale;
        draw_small_pill(
            canvas,
            x + w - del_w,
            by,
            del_w,
            bh,
            "Delete",
            false,
            scale,
            palette,
            font,
            hover_pos,
            hits,
            HitAction::CalDeleteEvent(d.id),
        );
    }

    // What will happen, in words
    let hint_y = by + bh + 5.0 * scale;
    let hint = match (d.remind_min, d.start_min) {
        (Some(before), Some(m)) => {
            let at = (i32::from(m) - i32::from(before)).rem_euclid(24 * 60) as u16;
            let day_note = if i32::from(m) < i32::from(before) {
                " the day before"
            } else {
                ""
            };
            format!("The island rings at {}{day_note} · Enter saves · Tab next field", hm(at))
        }
        (Some(before), None) => format!(
            "The island rings {} the day starts · Enter saves",
            if before == 0 {
                "when".to_string()
            } else {
                format!("{} before", remind_label(Some(before)).trim_end_matches(" before"))
            }
        ),
        (None, _) => "No reminder · Enter saves · Tab next field".to_string(),
    };
    canvas.draw_text(
        &hint,
        x,
        hint_y,
        w,
        14.0 * scale,
        font,
        8.4 * scale,
        false,
        palette.text_muted,
        TextAlign::Left,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_read_well() {
        assert_eq!(duration_label(30), "30 min");
        assert_eq!(duration_label(60), "1 h");
        assert_eq!(duration_label(90), "1 h 30");
        assert_eq!(remind_label(None), "No reminder");
        assert_eq!(remind_label(Some(10)), "10 min before");
        let d = MyEvent {
            id: 0,
            title: "Call".into(),
            date: NaiveDate::from_ymd_opt(2026, 12, 29).unwrap(),
            start_min: Some(20 * 60),
            duration_min: 30,
            remind_min: Some(10),
            repeat: Repeat::Weekly,
            link: String::new(),
        };
        assert_eq!(
            saved_summary(&d),
            "Tue 29 Dec · 20:00 · every week · reminder 10 min before"
        );
    }
}
