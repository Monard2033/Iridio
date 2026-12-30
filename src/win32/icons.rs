//! Sharp icons: high-resolution sources and quality resampling.
//!
//! `HICON`s from a window or `SHGFI_LARGEICON` are 32 px; drawn on a 125–200 %
//! display they were stretched and looked soft. Here icons come from the
//! shell's 256 px ("jumbo") image list, are reduced once to a compact master,
//! and are resampled to the exact pixel size they are drawn at.

use std::ffi::c_void;
use std::mem::size_of;

use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Shell::{
    SHGetFileInfoW, SHGetImageList, SHFILEINFOW, SHGFI_PIDL, SHGFI_SYSICONINDEX, SHIL_JUMBO,
};
use windows::Win32::UI::WindowsAndMessaging::DestroyIcon;

use crate::win32::taskbar_ctrl::hicon_to_rgba32;
use crate::win32::to_wide;

/// Straight-alpha RGBA8: width, height, pixels.
pub type Icon = (u32, u32, Vec<u8>);

/// Side of the stored master. Enough for a 60 px bar at 150 %; 16 KB per icon.
pub const MASTER_PX: u32 = 64;

/// Best icon the shell has for a file path (exe, shortcut, document, folder),
/// without the shortcut arrow. `None` when the shell has nothing better than
/// what the caller already gets from `SHGFI_LARGEICON`.
pub fn hires_for_path(path: &str) -> Option<Icon> {
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    let wide = to_wide(path);
    unsafe {
        let mut info = SHFILEINFOW::default();
        let ok = SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX,
        );
        if ok == 0 {
            return None;
        }
        jumbo_icon(info.iIcon)
    }
}

/// Same, for a shell item given as an absolute PIDL (packaged apps).
///
/// # Safety
/// `pidl` must be a valid absolute item id list.
pub unsafe fn hires_for_pidl(pidl: *const c_void) -> Option<Icon> {
    let mut info = SHFILEINFOW::default();
    let ok = SHGetFileInfoW(
        PCWSTR(pidl as *const u16),
        FILE_ATTRIBUTE_NORMAL,
        Some(&mut info),
        size_of::<SHFILEINFOW>() as u32,
        SHGFI_PIDL | SHGFI_SYSICONINDEX,
    );
    if ok == 0 {
        return None;
    }
    jumbo_icon(info.iIcon)
}

unsafe fn jumbo_icon(index: i32) -> Option<Icon> {
    let list: IImageList = SHGetImageList(SHIL_JUMBO as i32).ok()?;
    let hicon = list.GetIcon(index, ILD_TRANSPARENT.0).ok()?;
    if hicon.0.is_null() {
        return None;
    }
    let raw = hicon_to_rgba32(hicon);
    let _ = DestroyIcon(hicon);
    let (w, h, px) = raw?;
    Some(to_master(w, h, &px))
}

/// Reduce a jumbo image to the stored master.
///
/// An icon with no 256 px frame comes back as its 48 px picture in the
/// top-left corner of an empty 256 px canvas: cut that picture out instead of
/// shrinking the mostly empty canvas.
fn to_master(w: u32, h: u32, px: &[u8]) -> Icon {
    let (mut cw, mut ch) = (w, h);
    if let Some((_, _, right, bottom)) = alpha_bounds(w, h, px) {
        let extent = right.max(bottom);
        if w >= 128 && extent * 2 <= w {
            let side = [16u32, 20, 24, 32, 40, 48, 60, 64, 72, 96, 120, 128]
                .into_iter()
                .find(|s| *s >= extent)
                .unwrap_or(extent);
            cw = side.min(w);
            ch = side.min(h);
        }
    }
    let cropped: Vec<u8> = if cw == w && ch == h {
        px.to_vec()
    } else {
        let mut out = Vec::with_capacity((cw * ch * 4) as usize);
        for y in 0..ch as usize {
            let row = y * w as usize * 4;
            out.extend_from_slice(&px[row..row + cw as usize * 4]);
        }
        out
    };
    if cw > MASTER_PX || ch > MASTER_PX {
        let scale = MASTER_PX as f32 / cw.max(ch) as f32;
        let (tw, th) = (
            ((cw as f32 * scale).round() as u32).max(1),
            ((ch as f32 * scale).round() as u32).max(1),
        );
        (tw, th, resample(&cropped, cw, ch, tw, th))
    } else {
        (cw, ch, cropped)
    }
}

