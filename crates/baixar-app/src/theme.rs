//! macOS Sequoia / Tahoe Liquid Glass color tokens, translucent gradients, and CPUI themes.

use std::sync::LazyLock;

use cpui::{Appearance, Color, Gradient, Theme, Tone};
use baixar_core::{TaskStatus, ThemeMode};

static LIGHT_GLASS: LazyLock<GlassTokens> = LazyLock::new(GlassTokens::light);
static DARK_GLASS: LazyLock<GlassTokens> = LazyLock::new(GlassTokens::dark);
static LIGHT_SOLID: LazyLock<GlassTokens> = LazyLock::new(GlassTokens::light_solid);
static DARK_SOLID: LazyLock<GlassTokens> = LazyLock::new(GlassTokens::dark_solid);

/// Harmonious 16-color data visualization & category palette (Spec §3.3).
pub const PALETTE_16: [Color; 16] = [
    Color::hex(0x3B82F6), // Azure
    Color::hex(0x14B8A6), // Teal
    Color::hex(0xF97316), // Sunset
    Color::hex(0x8B5CF6), // Violet
    Color::hex(0x10B981), // Emerald
    Color::hex(0xF43F5E), // Coral
    Color::hex(0x0EA5E9), // Sky
    Color::hex(0xF59E0B), // Amber
    Color::hex(0x6366F1), // Indigo
    Color::hex(0xEC4899), // Magenta
    Color::hex(0x06B6D4), // Cyan
    Color::hex(0xD97745), // Terracotta
    Color::hex(0xA855F7), // Amethyst
    Color::hex(0x22C55E), // Green
    Color::hex(0x6474C8), // Periwinkle
    Color::hex(0xE15B64), // Crimson
];

/// Complete macOS Liquid Glass multi-layer token sheet for the active appearance.
#[derive(Debug, Clone, Copy)]
pub struct GlassTokens {
    pub dark: bool,

    // Brand & neutrals
    pub primary: Color,
    pub primary_hover: Color,
    pub primary_fg: Color,
    pub text: Color,
    pub text_muted: Color,
    pub row_hover: Color,

    // Multi-layer Liquid Glass surfaces (Spec §2)
    #[allow(dead_code)]
    pub sidebar_gradient: Gradient,
    pub canvas_gradient: Gradient,
    pub bar_bg: Color,
    pub card_bg: Color,
    pub card_border: Color,
    pub well_bg: Color,
    pub well_border: Color,
    pub well_tile_bg: Color,
    pub well_tile_border: Color,
    pub meta_pill_bg: Color,
    pub meta_pill_border: Color,
    pub tab_active_bg: Color,
    pub tab_active_border: Color,
    pub toolbar_bg: Color,
    pub popover_bg: Color,
    pub popover_border: Color,
    pub status_pill_bg: Color,
    pub status_pill_border: Color,
    pub glass_border: Color,
    pub scrim: Color,

    // Component chrome tokens (Spec §5)
    pub capsule_bg: Color,
    pub capsule_border: Color,
    pub capsule_hover_bg: Color,
    #[allow(dead_code)]
    pub sidebar_item_hover: Color,
    pub sidebar_active_border: Color,
    pub inset_divider: Color,
    pub segmented_track_bg: Color,
    pub segmented_track_border: Color,
    pub segmented_thumb_bg: Color,
    pub segmented_thumb_border: Color,
    pub shadow_xs: Color,
    #[allow(dead_code)]
    pub shadow_lg: Color,
    #[allow(dead_code)]
    pub shadow_xl: Color,

    // Semantic palette (Spec §3.2)
    pub success: Color,
    pub success_text: Color,
    pub info: Color,
    pub warning: Color,
    pub warning_text: Color,
    pub danger: Color,
    pub purple: Color,
    #[allow(dead_code)]
    pub cyan: Color,
    pub neutral: Color,
}

