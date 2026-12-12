//! Native system tray & macOS menu bar speedometer integration.

use std::io::Cursor;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use anyhow::{Context, Result};
#[cfg(target_os = "macos")]
use baixar_core::ByteUnitSystem;
use baixar_core::{CoreSnapshot, Language, TurtleMode, format_tray_speed};
use muda::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

// Embed Baixar tray artwork directly into the binary.
#[cfg(target_os = "macos")]
const ICON_MAC_TEMPLATE_PNG: &[u8] =
    include_bytes!("../../../assets/tray/baixar-tray-dark-normal@2x.png");
#[cfg(not(target_os = "macos"))]
const ICON_COLOR_NORMAL_PNG: &[u8] =
    include_bytes!("../../../assets/tray/baixar-tray-colorful-normal.png");
#[cfg(not(target_os = "macos"))]
const ICON_COLOR_ACTIVE_PNG: &[u8] =
    include_bytes!("../../../assets/tray/baixar-tray-colorful-active.png");

const ID_TOGGLE_PANEL: &str = "baixar.toggle_panel";
const ID_NEW_TASK: &str = "baixar.new_task";
const ID_OPEN_TORRENT: &str = "baixar.open_torrent";
const ID_PAUSE_ALL: &str = "baixar.pause_all";
const ID_RESUME_ALL: &str = "baixar.resume_all";
const ID_LIMIT_OFF: &str = "baixar.limit.off";
const ID_LIMIT_ON: &str = "baixar.limit.on";
const ID_LIMIT_AUTO: &str = "baixar.limit.auto";
const ID_SETTINGS: &str = "baixar.settings";
const ID_QUIT: &str = "baixar.quit";

#[derive(Debug, Clone)]
pub enum TrayAction {
    TogglePanel { anchor: Option<(f64, f64)> },
    ShowNewTask,
    OpenTorrent,
    PauseAll,
    ResumeAll,
    SetTurtleMode(TurtleMode),
    OpenSettings,
    Quit,
}

/// Configure macOS application activation policy to `Accessory` so no Dock icon appears.
pub fn configure_tray_only_process() {
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
        use objc2_foundation::MainThreadMarker;

        if let Some(mtm) = MainThreadMarker::new() {
            let app = NSApplication::sharedApplication(mtm);
            app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        } else {
            tracing::warn!("configure_tray_only_process called off main thread");
        }
    }
}

pub struct TrayController {
    tray: TrayIcon,
    rx: Receiver<TrayAction>,
    icon_normal: Icon,
    icon_active: Icon,
    item_limit_off: CheckMenuItem,
    item_limit_on: CheckMenuItem,
    item_limit_auto: CheckMenuItem,
    #[cfg(target_os = "macos")]
    last_title: String,
    last_tooltip: String,
    last_active: bool,
    last_turtle: TurtleMode,
    last_language: Language,
}

impl TrayController {
    /// Must be called on the main UI thread after the event loop has initialized.
    pub fn init(
        language: Language,
        initial_turtle: TurtleMode,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        configure_tray_only_process();

        let (tx, rx) = channel::<TrayAction>();
        let wake_arc: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);

        install_event_handlers(tx, wake_arc);

        let (menu, item_limit_off, item_limit_on, item_limit_auto) =
            build_menu(language, initial_turtle)?;

        #[cfg(target_os = "macos")]
        let (icon_normal, icon_active) = {
            let tpl = decode_png_icon(ICON_MAC_TEMPLATE_PNG)?;
            (tpl.clone(), tpl)
        };
        #[cfg(not(target_os = "macos"))]
        let (icon_normal, icon_active) = (
            decode_png_icon(ICON_COLOR_NORMAL_PNG)?,
            decode_png_icon(ICON_COLOR_ACTIVE_PNG)?,
        );

