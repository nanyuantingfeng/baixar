//! Reusable macOS Sequoia / Tahoe Liquid Glass components built on CPUI.

use std::borrow::Cow;
use std::sync::OnceLock;

use cpui::{Color, CursorIcon, Gradient, IconName, Ui};

use crate::theme::{GlassTokens, rgba};

/// Three-state checkbox visual state for batch selection toolbars and task lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriState {
    Unchecked,
    Indeterminate,
    Checked,
}

/// 28×28 macOS System Settings style colored squircle icon badge with inner glass highlight.
pub fn squircle_icon(ui: &mut Ui<'_>, bg: Color, icon: IconName, box_size: f32, icon_size: f32) {
    let radius = (box_size * 0.27).clamp(6.0, 8.5);
    let top_tint = Color {
        r: (bg.r + 0.08).min(1.0),
        g: (bg.g + 0.08).min(1.0),
        b: (bg.b + 0.08).min(1.0),
        a: bg.a,
    };
    let grad = Gradient::linear(180.0, top_tint, bg);
    ui.row()
        .size(box_size, box_size)
        .center()
        .bg_gradient(grad)
        .border(1, rgba(255, 255, 255, 0.22))
        .rounded(radius)
        .children(|ui| {
            ui.icon(icon).size(icon_size).text_color(Color::hex(0xFFFFFF));
        });
}

/// Translucent semantic status pill badge (`10.5px Medium`, `rounded-full`).
pub fn glass_badge(ui: &mut Ui<'_>, label: impl std::fmt::Display, bg: Color, fg: Color) {
    ui.row()
        .px(7)
        .py(2)
        .items_center()
        .layout_priority(1.0)
        .bg(bg)
        .rounded_full()
        .children(|ui| {
            ui.text(label)
                .text_size(10.5)
                .font_medium()
                .text_color(fg)
                .truncate();
        });
}

/// Compact glass badge with rounded-5 corners (for protocol tags / subtle labels).
pub fn tag_pill(ui: &mut Ui<'_>, label: impl std::fmt::Display, g: &GlassTokens) {
    let bg = if g.dark {
        rgba(255, 255, 255, 0.08)
    } else {
        rgba(0, 0, 0, 0.055)
    };
    ui.row()
        .px(6)
        .py(2)
        .items_center()
        .layout_priority(1.0)
        .bg(bg)
        .rounded(5)
        .children(|ui| {
            ui.text(label)
                .text_size(10.5)
                .font_medium()
                .text_color(g.text_muted)
                .truncate();
        });
}

/// Native macOS segmented control with recessed track and floating elevated thumb (Spec §5.3).
///
/// Never renders a clunky blue rectangle; active item lifts as a white/frosted highlight capsule.
pub fn glass_segmented<T: Copy + PartialEq>(
    ui: &mut Ui<'_>,
    current: &mut T,
    items: &[(T, &str)],
    g: &GlassTokens,
) -> bool {
    let mut changed = false;
    let hover_bg = if g.dark {
        rgba(255, 255, 255, 0.06)
    } else {
        rgba(255, 255, 255, 0.45)
    };

    ui.row()
        .p(2.5)
        .gap(2)
        .items_center()
        .layout_priority(1.0)
        .bg(g.segmented_track_bg)
        .border(1, g.segmented_track_border)
        .rounded(8.5)
        .children(|ui| {
            for (val, label) in items {
                let active = *current == *val;
                let (_, resp) = if active {
                    ui.row()
                        .px(9)
                        .py(4)
                        .items_center()
                        .layout_priority(1.0)
                        .bg(g.segmented_thumb_bg)
                        .border(1, g.segmented_thumb_border)
                        .rounded(6.5)
                        .shadow(5, 1, g.shadow_xs)
                        .children_with_response(|ui| {
                            ui.text(*label)
                                .text_size(12)
                                .font_medium()
                                .text_color(g.text)
                                .truncate();
                        })
                } else {
                    ui.row()
                        .px(9)
                        .py(4)
                        .items_center()
                        .layout_priority(1.0)
                        .rounded(6.5)
                        .hover(|s| s.bg(hover_bg))
                        .children_with_response(|ui| {
                            ui.text(*label)
                                .text_size(12)
                                .font_medium()
                                .text_color(g.text_muted)
                                .truncate();
                        })
                };
                if resp.hovered() {
                    ui.set_cursor(CursorIcon::Pointer);
                }
                if resp.clicked() && !active {
                    *current = *val;
                    changed = true;
                }
            }
        });

    changed
}