/// Bounding box of the visible pixels: left, top, right, bottom (exclusive).
fn alpha_bounds(w: u32, h: u32, px: &[u8]) -> Option<(u32, u32, u32, u32)> {
    let (mut l, mut t, mut r, mut b) = (u32::MAX, u32::MAX, 0u32, 0u32);
    for y in 0..h {
        let row = (y * w * 4) as usize;
        for x in 0..w {
            if px[row + x as usize * 4 + 3] > 8 {
                l = l.min(x);
                t = t.min(y);
                r = r.max(x + 1);
                b = b.max(y + 1);
            }
        }
    }
    (r > l && b > t).then_some((l, t, r, b))
}

/// Resample straight-alpha RGBA to `dw` x `dh`. Shrinking averages every
/// source pixel under each destination pixel (no shimmer, no lost detail);
/// enlarging uses a Catmull-Rom cubic, which keeps edges crisper than the
/// linear stretch the GPU does. Works on premultiplied colour so transparent
/// pixels never bleed a dark fringe.
pub fn resample(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let (sw_u, sh_u, dw_u, dh_u) = (sw as usize, sh as usize, dw as usize, dh as usize);
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src.len() < sw_u * sh_u * 4 {
        return vec![0; dw_u * dh_u * 4];
    }
    if sw == dw && sh == dh {
        return src[..sw_u * sh_u * 4].to_vec();
    }
    // Premultiplied float planes.
    let mut pm = vec![0f32; sw_u * sh_u * 4];
    for (s, d) in src.chunks_exact(4).zip(pm.chunks_exact_mut(4)) {
        let a = s[3] as f32 / 255.0;
        d[0] = s[0] as f32 * a;
        d[1] = s[1] as f32 * a;
        d[2] = s[2] as f32 * a;
        d[3] = s[3] as f32;
    }
    // Separable: horizontal pass into `mid`, then vertical.
    let wx = axis_weights(sw_u, dw_u);
    let wy = axis_weights(sh_u, dh_u);
    let mut mid = vec![0f32; dw_u * sh_u * 4];
    for y in 0..sh_u {
        for (x, taps) in wx.iter().enumerate() {
            let mut acc = [0f32; 4];
            for &(sx, wgt) in taps {
                let p = (y * sw_u + sx) * 4;
                for c in 0..4 {
                    acc[c] += pm[p + c] * wgt;
                }
            }
            let o = (y * dw_u + x) * 4;
            mid[o..o + 4].copy_from_slice(&acc);
        }
    }
    let mut out = vec![0u8; dw_u * dh_u * 4];
    for (y, taps) in wy.iter().enumerate() {
        for x in 0..dw_u {
            let mut acc = [0f32; 4];
            for &(sy, wgt) in taps {
                let p = (sy * dw_u + x) * 4;
                for c in 0..4 {
                    acc[c] += mid[p + c] * wgt;
                }
            }
            let a = acc[3].clamp(0.0, 255.0);
            let o = (y * dw_u + x) * 4;
            if a > 0.5 {
                let inv = 255.0 / a;
                out[o] = (acc[0] * inv).round().clamp(0.0, 255.0) as u8;
                out[o + 1] = (acc[1] * inv).round().clamp(0.0, 255.0) as u8;
                out[o + 2] = (acc[2] * inv).round().clamp(0.0, 255.0) as u8;
                out[o + 3] = a.round() as u8;
            }
        }
    }
    out
}