        let builder = TrayIconBuilder::new()
            .with_id("baixar-tray")
            .with_icon(icon_normal.clone())
            .with_tooltip("Baixar")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false);

        #[cfg(target_os = "macos")]
        let builder = builder.with_icon_as_template(true);

        let tray = builder.build().context("failed to create system tray icon")?;

        Ok(Self {
            tray,
            rx,
            icon_normal,
            icon_active,
            item_limit_off,
            item_limit_on,
            item_limit_auto,
            #[cfg(target_os = "macos")]
            last_title: String::new(),
            last_tooltip: "Baixar".to_string(),
            last_active: false,
            last_turtle: initial_turtle,
            last_language: language,
        })
    }

    pub fn drain_actions(&self) -> Vec<TrayAction> {
        self.rx.try_iter().collect()
    }

    /// Update menu bar live speedometer, tooltip, icon state, and speed limit checkmarks.
    pub fn sync(&mut self, snap: &CoreSnapshot) {
        let stats = &snap.stats;
        let active = stats.active_tasks > 0 || stats.seeding_tasks > 0;
        let unit = snap.settings.general.byte_unit_system;

        // 1. Live macOS menu bar speedometer title.
        #[cfg(target_os = "macos")]
        {
            if snap.settings.general.tray_speedometer
                && (stats.total_download_speed > 0 || stats.total_upload_speed > 0)
            {
                let title = format_menu_bar_title(
                    stats.total_download_speed,
                    stats.total_upload_speed,
                    unit,
                );
                if title != self.last_title {
                    self.tray.set_title(Some(title.as_str()));
                    self.last_title = title;
                }
            } else if !self.last_title.is_empty() {
                self.tray.set_title(Some(""));
                self.last_title.clear();
            }
        }

        // 2. Active/normal tray icon state (Windows/Linux).
        #[cfg(not(target_os = "macos"))]
        {
            if active != self.last_active {
                let icon = if active {
                    self.icon_active.clone()
                } else {
                    self.icon_normal.clone()
                };
                let _ = self.tray.set_icon(Some(icon));
                self.last_active = active;
            }
        }
        #[cfg(target_os = "macos")]
        {
            let _ = (&self.icon_normal, &self.icon_active);
            self.last_active = active;
        }

        // 3. Tooltip text (zero allocation when idle & unchanged).
        if active {
            let tooltip = format!(
                "Baixar — ↓ {}  ↑ {} ({} active)",
                format_tray_speed(stats.total_download_speed, unit),
                format_tray_speed(stats.total_upload_speed, unit),
                stats.active_tasks + stats.seeding_tasks
            );
            if tooltip != self.last_tooltip {
                let _ = self.tray.set_tooltip(Some(&tooltip));
                self.last_tooltip = tooltip;
            }
        } else if self.last_tooltip != "Baixar" {
            let _ = self.tray.set_tooltip(Some("Baixar"));
            self.last_tooltip.clear();
            self.last_tooltip.push_str("Baixar");
        }

        // 4. Rebuild menu if language switched.
        let lang = snap.settings.general.language;
        let turtle = snap.speed_limit.mode;
        if lang != self.last_language {
            if let Ok((menu, off, on, auto)) = build_menu(lang, turtle) {
                self.tray.set_menu(Some(Box::new(menu)));
                self.item_limit_off = off;
                self.item_limit_on = on;
                self.item_limit_auto = auto;
                self.last_language = lang;
                self.last_turtle = turtle;
            }
        } else if turtle != self.last_turtle {
            self.item_limit_off.set_checked(turtle == TurtleMode::Off);
            self.item_limit_on.set_checked(turtle == TurtleMode::On);
            self.item_limit_auto.set_checked(turtle == TurtleMode::Auto);
            self.last_turtle = turtle;
        }
    }
}

#[cfg(target_os = "macos")]
fn format_menu_bar_title(down: u64, up: u64, unit: ByteUnitSystem) -> String {
    if down > 0 && up > 0 {
        format!(
            "↓{} ↑{}",
            format_tray_speed(down, unit),
            format_tray_speed(up, unit)
        )
    } else if down > 0 {
        format!("↓{}", format_tray_speed(down, unit))
    } else {
        format!("↑{}", format_tray_speed(up, unit))
    }
}