/// Circular icon button inside the top-right Liquid Glass Capsule Action Group (Spec §5.1).
pub fn capsule_icon_btn(
    ui: &mut Ui<'_>,
    icon: IconName,
    active: bool,
    show_dot: bool,
    g: &GlassTokens,
) -> bool {
    let icon_color = if active { g.primary_fg } else { g.text };
    let (_, resp) = ui
        .row()
        .size(26, 26)
        .center()
        .rounded_full()
        .when(active, |c| {
            c.bg(g.primary)
                .border(1, g.sidebar_active_border)
                .shadow(4, 1, g.shadow_xs)
        })
        .when(!active, |c| c.hover(|s| s.bg(g.capsule_hover_bg)))
        .children_with_response(|ui| {
            ui.icon(icon).size(14).text_color(icon_color);
            if show_dot {
                ui.row()
                    .absolute()
                    .top(4)
                    .right(4)
                    .size(6, 6)
                    .bg(g.danger)
                    .rounded_full();
            }
        });

    if resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    resp.clicked()
}

/// Full-rounded Liquid Glass capsule CTA button (`primary`, `danger`, or subtle glass outline).
pub fn pill_button(
    ui: &mut Ui<'_>,
    label: &str,
    icon: Option<IconName>,
    style: PillStyle,
    disabled: bool,
    g: &GlassTokens,
) -> bool {
    let (bg, hover_bg, border_col, fg, has_shadow) = match style {
        PillStyle::Primary => (
            g.primary,
            g.primary_hover,
            g.sidebar_active_border,
            g.primary_fg,
            true,
        ),
        PillStyle::Danger => (
            g.danger,
            g.danger.alpha(0.88),
            rgba(255, 255, 255, 0.22),
            Color::hex(0xFFFFFF),
            true,
        ),
        PillStyle::Glass => (
            g.card_bg,
            g.row_hover,
            g.card_border,
            g.text,
            false,
        ),
        PillStyle::Subtle => (
            rgba(0, 0, 0, 0.0),
            g.capsule_hover_bg,
            rgba(0, 0, 0, 0.0),
            g.text_muted,
            false,
        ),
    };

    let h_pad = if style == PillStyle::Subtle { 8 } else { 12 };
    let (_, resp) = ui
        .row()
        .h(28)
        .px(h_pad)
        .gap(5)
        .items_center()
        .justify_center()
        .layout_priority(1.0)
        .rounded_full()
        .bg(bg)
        .border(1, border_col)
        .when(has_shadow && !disabled, |c| c.shadow(6, 1, g.shadow_xs))
        .when(disabled, |c| c.opacity(0.45))
        .when(!disabled, |c| c.hover(|s| s.bg(hover_bg)))
        .disabled(disabled)
        .children_with_response(|ui| {
            if let Some(ic) = icon {
                ui.icon(ic).size(13).text_color(fg);
            }
            ui.text(label)
                .text_size(12)
                .font_medium()
                .text_color(fg)
                .truncate();
        });

    if !disabled && resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    !disabled && resp.clicked()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PillStyle {
    Primary,
    Danger,
    Glass,
    Subtle,
}

/// Compact glass icon-only circular button for list rows and toolbars.
pub fn mini_icon_btn(
    ui: &mut Ui<'_>,
    icon: IconName,
    tint: Option<Color>,
    g: &GlassTokens,
) -> bool {
    let fg = tint.unwrap_or(g.text_muted);
    let (_, resp) = ui
        .row()
        .size(26, 26)
        .center()
        .rounded(7)
        .hover(|s| s.bg(g.capsule_hover_bg))
        .children_with_response(|ui| {
            ui.icon(icon).size(14).text_color(fg);
        });

    if resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    resp.clicked()
}

/// Floating Glass Tab in the unified transparent titlebar (Spec §2 & §5.6).
pub fn top_nav_item(
    ui: &mut Ui<'_>,
    label: &str,
    badge: Option<&str>,
    selected: bool,
    badge_alert: bool,
    g: &GlassTokens,
) -> bool {
    let active_fg = if g.dark { g.text } else { g.primary };
    let label_col = if selected { active_fg } else { g.text_muted };
    let badge_bg = if badge_alert {
        g.danger.alpha(0.16)
    } else if selected {
        g.primary.alpha(if g.dark { 0.24 } else { 0.14 })
    } else {
        g.meta_pill_bg
    };
    let badge_fg = if badge_alert {
        g.danger
    } else if selected {
        if g.dark { g.primary_hover } else { g.primary }
    } else {
        g.text_muted
    };

    let (_, resp) = ui
        .row()
        .h(27)
        .px(9)
        .gap(5)
        .items_center()
        .layout_priority(1.0)
        .rounded(8)
        .when(selected, |c| {
            c.bg(g.tab_active_bg)
                .border(1, g.tab_active_border)
        })
        .when(!selected, |c| c.hover(|s| s.bg(g.capsule_hover_bg)))
        .children_with_response(|ui| {
            let text = ui.text(label).text_size(12.5).text_color(label_col).truncate();
            if selected {
                text.font_semibold();
            } else {
                text.font_medium();
            }
            if let Some(b) = badge {
                ui.row()
                    .px(5)
                    .py(1)
                    .items_center()
                    .bg(badge_bg)
                    .rounded_full()
                    .tabular_nums(true)
                    .children(|ui| {
                        ui.text(b)
                            .text_size(10.5)
                            .mono()
                            .font_medium()
                            .text_color(badge_fg);
                    });
            }
        });

    if resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    resp.clicked()
}

/// Three-state rounded macOS checkbox (`16×16`, `rounded: 4.5px`).
pub fn tri_checkbox(ui: &mut Ui<'_>, state: TriState, g: &GlassTokens) -> bool {
    let filled = state != TriState::Unchecked;
    let border_col = if filled {
        g.primary
    } else if g.dark {
        rgba(255, 255, 255, 0.28)
    } else {
        rgba(0, 0, 0, 0.22)
    };
    let bg = if filled {
        g.primary
    } else if g.dark {
        rgba(255, 255, 255, 0.05)
    } else {
        rgba(255, 255, 255, 0.72)
    };

    let (_, resp) = ui
        .row()
        .size(16, 16)
        .center()
        .bg(bg)
        .border(1, border_col)
        .rounded(4.5)
        .children_with_response(|ui| match state {
            TriState::Checked => {
                ui.icon(IconName::Check)
                    .size(11)
                    .text_color(Color::hex(0xFFFFFF));
            }
            TriState::Indeterminate => {
                ui.icon(IconName::Minus)
                    .size(11)
                    .text_color(Color::hex(0xFFFFFF));
            }
            TriState::Unchecked => {}
        });

    if resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    resp.clicked()
}

/// Standard frosted Liquid Glass card (`rounded: 14px`, crisp 1px glass border).
pub fn glass_card(ui: &mut Ui<'_>, g: &GlassTokens, body: impl FnOnce(&mut Ui<'_>)) {
    ui.column()
        .w_fill()
        .p(15)
        .gap(12)
        .bg(g.card_bg)
        .border(1, g.card_border)
        .rounded(14)
        .children(body);
}