impl GlassTokens {
    #[inline]
    pub fn of(dark: bool) -> &'static Self {
        if dark {
            &DARK_GLASS
        } else {
            &LIGHT_GLASS
        }
    }

    /// Resolve active glass tokens, falling back to high-contrast solid surfaces when macOS
    /// Accessibility -> Reduce Transparency is enabled (Spec §6.1.3 & §6.2).
    #[inline]
    pub fn resolve(dark: bool, reduced_transparency: bool) -> &'static Self {
        match (dark, reduced_transparency) {
            (false, false) => &LIGHT_GLASS,
            (true, false) => &DARK_GLASS,
            (false, true) => &LIGHT_SOLID,
            (true, true) => &DARK_SOLID,
        }
    }

    pub fn light() -> Self {
        Self {
            dark: false,
            primary: Color::hex(0x007AFF),
            primary_hover: Color::hex(0x0066D6),
            primary_fg: Color::hex(0xFFFFFF),
            text: Color::hex(0x18181B),
            text_muted: Color::hex(0x646A78),
            row_hover: rgba(255, 255, 255, 0.72),

            sidebar_gradient: Gradient::linear(
                180.0,
                rgba(247, 249, 254, 0.40),
                rgba(237, 241, 250, 0.32),
            ),
            canvas_gradient: Gradient::linear(
                180.0,
                rgba(255, 255, 255, 0.48),
                rgba(247, 249, 253, 0.40),
            ),
            bar_bg: rgba(255, 255, 255, 0.30),
            card_bg: rgba(255, 255, 255, 0.46),
            card_border: rgba(0, 0, 0, 0.095),
            well_bg: rgba(15, 23, 42, 0.045),
            well_border: rgba(0, 0, 0, 0.07),
            well_tile_bg: rgba(255, 255, 255, 0.56),
            well_tile_border: rgba(0, 0, 0, 0.065),
            meta_pill_bg: rgba(0, 0, 0, 0.05),
            meta_pill_border: rgba(0, 0, 0, 0.08),
            tab_active_bg: rgba(255, 255, 255, 0.80),
            tab_active_border: rgba(0, 0, 0, 0.085),
            toolbar_bg: rgba(255, 255, 255, 0.44),
            // L5 overlays stay high-opacity to prevent in-window text ghosting without local blur (Spec §6.1.2).
            popover_bg: rgba(255, 255, 255, 0.90),
            popover_border: rgba(0, 0, 0, 0.10),
            status_pill_bg: rgba(255, 255, 255, 0.86),
            status_pill_border: rgba(0, 0, 0, 0.09),
            glass_border: rgba(0, 0, 0, 0.085),
            scrim: rgba(0, 0, 0, 0.26),

            capsule_bg: rgba(255, 255, 255, 0.42),
            capsule_border: rgba(0, 0, 0, 0.07),
            capsule_hover_bg: rgba(0, 0, 0, 0.06),
            sidebar_item_hover: rgba(255, 255, 255, 0.55),
            sidebar_active_border: rgba(255, 255, 255, 0.28),
            inset_divider: rgba(0, 0, 0, 0.06),
            segmented_track_bg: rgba(0, 0, 0, 0.055),
            segmented_track_border: rgba(0, 0, 0, 0.06),
            segmented_thumb_bg: Color::hex(0xFFFFFF),
            segmented_thumb_border: rgba(0, 0, 0, 0.06),
            shadow_xs: rgba(0, 0, 0, 0.07),
            shadow_lg: rgba(0, 0, 0, 0.14),
            shadow_xl: rgba(0, 0, 0, 0.22),

            success: Color::hex(0x34C759),
            success_text: Color::hex(0x249C45),
            info: Color::hex(0x007AFF),
            warning: Color::hex(0xFF9F0A),
            warning_text: Color::hex(0xC97600),
            danger: Color::hex(0xFF453A),
            purple: Color::hex(0x5856D6),
            cyan: Color::hex(0x30B0C7),
            neutral: Color::hex(0x8E8E93),
        }
    }

    pub fn dark() -> Self {
        Self {
            dark: true,
            primary: Color::hex(0x0A84FF),
            primary_hover: Color::hex(0x3399FF),
            primary_fg: Color::hex(0xFFFFFF),
            text: Color::hex(0xF4F6FA),
            text_muted: Color::hex(0x98A0B3),
            row_hover: rgba(54, 60, 76, 0.56),

            sidebar_gradient: Gradient::linear(
                180.0,
                rgba(22, 25, 35, 0.34),
                rgba(14, 16, 24, 0.40),
            ),
            // L1 Smoked Shell (native NSVisualEffectView underneath; cumulative L1+L2+L3 = 73.9% <= 76%).
            canvas_gradient: Gradient::linear(
                180.0,
                rgba(18, 20, 29, 0.34),
                rgba(12, 14, 22, 0.42),
            ),
            bar_bg: rgba(26, 30, 40, 0.24),
            // L2 Outer Card (cumulative L1+L2 = 56.6%, within Spec 48%~58%).
            card_bg: rgba(28, 32, 44, 0.30),
            card_border: rgba(255, 255, 255, 0.12),
            // L3 Recessed Well (cumulative L1+L2+L3 = 73.9%, within Spec 66%~76%).
            well_bg: rgba(10, 12, 18, 0.40),
            well_border: rgba(255, 255, 255, 0.07),
            // L4 Inner Tile inside Recessed Well: pure white-tint lift (never stack more dark alpha).
            well_tile_bg: rgba(255, 255, 255, 0.045),
            well_tile_border: rgba(255, 255, 255, 0.085),
            meta_pill_bg: rgba(255, 255, 255, 0.07),
            meta_pill_border: rgba(255, 255, 255, 0.10),
            tab_active_bg: rgba(255, 255, 255, 0.11),
            tab_active_border: rgba(255, 255, 255, 0.15),
            toolbar_bg: rgba(28, 32, 44, 0.32),
            // L5 High-contrast floating overlays (prevents text ghosting over scrolling rows).
            popover_bg: rgba(24, 27, 36, 0.90),
            popover_border: rgba(255, 255, 255, 0.15),
            status_pill_bg: rgba(28, 32, 44, 0.86),
            status_pill_border: rgba(255, 255, 255, 0.15),
            glass_border: rgba(255, 255, 255, 0.11),
            scrim: rgba(0, 0, 0, 0.46),

            capsule_bg: rgba(255, 255, 255, 0.075),
            capsule_border: rgba(255, 255, 255, 0.13),
            capsule_hover_bg: rgba(255, 255, 255, 0.10),
            sidebar_item_hover: rgba(255, 255, 255, 0.08),
            sidebar_active_border: rgba(255, 255, 255, 0.22),
            inset_divider: rgba(255, 255, 255, 0.08),
            segmented_track_bg: rgba(255, 255, 255, 0.07),
            segmented_track_border: rgba(255, 255, 255, 0.09),
            segmented_thumb_bg: Color::hex(0x464C5C),
            segmented_thumb_border: rgba(255, 255, 255, 0.14),
            shadow_xs: rgba(0, 0, 0, 0.26),
            shadow_lg: rgba(0, 0, 0, 0.44),
            shadow_xl: rgba(0, 0, 0, 0.56),

            success: Color::hex(0x30D158),
            success_text: Color::hex(0x30D158),
            info: Color::hex(0x0A84FF),
            warning: Color::hex(0xFF9F0A),
            warning_text: Color::hex(0xF59E0B),
            danger: Color::hex(0xFF453A),
            purple: Color::hex(0x5E5CE6),
            cyan: Color::hex(0x40C8E0),
            neutral: Color::hex(0x8E8E93),
        }
    }

    pub fn light_solid() -> Self {
        let mut t = Self::light();
        t.canvas_gradient = Gradient::linear(180.0, Color::hex(0xFAFBFD), Color::hex(0xF3F5FA));
        t.sidebar_gradient = Gradient::linear(180.0, Color::hex(0xF2F4F9), Color::hex(0xECEFF6));
        t.bar_bg = Color::hex(0xF4F6FA);
        t.card_bg = Color::hex(0xFFFFFF);
        t.toolbar_bg = Color::hex(0xFFFFFF);
        t.well_bg = Color::hex(0xF1F4F9);
        t.well_tile_bg = Color::hex(0xFFFFFF);
        t.popover_bg = Color::hex(0xFFFFFF);
        t.status_pill_bg = Color::hex(0xFFFFFF);
        t.capsule_bg = Color::hex(0xFFFFFF);
        t.tab_active_bg = Color::hex(0xFFFFFF);
        t
    }

    pub fn dark_solid() -> Self {
        let mut t = Self::dark();
        t.canvas_gradient = Gradient::linear(180.0, Color::hex(0x16181E), Color::hex(0x13151B));
        t.sidebar_gradient = Gradient::linear(180.0, Color::hex(0x1C1E26), Color::hex(0x181A22));
        t.bar_bg = Color::hex(0x1C1F28);
        t.card_bg = Color::hex(0x21242F);
        t.toolbar_bg = Color::hex(0x21242F);
        t.well_bg = Color::hex(0x101218);
        t.well_tile_bg = Color::hex(0x1B1F29);
        t.popover_bg = Color::hex(0x1E212B);
        t.status_pill_bg = Color::hex(0x222633);
        t.capsule_bg = Color::hex(0x252936);
        t.tab_active_bg = Color::hex(0x2A2F3D);
        t
    }

    /// Semantic `(background_pill, foreground_text)` pair with 15% translucent tint.
    pub fn status_badge_colors(&self, status: TaskStatus) -> (Color, Color) {
        match status {
            TaskStatus::Downloading | TaskStatus::Queued | TaskStatus::FetchingMetadata => {
                (self.info.alpha(0.15), self.info)
            }
            TaskStatus::MetadataReady | TaskStatus::Finalizing => {
                (self.purple.alpha(0.15), self.purple)
            }
            TaskStatus::Seeding | TaskStatus::Completed => {
                (self.success.alpha(0.15), self.success_text)
            }
            TaskStatus::Paused => (self.warning.alpha(0.15), self.warning_text),
            TaskStatus::Error => (self.danger.alpha(0.15), self.danger),
        }
    }
}

pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

pub fn baixar_light_theme() -> Theme {
    Theme {
        background: Color::hex(0xFAFBFD),
        foreground: Color::hex(0x18181B),
        surface: rgba(255, 255, 255, 0.68),
        muted: Color::hex(0xEDF0F6),
        muted_foreground: Color::hex(0x646A78),
        border: Color::hex(0xE3E7EF),
        border_strong: rgba(0, 0, 0, 0.16),
        accent: Color::hex(0x007AFF),
        accent_hover: Color::hex(0x0066D6),
        accent_active: Color::hex(0x0055B3),
        accent_foreground: Color::hex(0xFFFFFF),
        secondary: Color::hex(0xF4F6FA),
        secondary_foreground: Color::hex(0x18181B),
        danger: Color::hex(0xFF453A),
        danger_hover: Color::hex(0xE03126),
        danger_active: Color::hex(0xC2241B),
        danger_foreground: Color::hex(0xFFFFFF),
        success: Color::hex(0x34C759),
        success_foreground: Color::hex(0xFFFFFF),
        warning: Color::hex(0xFF9F0A),
        warning_foreground: Color::hex(0xFFFFFF),
        ring: Color::hex(0x007AFF).alpha(0.30),
        shadow: rgba(0, 0, 0, 0.08),
        scrim: rgba(0, 0, 0, 0.26),
        tooltip: rgba(28, 30, 38, 0.92),
        tooltip_foreground: Color::hex(0xFFFFFF),
        selection: Color::hex(0x007AFF).alpha(0.20),
        radius_sm: 6.0,
        radius: 9.0,
        radius_lg: 13.0,
        ..Theme::light()
    }
}