/// For each destination index: the source indices it reads and their weights
/// (weights sum to 1).
fn axis_weights(src: usize, dst: usize) -> Vec<Vec<(usize, f32)>> {
    let ratio = src as f32 / dst as f32;
    let mut all = Vec::with_capacity(dst);
    for d in 0..dst {
        let mut taps: Vec<(usize, f32)> = Vec::new();
        if ratio >= 1.0 {
            // Box filter over the exact span this pixel covers.
            let (a, b) = (d as f32 * ratio, (d + 1) as f32 * ratio);
            let first = a.floor() as usize;
            let last = (b.ceil() as usize).min(src);
            for s in first..last {
                let cover = (b.min((s + 1) as f32) - a.max(s as f32)).max(0.0);
                if cover > 0.0 {
                    taps.push((s, cover));
                }
            }
        } else {
            // Catmull-Rom over the four nearest source pixels.
            let c = (d as f32 + 0.5) * ratio - 0.5;
            let base = c.floor();
            for k in -1i32..=2 {
                let s = (base as i32 + k).clamp(0, src as i32 - 1) as usize;
                let wgt = catmull_rom(c - (base + k as f32));
                if wgt != 0.0 {
                    match taps.iter_mut().find(|t| t.0 == s) {
                        Some(t) => t.1 += wgt,
                        None => taps.push((s, wgt)),
                    }
                }
            }
        }
        let sum: f32 = taps.iter().map(|t| t.1).sum();
        if sum.abs() > 1e-6 {
            for t in &mut taps {
                t.1 /= sum;
            }
        } else {
            let nearest = (((d as f32 + 0.5) * ratio) as usize).min(src - 1);
            taps = vec![(nearest, 1.0)];
        }
        all.push(taps);
    }
    all
}

fn catmull_rom(x: f32) -> f32 {
    let x = x.abs();
    if x < 1.0 {
        1.5 * x * x * x - 2.5 * x * x + 1.0
    } else if x < 2.0 {
        -0.5 * x * x * x + 2.5 * x * x - 4.0 * x + 2.0
    } else {
        0.0
    }
}

/// Do two icons show the same picture? Both are reduced to a 4x4 grid inside
/// their own visible area (so different padding does not matter) and compared.
/// A badge or a redrawn state (battery level, unread dot) fills a whole cell
/// with another colour and makes them differ.
pub fn similar(a: &Icon, b: &Icon) -> bool {
    let (Some(ga), Some(gb)) = (grid4(a), grid4(b)) else {
        return false;
    };
    let mut total = 0f32;
    let mut worst = 0f32;
    for (ca, cb) in ga.iter().zip(gb.iter()) {
        let d = ((ca[0] - cb[0]).abs() + (ca[1] - cb[1]).abs() + (ca[2] - cb[2]).abs() + (ca[3] - cb[3]).abs())
            / 4.0;
        total += d;
        worst = worst.max(d);
    }
    total / 16.0 < 0.085 && worst < 0.26
}

/// 4x4 premultiplied RGBA averages (0..1) of the icon's visible area.
fn grid4(icon: &Icon) -> Option<[[f32; 4]; 16]> {
    let (w, h, px) = (icon.0, icon.1, &icon.2);
    if w == 0 || h == 0 || px.len() < (w * h * 4) as usize {
        return None;
    }
    let (l, t, r, b) = alpha_bounds(w, h, px)?;
    let (bw, bh) = (r - l, b - t);
    let mut cropped = Vec::with_capacity((bw * bh * 4) as usize);
    for y in t..b {
        let row = ((y * w + l) * 4) as usize;
        cropped.extend_from_slice(&px[row..row + (bw * 4) as usize]);
    }
    let small = resample(&cropped, bw, bh, 4, 4);
    let mut out = [[0f32; 4]; 16];
    for (cell, p) in out.iter_mut().zip(small.chunks_exact(4)) {
        let a = p[3] as f32 / 255.0;
        *cell = [p[0] as f32 / 255.0 * a, p[1] as f32 / 255.0 * a, p[2] as f32 / 255.0 * a, a];
    }
    Some(out)
}

