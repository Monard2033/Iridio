//! Notes → Tasks: an input box, the open / done count, and the task rows
//! with a checkbox, reminder, +10 min for a due task, and delete.

use crate::theme::{Rgba, SurfacePalette};
use crate::ui::icons::{self, IconId};
use crate::win32::d2d::{Canvas, TextAlign};

use super::tabs_secondary::{draw_icon_pill, draw_small_pill};
use super::{is_hovered, push_hit, HitAction, HitRegion, LocalUiView, RenderSnapshot};

/// Task rows visible at once.
pub(super) const TASK_ROWS: usize = 4;

#[allow(clippy::too_many_arguments)]
pub(super) fn render_tasks_view(
    canvas: &Canvas<'_>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    scale: f32,
    state: &RenderSnapshot,
    palette: &SurfacePalette,
    font: &str,
    view: &LocalUiView<'_>,
    seg_x: f32,
    hover_pos: Option<(f32, f32)>,
    hits: &mut Option<&mut Vec<HitRegion>>,
) {
    let hairline = (0.75 * scale).max(0.5);
    let now = chrono::Local::now();
    let now_ms = now.timestamp_millis();
    let amber = if palette.is_light {
        Rgba::from_hex(0xD97706)
    } else {
        Rgba::from_hex(0xF59E0B)
    };
    let tasks = &state.tasks;
    let open = tasks.open_count();
    let done = tasks.items.len() - open;
    let due = tasks.items.iter().filter(|t| !t.done && t.due_since_ms.is_some()).count();

    // Title row (left of the Notes | Tasks | Snippets toggle)
    let tab_h = 22.0 * scale;
    let title = if due > 0 {
        format!("Tasks · {due} due")
    } else {
        "Tasks".to_string()
    };
    canvas.draw_text(
        &title,
        x,
        y,
        (seg_x - x - 8.0 * scale).max(40.0),
        tab_h,
        font,
        11.0 * scale,
        true,
        if due > 0 { amber } else { palette.text_primary },
        TextAlign::Left,
    );

    // Input row: [ Add a task and press Enter ] [Add] [Paste]
    let in_y = y + tab_h + 6.0 * scale;
    let in_h = 26.0 * scale;
    let add_w = 50.0 * scale;
    let paste_w = 58.0 * scale;
    let gap = 6.0 * scale;
    let box_w = (w - add_w - paste_w - gap * 2.0).max(80.0);
    let focused = view.task_input_focused;
    let box_hov = is_hovered(hover_pos, x, in_y, box_w, in_h);
    let r = 8.0 * scale;
    canvas.fill_rounded_rect(
        x,
        in_y,
        box_w,
        in_h,
        r,
        r,
        if focused {
            palette.ink(0.09)
        } else if box_hov {
            palette.ink(0.07)
        } else {
            palette.ink(0.05)
        },
    );
    canvas.stroke_rounded_rect(
        x,
        in_y,
        box_w,
        in_h,
        r,
        r,
        if focused { 1.2 * scale } else { hairline },
        if focused {
            palette.accent.with_alpha(0.75)
        } else {
            palette.ink(0.14)
        },
    );
    let text_x = x + 10.0 * scale;
    let text_w = box_w - 20.0 * scale;
    let fs = 10.0 * scale;
    if view.task_input.is_empty() {
        canvas.draw_text(
            if focused {
                "Type a task, Enter adds it · Ctrl+V pastes a list"
            } else {
                "Add a task and press Enter"
            },
            text_x,
            in_y,
            text_w,
            in_h,
            font,
            fs,
            false,
            palette.text_muted,
            TextAlign::Left,
        );
    } else {
        // Keep the end of a long line in view.
        let mut shown: String = view.task_input.to_string();
        while shown.chars().count() > 1 {
            let (tw, _) = canvas.measure_text(&shown, font, fs, false, 4000.0, in_h);
            if tw <= text_w - 6.0 * scale {
                break;
            }
            shown = shown.chars().skip(1).collect();
        }
        canvas.draw_text(
            &shown,
            text_x,
            in_y,
            text_w,
            in_h,
            font,
            fs,
            false,
            palette.text_primary,
            TextAlign::Left,
        );
        if focused {
            let (tw, _) = canvas.measure_text(&shown, font, fs, false, 4000.0, in_h);
            let cx = (text_x + tw + 1.0 * scale).min(x + box_w - 8.0 * scale);
            {
                canvas.draw_line(
                    cx,
                    in_y + 6.0 * scale,
                    cx,
                    in_y + in_h - 6.0 * scale,
                    1.2 * scale,
                    palette.text_primary,
                );
            }
        }
    }
    if focused && view.task_input.is_empty() {
        canvas.draw_line(
            text_x - 2.0 * scale,
            in_y + 6.0 * scale,
            text_x - 2.0 * scale,
            in_y + in_h - 6.0 * scale,
            1.2 * scale,
            palette.text_primary,
        );
    }
    push_hit(hits, x, in_y, box_w, in_h, HitAction::FocusTaskInput);
    draw_small_pill(
        canvas,
        x + box_w + gap,
        in_y,
        add_w,
        in_h,
        "Add",
        !view.task_input.trim().is_empty(),
        scale,
        palette,
        font,
        hover_pos,
        hits,
        HitAction::AddTaskFromInput,
    );
    draw_small_pill(
        canvas,
        x + box_w + gap * 2.0 + add_w,
        in_y,
        paste_w,
        in_h,
        "Paste",
        false,
        scale,
        palette,
        font,
        hover_pos,
        hits,
        HitAction::PasteTasks,
    );

    // Count row: "4 open · 1 done"   [<][>] [Clear done] [Copy]
    let c_y = in_y + in_h + 6.0 * scale;
    let c_h = 18.0 * scale;
    canvas.draw_text(
        &format!("{open} open · {done} done"),
        x + 2.0 * scale,
        c_y,
        w * 0.4,
        c_h,
        font,
        9.0 * scale,
        true,
        palette.text_muted,
        TextAlign::Left,
    );
    let mut rx = x + w;
    if !tasks.items.is_empty() {
        let copy_w = 44.0 * scale;
        rx -= copy_w;
        draw_small_pill(
            canvas, rx, c_y, copy_w, c_h, "Copy", false, scale, palette, font, hover_pos, hits,
            HitAction::CopyTasks,
        );
    }
    if done > 0 {
        let clr_w = 72.0 * scale;
        rx -= clr_w + 6.0 * scale;
        draw_small_pill(
            canvas,
            rx,
            c_y,
            clr_w,
            c_h,
            "Clear done",
            false,
            scale,
            palette,
            font,
            hover_pos,
            hits,
            HitAction::ClearDoneTasks,
        );
    }
    let total = tasks.items.len();
    if total > TASK_ROWS {
        for (i, (icon, d)) in [(IconId::ChevronRight, 1), (IconId::ChevronLeft, -1)]
            .into_iter()
            .enumerate()
        {
            let pw = 24.0 * scale;
            let px = rx - 6.0 * scale - pw * (i as f32 + 1.0) - 3.0 * scale * i as f32;
            draw_icon_pill(
                canvas,
                px,
                c_y,
                pw,
                c_h,
                icon,
                false,
                scale,
                palette,
                hover_pos,
                hits,
                HitAction::TasksPage(d),
            );
        }
    }

    // Task rows
    let list_y = c_y + c_h + 6.0 * scale;
    let list_h = (y + h - list_y).max(0.0);
    if tasks.items.is_empty() {
        canvas.draw_text(
            "No tasks yet — type one above, or paste a whole list",
            x,
            list_y,
            w,
            list_h.min(60.0 * scale),
            font,
            10.0 * scale,
            false,
            palette.text_muted,
            TextAlign::Center,
        );
        return;
    }
    let rgap = 3.0 * scale;
    let row_h = ((list_h - rgap * (TASK_ROWS as f32 - 1.0)) / TASK_ROWS as f32)
        .clamp(24.0 * scale, 32.0 * scale);
    let sorted = tasks.sorted();
    let start = view.tasks_offset.min(total.saturating_sub(TASK_ROWS));
    for (slot, t) in sorted.iter().skip(start).take(TASK_ROWS).enumerate() {
        let ry = list_y + slot as f32 * (row_h + rgap);
        let is_due = !t.done && t.due_since_ms.is_some();
        let row_bg = if is_due {
            amber.with_alpha(0.12)
        } else {
            palette.ink(0.04)
        };
        canvas.fill_rounded_rect(x, ry, w, row_h, 8.0 * scale, 8.0 * scale, row_bg);
        canvas.stroke_rounded_rect(
            x,
            ry,
            w,
            row_h,
            8.0 * scale,
            8.0 * scale,
            hairline,
            if is_due {
                amber.with_alpha(0.45)
            } else {
                palette.ink(0.08)
            },
        );

        // Checkbox
        let cb = 15.0 * scale;
        let cbx = x + 9.0 * scale;
        let cby = ry + (row_h - cb) * 0.5;
        let cb_hov = is_hovered(hover_pos, x, ry, cbx + cb + 6.0 * scale - x, row_h);
        if t.done {
            canvas.fill_rounded_rect(cbx, cby, cb, cb, 4.0 * scale, 4.0 * scale, palette.accent);
            let s = cb;
            canvas.draw_line(
                cbx + s * 0.24,
                cby + s * 0.52,
                cbx + s * 0.43,
                cby + s * 0.70,
                1.6 * scale,
                Rgba::WHITE,
            );
            canvas.draw_line(
                cbx + s * 0.43,
                cby + s * 0.70,
                cbx + s * 0.77,
                cby + s * 0.32,
                1.6 * scale,
                Rgba::WHITE,
            );
        } else {
            canvas.stroke_rounded_rect(
                cbx,
                cby,
                cb,
                cb,
                4.0 * scale,
                4.0 * scale,
                1.2 * scale,
                if cb_hov {
                    palette.accent
                } else {
                    palette.ink(0.40)
                },
            );
        }
        push_hit(hits, x, ry, cbx + cb + 6.0 * scale - x, row_h, HitAction::ToggleTask(t.id));

        // Right-side buttons: [+10 min] [bell] [trash]
        let bsz = 22.0 * scale;
        let by = ry + (row_h - bsz) * 0.5;
        let mut right = x + w - 5.0 * scale;
        right -= bsz;
        draw_icon_pill(
            canvas,
            right,
            by,
            bsz,
            bsz,
            IconId::Trash,
            false,
            scale,
            palette,
            hover_pos,
            hits,
            HitAction::DeleteTask(t.id),
        );
        if !t.done {
            right -= bsz + 4.0 * scale;
            draw_icon_pill(
                canvas,
                right,
                by,
                bsz,
                bsz,
                IconId::Bell,
                t.remind_at_ms.is_some(),
                scale,
                palette,
                hover_pos,
                hits,
                HitAction::TaskReminderMenu(t.id),
            );
        }
        if is_due {
            let sw = 56.0 * scale;
            right -= sw + 4.0 * scale;
            draw_small_pill(
                canvas,
                right,
                by,
                sw,
                bsz,
                "+10 min",
                true,
                scale,
                palette,
                font,
                hover_pos,
                hits,
                HitAction::SnoozeTask(t.id),
            );
        }

        // Text (and reminder line under it)
        let tx = cbx + cb + 9.0 * scale;
        let tw = (right - tx - 6.0 * scale).max(30.0);
        let sub: Option<(String, Rgba)> = if t.done {
            None
        } else if is_due {
            Some(("Due now".to_string(), amber))
        } else {
            t.remind_at_ms.map(|at| {
                let left = crate::state::alarm_eta_label(at - now_ms);
                (
                    format!("{} · {left}", crate::services::tasks::when_label(at, now)),
                    palette.text_secondary,
                )
            })
        };
        let text_col = if t.done {
            palette.text_muted
        } else {
            palette.text_primary
        };
        let tfs = 10.0 * scale;
        let (line_y, line_h) = if sub.is_some() {
            (ry + 2.0 * scale, row_h * 0.55)
        } else {
            (ry, row_h)
        };
        canvas.draw_text(
            &t.text, tx, line_y, tw, line_h, font, tfs, false, text_col, TextAlign::Left,
        );
        if t.done {
            let (mw, _) = canvas.measure_text(&t.text, font, tfs, false, tw, line_h);
            let sy = line_y + line_h * 0.5 + 0.5 * scale;
            canvas.draw_line(tx, sy, tx + mw.min(tw), sy, 1.0 * scale, palette.text_muted);
        }
        if let Some((label, col)) = sub {
            icons::draw_icon(
                canvas,
                IconId::Bell,
                tx + 5.0 * scale,
                ry + row_h * 0.72,
                9.0 * scale,
                col,
                1.0 * scale,
            );
            canvas.draw_text(
                &label,
                tx + 12.0 * scale,
                ry + row_h * 0.5,
                tw - 12.0 * scale,
                row_h * 0.46,
                font,
                8.4 * scale,
                is_due,
                col,
                TextAlign::Left,
            );
        }
    }
}
