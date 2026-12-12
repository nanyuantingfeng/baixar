pub mod add_task;
pub mod dashboard;
pub mod downloads;
pub mod glass;
pub mod notifications;
pub mod settings;

use std::sync::Arc;

use cpui::{Color, Rect, Sizing, Ui};
use baixar_core::SpeedPoint;

use crate::theme::{download_color, rgba, upload_color};

/// Draw a sleek rounded Liquid Glass progress bar with custom status color.
pub fn progress_bar(ui: &mut Ui<'_>, fraction: f64, color: Color, height: f32) {
    let frac = fraction.clamp(0.0, 1.0) as f32;
    ui.canvas(Sizing::FILL, height).paint(move |p| {
        let (w, h) = p.size();
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let radius = h / 2.0;
        let track = if p.theme().is_dark() {
            rgba(255, 255, 255, 0.10)
        } else {
            rgba(0, 0, 0, 0.07)
        };
        p.rounded(Rect::new(0.0, 0.0, w, h), radius, track);
        let fill_w = (w * frac).max(if frac > 0.001 { h } else { 0.0 }).min(w);
        if fill_w > 0.0 {
            p.rounded(Rect::new(0.0, 0.0, fill_w, h), radius, color);
        }
    });
}

/// Draw Baixar's dual-series real-time speed sparkline (macOS Blue/Cyan download + Violet upload).
///
/// Captures the shared `Arc<[SpeedPoint]>` with zero per-frame `Vec` cloning.
pub fn speed_sparkline(ui: &mut Ui<'_>, history: &Arc<[SpeedPoint]>, height: f32) {
    let points = Arc::clone(history);
    let max_speed = points
        .iter()
        .fold(1024u64, |acc, pt| acc.max(pt.down).max(pt.up));

    ui.canvas(Sizing::FILL, height).paint(move |p| {
        let (w, h) = p.size();
        if w <= 4.0 || h <= 4.0 {
            return;
        }
        let dark = p.theme().is_dark();
        let down_col = download_color(dark);
        let up_col = upload_color(dark);
        let grid_col = if dark {
            rgba(255, 255, 255, 0.07)
        } else {
            rgba(0, 0, 0, 0.065)
        };
        let faint_grid_col = if dark {
            rgba(255, 255, 255, 0.04)
        } else {
            rgba(0, 0, 0, 0.035)
        };

        // Subtle horizontal baseline + mid/top gridlines (Spec §5.8).
        p.line((0.0, h - 1.0), (w, h - 1.0), 1.0, grid_col);
        p.line((0.0, h * 0.5), (w, h * 0.5), 1.0, faint_grid_col);
        p.line((0.0, h * 0.25), (w, h * 0.25), 1.0, faint_grid_col);

        let has_data = points.len() >= 2 && points.iter().any(|pt| pt.down > 0 || pt.up > 0);
        if !has_data {
            // Zero-activity 45-degree diagonal hatch texture (Spec §3.4 & §5.8).
            let hatch_col = if dark {
                rgba(255, 255, 255, 0.065)
            } else {
                rgba(0, 0, 0, 0.045)
            };
            let step = 12.0_f32;
            let mut x = -h;
            while x < w + h {
                let x0 = x.max(0.0);
                let y0 = h - (x0 - x).min(h);
                let x1 = (x + h).min(w);
                let y1 = h - (x1 - x).min(h);
                if x1 > x0 {
                    p.line((x0, y0), (x1, y1), 1.0, hatch_col);
                }
                x += step;
            }
            return;
        }

        let n = points.len();
        let step_x = w / (n.saturating_sub(1).max(1) as f32);
        let pad_top = 5.0_f32;
        let usable_h = (h - pad_top - 2.0).max(4.0);
        let inv_max = 1.0 / (max_speed as f32);
        let bar_fill = down_col.alpha(0.16);
        let bar_w = (step_x + 0.5).max(1.0);

        for (i, pt) in points.iter().enumerate() {
            let x = i as f32 * step_x;
            let down_norm = (pt.down as f32 * inv_max).clamp(0.0, 1.0);
            let bar_h = down_norm * usable_h;
            if bar_h > 0.5 {
                let y = h - 1.0 - bar_h;
                p.rect(Rect::new(x, y, bar_w, bar_h), bar_fill);
            }
        }

        for i in 1..n {
            let x0 = (i - 1) as f32 * step_x;
            let x1 = i as f32 * step_x;
            let p0 = points[i - 1];
            let p1 = points[i];

            if p0.up > 0 || p1.up > 0 {
                let u0 = h - 1.0 - ((p0.up as f32 * inv_max).clamp(0.0, 1.0) * usable_h);
                let u1 = h - 1.0 - ((p1.up as f32 * inv_max).clamp(0.0, 1.0) * usable_h);
                p.line((x0, u0), (x1, u1), 1.6, up_col);
            }

            let d0 = h - 1.0 - ((p0.down as f32 * inv_max).clamp(0.0, 1.0) * usable_h);
            let d1 = h - 1.0 - ((p1.down as f32 * inv_max).clamp(0.0, 1.0) * usable_h);
            p.line((x0, d0), (x1, d1), 2.0, down_col);
        }
    });
}

/// 16-color harmonious horizontal mosaic / treemap strip visualizing task size proportions (Spec §3.3).
///
/// Captures precomputed `Arc<[(u64, Color)]>` with zero per-frame heap allocation.
pub fn mosaic_distribution_bar(
    ui: &mut Ui<'_>,
    items: &Arc<[(u64, Color)]>,
    total: u64,
    height: f32,
) {
    if total == 0 || items.is_empty() {
        return;
    }

    let items = Arc::clone(items);
    let inv_total = 1.0 / (total as f32);

    ui.canvas(Sizing::FILL, height).paint(move |p| {
        let (w, h) = p.size();
        if w <= 4.0 || h <= 2.0 {
            return;
        }
        let gap = 3.0_f32;
        let count = items.len();
        let total_gaps = gap * count.saturating_sub(1) as f32;
        let usable_w = (w - total_gaps).max(1.0);
        let sheen = rgba(255, 255, 255, 0.16);
        let sheen_h = (h * 0.42).max(1.0);
        let mut x = 0.0_f32;
        for (i, &(bytes, color)) in items.iter().enumerate() {
            let frac = bytes as f32 * inv_total;
            let seg_w = if i + 1 == count {
                (w - x).max(4.0)
            } else {
                (usable_w * frac).max(6.0).min((w - x).max(4.0))
            };
            p.rounded(Rect::new(x, 0.0, seg_w, h), 5.0, color);
            // Subtle top glass sheen inside each tile.
            p.rounded(
                Rect::new(x + 0.5, 0.5, (seg_w - 1.0).max(0.0), sheen_h),
                4.5,
                sheen,
            );
            x += seg_w + gap;
            if x >= w {
                break;
            }
        }
    });
}