/// Prefer the sharp master when it shows the same picture as a small icon the
/// system handed us (a window's 32 px icon, a 16 px tray icon); keep the small
/// one when it shows something else (a custom window icon, a live state).
pub fn sharpest(small: Option<Icon>, master: Option<Icon>) -> Option<Icon> {
    match (small, master) {
        (Some(s), Some(m)) => {
            if m.0 > s.0 && similar(&s, &m) {
                Some(m)
            } else {
                Some(s)
            }
        }
        (s, m) => s.or(m),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, rgba: [u8; 4]) -> Icon {
        (w, h, rgba.iter().copied().cycle().take((w * h * 4) as usize).collect())
    }

    #[test]
    fn resample_keeps_flat_colour_and_alpha() {
        let (w, h, px) = solid(64, 64, [200, 100, 50, 255]);
        for (dw, dh) in [(24, 24), (40, 40), (96, 96), (17, 31)] {
            let out = resample(&px, w, h, dw, dh);
            assert_eq!(out.len(), (dw * dh * 4) as usize);
            for p in out.chunks_exact(4) {
                assert!((p[0] as i32 - 200).abs() <= 1 && (p[1] as i32 - 100).abs() <= 1, "{p:?}");
                assert_eq!(p[3], 255);
            }
        }
    }

    #[test]
    fn transparent_pixels_do_not_darken_edges() {
        // Left half opaque white, right half transparent black.
        let mut px = vec![0u8; 8 * 8 * 4];
        for y in 0..8 {
            for x in 0..4 {
                let o = (y * 8 + x) * 4;
                px[o..o + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let out = resample(&px, 8, 8, 3, 3);
        // The middle column mixes both halves: still white, only less opaque.
        let mid = &out[4..8];
        assert!(mid[3] > 0 && mid[3] < 255, "{mid:?}");
        assert!(mid[0] >= 250, "fringe darkened: {mid:?}");
    }

    #[test]
    fn jumbo_with_small_picture_in_corner_is_cropped() {
        let mut px = vec![0u8; 256 * 256 * 4];
        for y in 0..48usize {
            for x in 0..48usize {
                let o = (y * 256 + x) * 4;
                px[o..o + 4].copy_from_slice(&[10, 20, 30, 255]);
            }
        }
        let (w, h, out) = to_master(256, 256, &px);
        assert_eq!((w, h), (48, 48));
        assert!(out.chunks_exact(4).all(|p| p == [10, 20, 30, 255]));
        // A real 256 px icon is reduced to the master size instead.
        let full = solid(256, 256, [1, 2, 3, 255]);
        let (w, h, _) = to_master(256, 256, &full.2);
        assert_eq!((w, h), (MASTER_PX, MASTER_PX));
    }

    #[test]
    fn similar_ignores_size_and_padding_but_sees_a_badge() {
        // A blue disc at two sizes, one with a margin.
        let disc = |n: u32, margin: u32, badge: bool| -> Icon {
            let mut px = vec![0u8; (n * n * 4) as usize];
            let c = n as f32 / 2.0;
            let rad = c - margin as f32;
            for y in 0..n {
                for x in 0..n {
                    let (dx, dy) = (x as f32 + 0.5 - c, y as f32 + 0.5 - c);
                    let o = ((y * n + x) * 4) as usize;
                    if dx * dx + dy * dy <= rad * rad {
                        px[o..o + 4].copy_from_slice(&[40, 120, 230, 255]);
                    }
                    if badge && x * 10 >= n * 6 && y * 10 <= n * 4 {
                        px[o..o + 4].copy_from_slice(&[230, 30, 30, 255]);
                    }
                }
            }
            (n, n, px)
        };
        assert!(similar(&disc(16, 0, false), &disc(64, 6, false)));
        assert!(!similar(&disc(16, 0, true), &disc(64, 6, false)), "badge must count as different");
        // A green battery is not a grey outline.
        assert!(!similar(&solid(16, 16, [40, 200, 80, 255]), &solid(64, 64, [150, 150, 150, 255])));
    }

    #[test]
    fn sharpest_prefers_the_master_only_for_the_same_picture() {
        let small = solid(32, 32, [9, 9, 200, 255]);
        let master = solid(64, 64, [9, 9, 200, 255]);
        assert_eq!(sharpest(Some(small.clone()), Some(master.clone())).unwrap().0, 64);
        let other = solid(64, 64, [200, 9, 9, 255]);
        assert_eq!(sharpest(Some(small.clone()), Some(other)).unwrap().0, 32);
        assert_eq!(sharpest(None, Some(master)).unwrap().0, 64);
        assert_eq!(sharpest(Some(small), None).unwrap().0, 32);
    }
}