/// Recessed Inner Well for Glass-in-Glass nesting inside cards (Spec §2 & §5.6).
///
/// Stabilizes contrast for charts, telemetry tables, and dense file rows over translucent glass.
pub fn recessed_well(ui: &mut Ui<'_>, g: &GlassTokens, body: impl FnOnce(&mut Ui<'_>)) {
    ui.column()
        .w_fill()
        .p(11)
        .gap(8)
        .bg(g.well_bg)
        .border(1, g.well_border)
        .rounded(10)
        .children(body);
}

/// Technical monospace metadata summary pill for module headers (Spec §2 & §5.6).
pub fn meta_summary_pill(ui: &mut Ui<'_>, label: impl std::fmt::Display, g: &GlassTokens) {
    ui.row()
        .px(7)
        .py(2.5)
        .items_center()
        .layout_priority(1.0)
        .bg(g.meta_pill_bg)
        .border(1, g.meta_pill_border)
        .rounded(7)
        .tabular_nums(true)
        .children(|ui| {
            ui.text(label)
                .text_size(11)
                .mono()
                .font_medium()
                .text_color(g.text_muted)
                .truncate();
        });
}

/// macOS System Settings Inset-Grouped section container with group heading (Spec §5.3).
pub fn inset_group(
    ui: &mut Ui<'_>,
    title: &str,
    g: &GlassTokens,
    body: impl FnOnce(&mut Ui<'_>),
) {
    ui.column().w_fill().gap(8).children(|ui| {
        ui.text(title)
            .text_size(14)
            .font_semibold()
            .text_color(g.text);
        ui.column()
            .w_fill()
            .bg(g.card_bg)
            .border(1, g.card_border)
            .rounded(13)
            .children(body);
    });
}

/// One row inside an Inset-Grouped Settings card with a 28×28 colored squircle icon badge.
pub fn inset_row(
    ui: &mut Ui<'_>,
    icon_bg: Color,
    icon: IconName,
    title: &str,
    subtitle: Option<&str>,
    g: &GlassTokens,
    control: impl FnOnce(&mut Ui<'_>),
) {
    ui.row()
        .w_fill()
        .px(16)
        .py(12)
        .gap(12)
        .items_center()
        .children(|ui| {
            squircle_icon(ui, icon_bg, icon, 28.0, 15.0);
            ui.column().w_fill().gap(2).children(|ui| {
                ui.text(title)
                    .text_size(13.5)
                    .font_medium()
                    .text_color(g.text);
                if let Some(sub) = subtitle {
                    ui.text(sub)
                        .text_size(11.5)
                        .text_color(g.text_muted);
                }
            });
            control(ui);
        });
}

/// Indented 1px hairline divider inside Inset-Grouped Settings cards (`ml: 56px, mr: 16px`, Spec §5.3).
pub fn inset_divider(ui: &mut Ui<'_>, g: &GlassTokens) {
    ui.row().w_fill().pl(56).pr(16).children(|ui| {
        ui.row().w_fill().h(1).bg(g.inset_divider);
    });
}

/// Horizontal full-bleed 1px glass divider.
pub fn glass_h_divider(ui: &mut Ui<'_>, g: &GlassTokens) {
    ui.row().w_fill().h(1).bg(g.glass_border);
}

/// Vertical 1px glass divider of fixed height (e.g. `14px` in toolbars).
pub fn glass_v_divider(ui: &mut Ui<'_>, height: f32, g: &GlassTokens) {
    ui.row().w(1).h(height).bg(g.glass_border);
}

/// Hero metric display (`36px Bold` technical mono number + muted unit aligned on baseline, Spec §4).
pub fn hero_metric(
    ui: &mut Ui<'_>,
    value: &str,
    unit: &str,
    value_color: Color,
    g: &GlassTokens,
) {
    ui.row()
        .gap(5)
        .items_baseline()
        .tabular_nums(true)
        .children(|ui| {
            ui.text(value)
                .text_size(36)
                .line_height(38)
                .mono()
                .font_bold()
                .text_color(value_color);
            if !unit.is_empty() {
                ui.text(unit)
                    .text_size(14.5)
                    .mono()
                    .font_medium()
                    .text_color(g.text_muted);
            }
        });
}

/// Split a formatted byte or speed string like `"2.91 GB"` or `"14.2 MB/s"` into `("2.91", "GB")`.
pub fn split_metric_unit(formatted: &str) -> (&str, &str) {
    match formatted.split_once(' ') {
        Some((num, unit)) => (num, unit),
        None => (formatted, ""),
    }
}

static HOME_DIR: OnceLock<Option<String>> = OnceLock::new();

/// Abbreviate the user's home directory prefix to `~/` for clean macOS path subtitles (Spec §4).
///
/// Caches `$HOME` once per process and borrows the original string when no substitution applies.
pub fn shorten_home_path(path: &str) -> Cow<'_, str> {
    let home = HOME_DIR.get_or_init(|| {
        std::env::var("HOME")
            .ok()
            .filter(|h| !h.is_empty())
    });
    if let Some(home) = home.as_deref()
        && let Some(rest) = path.strip_prefix(home)
    {
        if rest.is_empty() {
            return Cow::Borrowed("~");
        }
        if rest.starts_with('/') || rest.starts_with('\\') {
            let mut out = String::with_capacity(1 + rest.len());
            out.push('~');
            out.push_str(rest);
            return Cow::Owned(out);
        }
    }
    Cow::Borrowed(path)
}