fn install_event_handlers(tx: Sender<TrayAction>, wake: Arc<dyn Fn() + Send + Sync>) {
    let tx_click = tx.clone();
    let wake_click = wake.clone();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            rect,
            ..
        } = event
        {
            let anchor = Some((
                rect.position.x + f64::from(rect.size.width) / 2.0,
                rect.position.y + f64::from(rect.size.height),
            ));
            let _ = tx_click.send(TrayAction::TogglePanel { anchor });
            wake_click();
        }
    }));

    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        let action = match event.id.0.as_str() {
            ID_TOGGLE_PANEL => Some(TrayAction::TogglePanel { anchor: None }),
            ID_NEW_TASK => Some(TrayAction::ShowNewTask),
            ID_OPEN_TORRENT => Some(TrayAction::OpenTorrent),
            ID_PAUSE_ALL => Some(TrayAction::PauseAll),
            ID_RESUME_ALL => Some(TrayAction::ResumeAll),
            ID_LIMIT_OFF => Some(TrayAction::SetTurtleMode(TurtleMode::Off)),
            ID_LIMIT_ON => Some(TrayAction::SetTurtleMode(TurtleMode::On)),
            ID_LIMIT_AUTO => Some(TrayAction::SetTurtleMode(TurtleMode::Auto)),
            ID_SETTINGS => Some(TrayAction::OpenSettings),
            ID_QUIT => Some(TrayAction::Quit),
            _ => None,
        };
        if let Some(action) = action {
            let _ = tx.send(action);
            wake();
        }
    }));
}

fn build_menu(
    lang: Language,
    turtle: TurtleMode,
) -> Result<(Menu, CheckMenuItem, CheckMenuItem, CheckMenuItem)> {
    let zh = matches!(lang, Language::ZhCn);
    let menu = Menu::new();

    let toggle = MenuItem::with_id(
        ID_TOGGLE_PANEL,
        if zh { "显示 / 隐藏主面板" } else { "Show / Hide Panel" },
        true,
        None,
    );
    let new_task = MenuItem::with_id(
        ID_NEW_TASK,
        if zh { "新建下载任务…" } else { "New Task…" },
        true,
        None,
    );
    let open_torrent = MenuItem::with_id(
        ID_OPEN_TORRENT,
        if zh { "打开种子文件…" } else { "Open Torrent File…" },
        true,
        None,
    );
    let pause_all = MenuItem::with_id(
        ID_PAUSE_ALL,
        if zh { "全部暂停" } else { "Pause All" },
        true,
        None,
    );
    let resume_all = MenuItem::with_id(
        ID_RESUME_ALL,
        if zh { "全部恢复" } else { "Resume All" },
        true,
        None,
    );

    let limit_off = CheckMenuItem::with_id(
        ID_LIMIT_OFF,
        if zh { "常规模式" } else { "Standard" },
        true,
        turtle == TurtleMode::Off,
        None,
    );
    let limit_on = CheckMenuItem::with_id(
        ID_LIMIT_ON,
        if zh { "限速模式" } else { "Limited" },
        true,
        turtle == TurtleMode::On,
        None,
    );
    let limit_auto = CheckMenuItem::with_id(
        ID_LIMIT_AUTO,
        if zh { "自动限速" } else { "Auto" },
        true,
        turtle == TurtleMode::Auto,
        None,
    );
    let limit_submenu = Submenu::with_items(
        if zh { "限速模式" } else { "Speed Limit" },
        true,
        &[&limit_off, &limit_on, &limit_auto],
    )?;

    let settings = MenuItem::with_id(
        ID_SETTINGS,
        if zh { "偏好设置…" } else { "Settings…" },
        true,
        None,
    );
    let quit = MenuItem::with_id(
        ID_QUIT,
        if zh { "退出 Baixar" } else { "Quit Baixar" },
        true,
        None,
    );

    menu.append_items(&[
        &toggle,
        &PredefinedMenuItem::separator(),
        &new_task,
        &open_torrent,
        &PredefinedMenuItem::separator(),
        &pause_all,
        &resume_all,
        &limit_submenu,
        &PredefinedMenuItem::separator(),
        &settings,
        &PredefinedMenuItem::separator(),
        &quit,
    ])?;

    Ok((menu, limit_off, limit_on, limit_auto))
}

fn decode_png_icon(bytes: &[u8]) -> Result<Icon> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().context("invalid png tray icon")?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf)?;
    let raw = &buf[..info.buffer_size()];

    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => raw
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => raw
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|c| [c[0], c[0], c[0], c[1]])
            .collect(),
        png::ColorType::Grayscale => raw
            .iter()
            .flat_map(|&g| [g, g, g, 255])
            .collect(),
        png::ColorType::Indexed => anyhow::bail!("unexpected indexed png after expand"),
    };

    Icon::from_rgba(rgba, info.width, info.height).context("failed to build tray icon RGBA")
}