pub fn baixar_dark_theme() -> Theme {
    Theme {
        background: Color::hex(0x16181E),
        foreground: Color::hex(0xF4F6FA),
        surface: rgba(40, 44, 56, 0.58),
        muted: Color::hex(0x252832),
        muted_foreground: Color::hex(0x98A0B3),
        border: Color::hex(0x2E323D),
        border_strong: rgba(255, 255, 255, 0.20),
        accent: Color::hex(0x0A84FF),
        accent_hover: Color::hex(0x3399FF),
        accent_active: Color::hex(0x0071E3),
        accent_foreground: Color::hex(0xFFFFFF),
        secondary: Color::hex(0x242833),
        secondary_foreground: Color::hex(0xF4F6FA),
        danger: Color::hex(0xFF453A),
        danger_hover: Color::hex(0xFF6961),
        danger_active: Color::hex(0xD93228),
        danger_foreground: Color::hex(0xFFFFFF),
        success: Color::hex(0x30D158),
        success_foreground: Color::hex(0x052E16),
        warning: Color::hex(0xFF9F0A),
        warning_foreground: Color::hex(0x2C1800),
        ring: Color::hex(0x0A84FF).alpha(0.40),
        shadow: rgba(0, 0, 0, 0.36),
        scrim: rgba(0, 0, 0, 0.46),
        tooltip: rgba(244, 246, 250, 0.94),
        tooltip_foreground: Color::hex(0x16181E),
        selection: Color::hex(0x0A84FF).alpha(0.32),
        radius_sm: 6.0,
        radius: 9.0,
        radius_lg: 13.0,
        ..Theme::dark()
    }
}

pub fn to_cpui_appearance(mode: ThemeMode) -> Appearance {
    match mode {
        ThemeMode::System => Appearance::System,
        ThemeMode::Light => Appearance::Light,
        ThemeMode::Dark => Appearance::Dark,
    }
}

/// Download telemetry accent (macOS Azure in Light / low-glare Sky Jewel in Dark).
pub fn download_color(dark: bool) -> Color {
    if dark {
        Color::hex(0x4FA8E8)
    } else {
        Color::hex(0x007AFF)
    }
}

/// Upload telemetry accent (macOS Indigo in Light / low-glare Periwinkle Jewel in Dark).
pub fn upload_color(dark: bool) -> Color {
    if dark {
        Color::hex(0x8E8CF0)
    } else {
        Color::hex(0x5856D6)
    }
}

pub fn status_bar_color(status: TaskStatus, dark: bool) -> Color {
    let g = GlassTokens::of(dark);
    match status {
        TaskStatus::Downloading | TaskStatus::Queued | TaskStatus::FetchingMetadata => g.primary,
        TaskStatus::MetadataReady | TaskStatus::Finalizing => g.purple,
        TaskStatus::Seeding | TaskStatus::Completed => g.success,
        TaskStatus::Paused => g.warning,
        TaskStatus::Error => g.danger,
    }
}

#[allow(dead_code)]
pub fn status_tone(status: TaskStatus) -> Tone {
    match status {
        TaskStatus::Downloading
        | TaskStatus::Queued
        | TaskStatus::FetchingMetadata
        | TaskStatus::MetadataReady
        | TaskStatus::Finalizing => Tone::Accent,
        TaskStatus::Seeding | TaskStatus::Completed => Tone::Success,
        TaskStatus::Paused => Tone::Warning,
        TaskStatus::Error => Tone::Danger,
    }
}

/// Choose a harmonious palette color and icon for a download task based on type and extension.
pub fn task_visual_badge(
    name: &str,
    is_bt: bool,
) -> (cpui::IconName, Color) {
    if is_bt {
        return (cpui::IconName::Layers, PALETTE_16[3]); // Violet
    }
    let Some(ext) = std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
    else {
        return (cpui::IconName::Download, PALETTE_16[6]); // Sky
    };
    const DISK_EXTS: &[&str] = &["iso", "dmg", "pkg", "msi", "exe", "appimage", "deb", "rpm"];
    const ARCHIVE_EXTS: &[&str] = &["zip", "tar", "gz", "xz", "7z", "rar", "bz2", "zst"];
    const VIDEO_EXTS: &[&str] = &["mp4", "mkv", "mov", "avi", "webm", "m4v"];
    const AUDIO_EXTS: &[&str] = &["mp3", "flac", "wav", "aac", "ogg", "m4a"];
    const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "svg", "heic"];
    const DOC_EXTS: &[&str] = &["pdf", "doc", "docx", "md", "txt", "epub"];
    const CODE_EXTS: &[&str] = &["rs", "ts", "js", "py", "go", "json", "toml", "yaml"];

    let matches_any = |list: &[&str]| list.iter().any(|c| ext.eq_ignore_ascii_case(c));
    if matches_any(DISK_EXTS) {
        (cpui::IconName::HardDrive, PALETTE_16[0]) // Azure
    } else if matches_any(ARCHIVE_EXTS) {
        (cpui::IconName::FileArchive, PALETTE_16[2]) // Sunset
    } else if matches_any(VIDEO_EXTS) {
        (cpui::IconName::FileVideo, PALETTE_16[5]) // Coral
    } else if matches_any(AUDIO_EXTS) {
        (cpui::IconName::FileAudio, PALETTE_16[9]) // Magenta
    } else if matches_any(IMAGE_EXTS) {
        (cpui::IconName::FileImage, PALETTE_16[1]) // Teal
    } else if matches_any(DOC_EXTS) {
        (cpui::IconName::FileText, PALETTE_16[4]) // Emerald
    } else if matches_any(CODE_EXTS) {
        (cpui::IconName::FileCode, PALETTE_16[8]) // Indigo
    } else {
        (cpui::IconName::Download, PALETTE_16[6]) // Sky
    }
}
