//! Baixar — Pure Rust + CPUI native macOS Sequoia / Tahoe Liquid Glass tray download manager.

mod i18n;
mod macos_glass;
mod state;
mod theme;
mod views;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use cpui::{App, AppControl, CursorIcon, IconName, Options, Scrollbar, ToastPosition, Ui, Window};
use baixar_core::{
    CoreCommand, CoreEvent, CoreHandle, CoreSnapshot, Language, ThemeMode, TurtleMode,
    format_bytes, format_speed, looks_like_download_text, start_core,
};
use baixar_tray::{TrayAction, TrayController};
use tracing::{error, info, warn};

use crate::i18n::Strings;
use crate::macos_glass::{
    attach_native_glass, bring_main_window_to_front, bring_window_to_front,
    is_main_window_frontmost, should_reduce_transparency, sync_native_appearance,
};
use crate::state::{
    AddTaskDraft, AddTaskTab, CachedSummary, DeleteConfirmState, DownloadsViewCache, PanelView,
    SettingsDraft, SettingsTab, TaskFilter, TaskSort,
};
use crate::theme::{
    GlassTokens, baixar_dark_theme, baixar_light_theme, download_color, to_cpui_appearance,
    upload_color,
};
use crate::views::glass::{
    PillStyle, capsule_icon_btn, glass_badge, glass_h_divider, glass_v_divider, mini_icon_btn,
    pill_button, squircle_icon, top_nav_item,
};

/// Default & minimum window dimensions (starts at narrowest compact width).
const DEFAULT_SIZE: (f32, f32) = (780.0, 660.0);
const MIN_SIZE: (f32, f32) = (780.0, 580.0);
const TITLEBAR_HEIGHT: f32 = 46.0;
const MAX_PENDING_TOASTS: usize = 8;
const TRANSPARENCY_CHECK_INTERVAL: Duration = Duration::from_secs(2);

struct BaixarApp {
    core: CoreHandle,
    tray: Option<TrayController>,
    core_events_rx: Receiver<CoreEvent>,
    initialized: bool,
    open_on_launch: bool,

    // Persistent navigation & view state (preserved across tab switches per Spec §6.4)
    view: PanelView,
    filter: TaskFilter,
    sort: TaskSort,
    search: String,
    selected_task_ids: HashSet<String>,
    expanded_rows: HashSet<String>,
    bt_file_drafts: HashMap<String, HashSet<usize>>,
    selection_drawer_open: bool,
    pending_delete: Option<DeleteConfirmState>,
    add_draft: AddTaskDraft,
    settings_draft: SettingsDraft,
    settings_tab: SettingsTab,

    // Revision-cached metrics & filtered/sorted downloads index
    summary: CachedSummary,
    downloads_cache: DownloadsViewCache,
    last_pruned_structure_rev: u64,

    // Native window & glass flags
    native_glass_attached: bool,
    reduced_transparency: bool,
    last_transparency_check: Instant,
    pending_hide_main: bool,
    pending_bring_to_front: bool,
    pending_position_anchor: Option<(f64, f64)>,
    pending_open_torrent_picker: bool,
    pending_toasts: VecDeque<(String, bool)>,
    last_synced_revision: u64,
    last_snapshot_theme: Option<ThemeMode>,
    last_snapshot_language: Option<Language>,
    live_language: Language,
}

impl BaixarApp {
    fn new(core: CoreHandle, open_on_launch: bool) -> Self {
        let initial = core.snapshot();
        let mut add_draft = AddTaskDraft::default();
        add_draft.reset_from_settings(&initial.settings);
        let settings_draft = SettingsDraft::from_settings(&initial.settings);
        let mut summary = CachedSummary::default();
        summary.sync_from(&initial);

        let (ev_tx, ev_rx) = channel::<CoreEvent>();
        let mut rx = core.subscribe_events();
        // Use a read-only `SnapshotReader` (no `CoreHandle` clone) so this thread never
        // keeps `cmd_tx` or `event_tx` alive and exits promptly when core shuts down.
        let snapshot_reader = core.snapshot_reader();
        std::thread::Builder::new()
            .name("baixar-event-bridge".to_string())
            .spawn(move || {
                loop {
                    match rx.blocking_recv() {
                        Ok(event) => {
                            dispatch_os_notification(&event, &snapshot_reader.snapshot());
                            if ev_tx.send(event).is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            warn!(skipped, "event bridge lagged behind core broadcast");
                            continue;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            })
            .expect("spawn event bridge thread");

        let initial_language = initial.settings.general.language;
        Self {
            core,
            tray: None,
            core_events_rx: ev_rx,
            initialized: false,
            open_on_launch,
            view: PanelView::Downloads,
            filter: TaskFilter::All,
            sort: TaskSort::Newest,
            search: String::new(),
            selected_task_ids: HashSet::new(),
            expanded_rows: HashSet::new(),
            bt_file_drafts: HashMap::new(),
            selection_drawer_open: false,
            pending_delete: None,
            add_draft,
            settings_draft,
            settings_tab: SettingsTab::General,
            summary,
            downloads_cache: DownloadsViewCache::default(),
            last_pruned_structure_rev: 0,
            native_glass_attached: false,
            reduced_transparency: should_reduce_transparency(),
            last_transparency_check: Instant::now(),
            pending_hide_main: false,
            pending_bring_to_front: false,
            pending_position_anchor: None,
            pending_open_torrent_picker: false,
            pending_toasts: VecDeque::with_capacity(MAX_PENDING_TOASTS),
            last_synced_revision: 0,
            last_snapshot_theme: None,
            last_snapshot_language: Some(initial_language),
            live_language: initial_language,
        }
    }

    fn main_window_options(&self) -> Options {
        let snap = self.core.snapshot();
        Options::new("Baixar")
            .size(DEFAULT_SIZE.0, DEFAULT_SIZE.1)
            .min_size(MIN_SIZE.0, MIN_SIZE.1)
            .centered()
            .integrated_title_bar(true)
            .transparent(true)
            .skip_taskbar(true)
            .appearance(to_cpui_appearance(snap.settings.general.theme))
            .themes(baixar_light_theme(), baixar_dark_theme())
    }

    fn show_or_open_main(&mut self, app: &mut AppControl<'_>, anchor: Option<(f64, f64)>) {
        self.pending_hide_main = false;
        self.pending_bring_to_front = true;
        if app.windows().contains(&Window::MAIN) {
            // Only re-center if the window was previously hidden; preserve user placement when raising.
            if !app.is_window_visible(Window::MAIN)
                && let Some(a) = anchor
            {
                self.pending_position_anchor = Some(a);
            }
            app.focus_window(Window::MAIN);
            bring_main_window_to_front();
        } else {
            if let Some(a) = anchor {
                self.pending_position_anchor = Some(a);
            }
            self.native_glass_attached = false;
            app.open_window(Window::MAIN, self.main_window_options());
        }
    }

    fn handle_tray_actions(&mut self, app: &mut AppControl<'_>) {
        let actions = match &self.tray {
            Some(t) => t.drain_actions(),
            None => Vec::new(),
        };
        let snap = self.core.snapshot();

        for action in actions {
            match action {
                TrayAction::TogglePanel { anchor } => {
                    let visible = app.is_window_visible(Window::MAIN);
                    if visible && is_main_window_frontmost(visible) {
                        app.hide_window(Window::MAIN);
                    } else {
                        self.show_or_open_main(app, anchor);
                    }
                }
                TrayAction::ShowNewTask => {
                    self.add_draft.reset_from_settings(&snap.settings);
                    self.add_draft.tab = AddTaskTab::Links;
                    self.view = PanelView::AddTask;
                    self.show_or_open_main(app, None);
                }
                TrayAction::OpenTorrent => {
                    self.add_draft.reset_from_settings(&snap.settings);
                    self.add_draft.tab = AddTaskTab::Torrent;
                    self.view = PanelView::AddTask;
                    self.pending_open_torrent_picker = true;
                    self.show_or_open_main(app, None);
                }
                TrayAction::PauseAll => self.core.send(CoreCommand::PauseAll),
                TrayAction::ResumeAll => self.core.send(CoreCommand::ResumeAll),
                TrayAction::SetTurtleMode(mode) => {
                    self.core.send(CoreCommand::SetTurtleMode(mode));
                }
                TrayAction::OpenSettings => {
                    self.settings_draft = SettingsDraft::from_settings(&snap.settings);
                    self.view = PanelView::Settings;
                    self.show_or_open_main(app, None);
                }
                TrayAction::Quit => {
                    self.core
                        .shutdown_and_wait(std::time::Duration::from_millis(500));
                    app.quit();
                    return;
                }
            }
        }
    }

    fn switch_view(&mut self, next: PanelView) {
        if self.view == PanelView::AddTask && next != PanelView::AddTask {
            // Release potentially multi-MB `.torrent` buffers when navigating away.
            self.add_draft.torrent_bytes = None;
            self.add_draft.torrent_preview = None;
            self.add_draft.torrent_selected_files.clear();
            self.add_draft.torrent_error = None;
        }
        self.view = next;
    }

    fn drain_core_events(&mut self, window_visible: bool) {
        for ev in self.core_events_rx.try_iter() {
            // While hidden in the menu bar, OS notifications already report completions/failures;
            // skip queuing UI toasts so `pending_toasts` never grows unboundedly.
            if !window_visible {
                continue;
            }
            let item = match ev {
                CoreEvent::Toast { message, is_error } => (message, is_error),
                CoreEvent::TaskCompleted { name, .. } => (format!("下载完成: {name}"), false),
                CoreEvent::TaskFailed { name, message, .. } => {
                    (format!("下载失败 ({name}): {message}"), true)
                }
            };
            if self.pending_toasts.len() >= MAX_PENDING_TOASTS {
                self.pending_toasts.pop_front();
            }
            self.pending_toasts.push_back(item);
        }
    }

    fn handle_dropped_files(&mut self, ui: &mut Ui<'_>, snap: &CoreSnapshot) {
        let dropped: Vec<_> = ui.dropped_files().to_vec();
        for path in dropped {
            let is_torrent = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("torrent"));
            if !is_torrent {
                continue;
            }
            match std::fs::read(&path) {
                Ok(bytes) => {
                    self.add_draft.reset_from_settings(&snap.settings);
                    self.add_draft.load_torrent_bytes(bytes);
                    self.view = PanelView::AddTask;
                    break;
                }
                Err(err) => {
                    ui.toast(format!("无法读取种子文件: {err}")).danger();
                }
            }
        }
    }

    fn open_add_task_view(&mut self, ui: &Ui<'_>, snap: &CoreSnapshot, tab: AddTaskTab) {
        self.add_draft.reset_from_settings(&snap.settings);
        self.add_draft.tab = tab;
        if tab == AddTaskTab::Links
            && snap.settings.general.autofill_clipboard
            && let Some(clip) = ui.clipboard_text()
            && looks_like_download_text(&clip)
        {
            self.add_draft.urls_text = clip.trim().to_string();
        }
        self.view = PanelView::AddTask;
    }

    fn toggle_theme_quick(&mut self, ui: &mut Ui<'_>, snap: &CoreSnapshot, currently_dark: bool) {
        let next_mode = if currently_dark {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
        let mut next_settings = (*snap.settings).clone();
        next_settings.general.theme = next_mode;
        self.settings_draft.settings.general.theme = next_mode;
        ui.set_appearance(to_cpui_appearance(next_mode));
        sync_native_appearance(ui, next_mode);
        self.core
            .send(CoreCommand::UpdateSettings(Box::new(next_settings)));
    }

    fn prune_stale_selections(&mut self, snap: &CoreSnapshot) {
        if self.last_pruned_structure_rev == snap.tasks_structure_rev {
            return;
        }
        self.last_pruned_structure_rev = snap.tasks_structure_rev;
        if self.selected_task_ids.is_empty()
            && self.expanded_rows.is_empty()
            && self.bt_file_drafts.is_empty()
        {
            return;
        }
        self.selected_task_ids
            .retain(|id| self.summary.task_ids.contains(id));
        self.expanded_rows
            .retain(|id| self.summary.task_ids.contains(id));
        self.bt_file_drafts
            .retain(|id, _| self.summary.task_ids.contains(id));
        if self.selected_task_ids.is_empty() {
            self.selection_drawer_open = false;
        }
    }
}

impl App for BaixarApp {
    fn update(&mut self, app: &mut AppControl<'_>) {
        if !self.initialized {
            self.initialized = true;
            let waker = app.waker();
            let core_waker = waker.clone();
            self.core.set_wake_callback(move || core_waker.wake());

            let snap = self.core.snapshot();
            let tray_waker = waker;
            match TrayController::init(
                snap.settings.general.language,
                snap.speed_limit.mode,
                move || tray_waker.wake(),
            ) {
                Ok(mut controller) => {
                    controller.sync(&snap);
                    self.tray = Some(controller);
                    info!("system tray initialized");
                }
                Err(err) => {
                    error!("failed to initialize system tray: {err}");
                    self.open_on_launch = true;
                }
            }

            if self.open_on_launch {
                self.show_or_open_main(app, None);
            }
        }

        let main_visible = app.is_window_visible(Window::MAIN);
        self.drain_core_events(main_visible);
        self.handle_tray_actions(app);

        if app.reopened() {
            self.show_or_open_main(app, None);
        }

        let snap = self.core.snapshot();
        if snap.revision != self.last_synced_revision {
            self.last_synced_revision = snap.revision;
            self.summary.sync_from(&snap);
            if let Some(tray) = &mut self.tray {
                tray.sync(&snap);
            }
        }
    }

    fn close_requested(&mut self, _window: Window) -> bool {
        self.pending_hide_main = true;
        false
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        if std::mem::take(&mut self.pending_hide_main) {
            ui.hide_window();
            return;
        }

        let snap = self.core.snapshot();
        self.summary.sync_from(&snap);
        self.prune_stale_selections(&snap);

        if self.last_snapshot_language != Some(snap.settings.general.language) {
            self.live_language = snap.settings.general.language;
            self.settings_draft.settings.general.language = snap.settings.general.language;
            self.last_snapshot_language = Some(snap.settings.general.language);
        }

        let s = Strings::of(self.live_language);
        let unit = snap.settings.general.byte_unit_system;
        let dark = ui.theme().is_dark();
        if self.last_transparency_check.elapsed() >= TRANSPARENCY_CHECK_INTERVAL {
            self.reduced_transparency = should_reduce_transparency();
            self.last_transparency_check = Instant::now();
        }
        let g = GlassTokens::resolve(dark, self.reduced_transparency);

        ui.set_toast_position(ToastPosition::BottomRight);

        // Attach macOS native NSVisualEffectView backdrop once the window handle is live.
        if !self.native_glass_attached && attach_native_glass(ui, dark) {
            self.native_glass_attached = true;
        }

        // Ensure window is activated and raised above other apps (including across macOS Spaces).
        if std::mem::take(&mut self.pending_bring_to_front) {
            bring_window_to_front(ui);
        }

        // Sync appearance whenever persisted theme changes (avoids 1-frame flicker during live switch).
        if self.last_snapshot_theme != Some(snap.settings.general.theme) {
            ui.set_appearance(to_cpui_appearance(snap.settings.general.theme));
            sync_native_appearance(ui, snap.settings.general.theme);
            self.settings_draft.settings.general.theme = snap.settings.general.theme;
            self.last_snapshot_theme = Some(snap.settings.general.theme);
        }

        // Center cleanly inside current work area if revealed from tray when offscreen.
        if self.pending_position_anchor.take().is_some()
            && let Some(monitor) = ui.window_monitor()
        {
            let (win_w, win_h) = ui.window_size();
            let area = monitor.work_area;
            let x = (area.x + (area.w - win_w) * 0.5).max(area.x + 12.0);
            let y = (area.y + (area.h - win_h) * 0.42).max(area.y + 12.0);
            ui.set_window_position(x, y);
        }

        if std::mem::take(&mut self.pending_open_torrent_picker) {
            let dlg = cpui::FileDialog::open_file()
                .title(s.pick("打开种子文件", "Open Torrent File"))
                .filter("BitTorrent", &["torrent"]);
            ui.show_file_dialog("add_task_torrent_file", dlg);
        }

        while let Some((msg, is_error)) = self.pending_toasts.pop_front() {
            if is_error {
                ui.toast(msg).danger();
            } else {
                ui.toast(msg).success();
            }
        }

        self.handle_dropped_files(ui, &snap);

        let insets = ui.title_bar_insets();
        // Reserve native macOS traffic lights clearance (16px, 16px) even in offscreen test frames.
        let traffic_left = if cfg!(target_os = "macos") {
            insets.left.max(78.0)
        } else {
            insets.left
        };

        // ROOT CONTAINER MUST STAY 100% TRANSPARENT so native NSVisualEffectView shines through (Spec §2).
        ui.stack().fill().children(|ui| {
            // ── Full-Width Top-to-Bottom Liquid Glass Shell (no left sidebar) ──
            ui.column()
                .fill()
                .bg_gradient(g.canvas_gradient)
                .children(|ui| {
                    // Unified Transparent Top Navigation Bar (Brand + Horizontal Nav + Actions).
                    self.render_titlebar(ui, &snap, traffic_left, g, s);
                    glass_h_divider(ui, g);

                    // Main Content Body (flex-1 min-h-0).
                    ui.stack().fill().children(|ui| {
                        ui.column().fill().children(|ui| {
                            self.render_main_body(ui, &snap, g, s);
                        });

                        // Floating Centered Status Pill above bottom bar when transfers/sync active (Spec §2).
                        if snap.stats.active_tasks > 0 || snap.tracker_syncing {
                            self.render_floating_status_pill(ui, &snap, unit, g, s);
                        }
                    });

                    // Expandable Selected Items Drawer above Bottom Bar (Spec §5.5).
                    if self.view == PanelView::Downloads
                        && self.selection_drawer_open
                        && !self.selected_task_ids.is_empty()
                    {
                        self.render_selection_drawer(ui, &snap, unit, g, s);
                    }

                    // Fixed Bottom Action Bar (Spec §5.5).
                    glass_h_divider(ui, g);
                    self.render_bottom_bar(ui, &snap, unit, g, s);
                });

            // Frosted Glass Delete Confirmation Modal Overlay (Spec §2).
            if self.pending_delete.is_some() {
                self.render_delete_modal(ui, g, s);
            }
        });
    }
}

impl BaixarApp {
    fn render_titlebar(
        &mut self,
        ui: &mut Ui<'_>,
        snap: &CoreSnapshot,
        traffic_left: f32,
        g: &GlassTokens,
        s: Strings,
    ) {
        let unread_str = if snap.unread_notifications > 0 {
            Some(snap.unread_notifications.to_string())
        } else {
            None
        };

        ui.row()
            .w_fill()
            .h(TITLEBAR_HEIGHT)
            .pl(traffic_left)
            .pr(14)
            .gap(8)
            .items_center()
            .bg(g.bar_bg)
            .drag_window()
            .children(|ui| {
                // Horizontal Top Navigation Strip (starts cleanly right after macOS traffic lights).
                ui.row()
                    .gap(2)
                    .items_center()
                    .layout_priority(1.0)
                    .children(|ui| {
                        if top_nav_item(
                            ui,
                            s.pick("全部", "All"),
                            (self.summary.all_count > 0)
                                .then_some(self.summary.all_count_str.as_str()),
                            self.view == PanelView::Downloads && self.filter == TaskFilter::All,
                            false,
                            g,
                        ) {
                            self.switch_view(PanelView::Downloads);
                            self.filter = TaskFilter::All;
                        }

                        if top_nav_item(
                            ui,
                            s.pick("进行中", "Active"),
                            (self.summary.active_count > 0)
                                .then_some(self.summary.active_count_str.as_str()),
                            self.view == PanelView::Downloads && self.filter == TaskFilter::Active,
                            false,
                            g,
                        ) {
                            self.switch_view(PanelView::Downloads);
                            self.filter = TaskFilter::Active;
                        }

                        if top_nav_item(
                            ui,
                            s.pick("已完成", "Done"),
                            (self.summary.completed_count > 0)
                                .then_some(self.summary.completed_count_str.as_str()),
                            self.view == PanelView::Downloads
                                && self.filter == TaskFilter::Completed,
                            false,
                            g,
                        ) {
                            self.switch_view(PanelView::Downloads);
                            self.filter = TaskFilter::Completed;
                        }

                        if top_nav_item(
                            ui,
                            s.pick("异常", "Failed"),
                            (self.summary.error_count > 0)
                                .then_some(self.summary.error_count_str.as_str()),
                            self.view == PanelView::Downloads && self.filter == TaskFilter::Error,
                            self.summary.error_count > 0,
                            g,
                        ) {
                            self.switch_view(PanelView::Downloads);
                            self.filter = TaskFilter::Error;
                        }

                        ui.row().px(3).items_center().children(|ui| {
                            glass_v_divider(ui, 14.0, g);
                        });

                        if top_nav_item(
                            ui,
                            s.pick("概览", "Overview"),
                            None,
                            self.view == PanelView::Dashboard,
                            false,
                            g,
                        ) {
                            self.switch_view(PanelView::Dashboard);
                        }

                        if top_nav_item(
                            ui,
                            s.pick("通知", "Alerts"),
                            unread_str.as_deref(),
                            self.view == PanelView::Notifications,
                            snap.unread_notifications > 0,
                            g,
                        ) {
                            self.switch_view(PanelView::Notifications);
                        }

                        if top_nav_item(
                            ui,
                            s.pick("设置", "Settings"),
                            None,
                            self.view == PanelView::Settings,
                            false,
                            g,
                        ) {
                            if self.view != PanelView::Settings {
                                self.settings_draft =
                                    SettingsDraft::from_settings(&snap.settings);
                            }
                            self.switch_view(PanelView::Settings);
                        }
                    });

                ui.spacer();

                // Primary full-rounded New Task pill button.
                if pill_button(
                    ui,
                    s.pick("新建", "New"),
                    Some(IconName::Plus),
                    PillStyle::Primary,
                    false,
                    g,
                ) {
                    self.open_add_task_view(ui, snap, AddTaskTab::Links);
                }

                // Right-side Liquid Glass Capsule Action Group (Spec §5.1).
                ui.row()
                    .px(4)
                    .py(3)
                    .gap(2)
                    .items_center()
                    .bg(g.capsule_bg)
                    .border(1, g.capsule_border)
                    .rounded_full()
                    .children(|ui| {
                        let theme_icon = if g.dark {
                            IconName::Sun
                        } else {
                            IconName::Moon
                        };
                        if capsule_icon_btn(ui, theme_icon, false, false, g) {
                            self.toggle_theme_quick(ui, snap, g.dark);
                        }

                        if capsule_icon_btn(ui, IconName::Refresh, false, false, g) {
                            self.core.send(CoreCommand::SyncTrackers);
                            ui.toast(s.pick("正在同步公共 Tracker…", "Syncing trackers…"));
                        }

                        if capsule_icon_btn(ui, IconName::EyeOff, false, false, g) {
                            ui.hide_window();
                        }
                    });
            });
    }

    fn render_main_body(
        &mut self,
        ui: &mut Ui<'_>,
        snap: &CoreSnapshot,
        g: &GlassTokens,
        s: Strings,
    ) {
        match self.view {
            PanelView::Downloads => {
                let mut dl_actions = None;

                ui.column()
                    .fill()
                    .max_w(920)
                    .self_center()
                    .px(16)
                    .pt(14)
                    .pb(12)
                    .children(|ui| {
                        dl_actions = Some(views::downloads::render_downloads(
                            ui,
                            snap,
                            &self.core,
                            self.filter,
                            &mut self.sort,
                            &mut self.search,
                            &mut self.downloads_cache,
                            &mut self.selected_task_ids,
                            &mut self.expanded_rows,
                            &mut self.bt_file_drafts,
                            g,
                            s,
                        ));
                    });

                if let Some(act) = dl_actions {
                    if act.open_add_task {
                        self.open_add_task_view(ui, snap, AddTaskTab::Links);
                    }
                    if let Some(del) = act.request_delete {
                        self.pending_delete = Some(del);
                    }
                }
            }
            PanelView::AddTask => {
                if views::add_task::render_add_task(
                    ui,
                    snap,
                    &mut self.add_draft,
                    &self.core,
                    g,
                    s,
                ) {
                    self.view = PanelView::Downloads;
                }
            }
            PanelView::Dashboard => {
                views::dashboard::render_dashboard(ui, snap, &self.summary, &self.core, g, s);
            }
            PanelView::Notifications => {
                if let Some(tid) = views::notifications::render_notifications(
                    ui,
                    snap,
                    &self.summary,
                    &self.core,
                    g,
                    s,
                ) {
                    self.view = PanelView::Downloads;
                    self.filter = TaskFilter::All;
                    self.expanded_rows.insert(tid);
                }
            }
            PanelView::Settings => {
                let live = views::settings::render_settings(
                    ui,
                    snap,
                    &mut self.settings_draft,
                    &mut self.settings_tab,
                    &self.core,
                    g,
                    s,
                );
                if let Some(lang) = live.language {
                    self.live_language = lang;
                }
                let _ = live.theme;
            }
        }
    }

    fn render_floating_status_pill(
        &self,
        ui: &mut Ui<'_>,
        snap: &CoreSnapshot,
        unit: baixar_core::ByteUnitSystem,
        g: &GlassTokens,
        s: Strings,
    ) {
        ui.row()
            .absolute()
            .inset_x(0)
            .bottom(14)
            .justify_center()
            .children(|ui| {
                ui.row()
                    .px(16)
                    .py(7)
                    .gap(10)
                    .items_center()
                    .bg(g.status_pill_bg)
                    .border(1, g.status_pill_border)
                    .rounded_full()
                    .tabular_nums(true)
                    .children(|ui| {
                        ui.row().size(8, 8).bg(g.primary).rounded_full();
                        if snap.tracker_syncing {
                            ui.text(s.pick("正在同步公共 Tracker 列表…", "Syncing public trackers…"))
                                .text_size(12)
                                .font_medium()
                                .text_color(g.text);
                        } else {
                            ui.text(format!(
                                "{} {} · ↓ {} · ↑ {}",
                                snap.stats.active_tasks,
                                s.pick("项任务正在传输", "active transfers"),
                                format_speed(snap.stats.total_download_speed, unit),
                                format_speed(snap.stats.total_upload_speed, unit)
                            ))
                            .text_size(11.5)
                            .mono()
                            .font_medium()
                            .text_color(g.text);
                        }
                    });
            });
    }

    fn render_selection_drawer(
        &mut self,
        ui: &mut Ui<'_>,
        snap: &CoreSnapshot,
        unit: baixar_core::ByteUnitSystem,
        g: &GlassTokens,
        s: Strings,
    ) {
        let selected_count = self.selected_task_ids.len();
        let mut remove_id: Option<String> = None;

        ui.column()
            .w_fill()
            .max_h(210)
            .px(20)
            .py(12)
            .gap(8)
            .bg(g.popover_bg)
            .border(1, g.popover_border)
            .rounded_t(14)
            .children(|ui| {
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text(format!(
                        "{} ({})",
                        s.pick("已选任务清单", "Selected Tasks"),
                        selected_count
                    ))
                    .text_size(13)
                    .font_semibold()
                    .text_color(g.text);
                    ui.spacer();
                    if pill_button(
                        ui,
                        s.pick("清空全部", "Clear all"),
                        None,
                        PillStyle::Subtle,
                        false,
                        g,
                    ) {
                        self.selected_task_ids.clear();
                        self.selection_drawer_open = false;
                    }
                    if mini_icon_btn(ui, IconName::ChevronDown, Some(g.text_muted), g) {
                        self.selection_drawer_open = false;
                    }
                });

                glass_h_divider(ui, g);

                ui.scroll()
                    .w_fill()
                    .max_h(135)
                    .scrollbar(Scrollbar::Hover)
                    .gap(4)
                    .children(|ui| {
                        for task in snap.tasks.iter() {
                            if !self.selected_task_ids.contains(&task.id) {
                                continue;
                            }
                            let bytes = task.total_bytes.max(task.downloaded_bytes);
                            ui.key(&task.id, |ui| {
                                ui.row()
                                    .w_fill()
                                    .px(8)
                                    .py(5)
                                    .gap(8)
                                    .items_center()
                                    .rounded(7)
                                    .hover(|st| st.bg(g.capsule_hover_bg))
                                    .children(|ui| {
                                        ui.text(&task.name)
                                            .text_size(12.5)
                                            .text_color(g.text)
                                            .truncate();
                                        ui.spacer();
                                        ui.text(format_bytes(bytes, unit))
                                            .text_size(11.5)
                                            .text_color(g.text_muted);
                                        if mini_icon_btn(ui, IconName::Close, Some(g.text_muted), g)
                                        {
                                            remove_id = Some(task.id.clone());
                                        }
                                    });
                            });
                        }
                    });
            });

        if let Some(id) = remove_id {
            self.selected_task_ids.remove(&id);
            if self.selected_task_ids.is_empty() {
                self.selection_drawer_open = false;
            }
        }
    }

    fn render_bottom_bar(
        &mut self,
        ui: &mut Ui<'_>,
        snap: &CoreSnapshot,
        unit: baixar_core::ByteUnitSystem,
        g: &GlassTokens,
        s: Strings,
    ) {
        let in_selection_mode =
            self.view == PanelView::Downloads && !self.selected_task_ids.is_empty();

        ui.row()
            .w_fill()
            .h(52)
            .px(20)
            .gap(12)
            .items_center()
            .bg(g.bar_bg)
            .tabular_nums(true)
            .children(|ui| {
                if in_selection_mode {
                    let selected_bytes: u64 = snap
                        .tasks
                        .iter()
                        .filter(|t| self.selected_task_ids.contains(&t.id))
                        .map(|t| t.total_bytes.max(t.downloaded_bytes))
                        .sum();
                    let count = self.selected_task_ids.len();

                    // Clickable expandable selection summary pill (Spec §5.5).
                    let (_, pill_resp) = ui
                        .row()
                        .h(30)
                        .px(12)
                        .gap(6)
                        .items_center()
                        .bg(g.primary.alpha(0.14))
                        .border(1, g.primary.alpha(0.32))
                        .rounded_full()
                        .children_with_response(|ui| {
                            ui.text(format!(
                                "{} {} {}",
                                s.pick("已选", "Selected"),
                                count,
                                s.pick("项", "items")
                            ))
                            .text_size(12.5)
                            .font_semibold()
                            .text_color(g.primary);
                            ui.icon(if self.selection_drawer_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronUp
                            })
                            .size(13)
                            .text_color(g.primary);
                        });
                    if pill_resp.hovered() {
                        ui.set_cursor(CursorIcon::Pointer);
                    }
                    if pill_resp.clicked() {
                        self.selection_drawer_open = !self.selection_drawer_open;
                    }

                    ui.text(format!(
                        "{}: {}",
                        s.pick("合计体积", "Total size"),
                        format_bytes(selected_bytes, unit)
                    ))
                    .text_size(12)
                    .mono()
                    .font_medium()
                    .text_color(g.text_muted);

                    ui.spacer();

                    if pill_button(
                        ui,
                        s.pick("暂停所选", "Pause"),
                        Some(IconName::Pause),
                        PillStyle::Glass,
                        false,
                        g,
                    ) {
                        for id in &self.selected_task_ids {
                            self.core.send(CoreCommand::PauseTask(id.clone()));
                        }
                    }

                    if pill_button(
                        ui,
                        s.pick("继续所选", "Resume"),
                        Some(IconName::Play),
                        PillStyle::Glass,
                        false,
                        g,
                    ) {
                        for id in &self.selected_task_ids {
                            self.core.send(CoreCommand::ResumeTask(id.clone()));
                        }
                    }

                    let remove_label = format!("{} ({count})", s.pick("移除所选", "Remove"));
                    if pill_button(
                        ui,
                        &remove_label,
                        Some(IconName::Trash),
                        PillStyle::Danger,
                        false,
                        g,
                    ) {
                        let ids: Vec<String> = self.selected_task_ids.iter().cloned().collect();
                        self.pending_delete = Some(DeleteConfirmState {
                            summary_label: format!(
                                "{} {}",
                                ids.len(),
                                s.pick("项已选任务", "selected tasks")
                            ),
                            task_ids: ids,
                            delete_files: false,
                        });
                    }
                } else {
                    // Normal telemetry & quick control bottom bar.
                    let next_mode = match snap.speed_limit.mode {
                        TurtleMode::Off => TurtleMode::On,
                        TurtleMode::On => TurtleMode::Auto,
                        TurtleMode::Auto => TurtleMode::Off,
                    };
                    let limit_icon = match snap.speed_limit.mode {
                        TurtleMode::Off => IconName::Zap,
                        TurtleMode::On => IconName::Timer,
                        TurtleMode::Auto => IconName::Clock,
                    };
                    if pill_button(
                        ui,
                        s.turtle_label(snap.speed_limit.mode),
                        Some(limit_icon),
                        if snap.speed_limit.mode == TurtleMode::Off {
                            PillStyle::Glass
                        } else {
                            PillStyle::Primary
                        },
                        false,
                        g,
                    ) {
                        self.core.send(CoreCommand::SetTurtleMode(next_mode));
                    }

                    glass_v_divider(ui, 16.0, g);

                    ui.text(format!(
                        "↓ {}",
                        format_speed(snap.stats.total_download_speed, unit)
                    ))
                    .text_size(12)
                    .mono()
                    .font_semibold()
                    .text_color(download_color(g.dark));

                    ui.text(format!(
                        "↑ {}",
                        format_speed(snap.stats.total_upload_speed, unit)
                    ))
                    .text_size(12)
                    .mono()
                    .font_semibold()
                    .text_color(upload_color(g.dark));

                    ui.spacer();

                    if snap.stats.active_tasks + snap.stats.waiting_tasks + snap.stats.seeding_tasks
                        > 0
                        && pill_button(
                            ui,
                            s.pick("全部暂停", "Pause All"),
                            Some(IconName::Pause),
                            PillStyle::Glass,
                            false,
                            g,
                        )
                    {
                        self.core.send(CoreCommand::PauseAll);
                    }

                    if snap.stats.paused_tasks > 0
                        && pill_button(
                            ui,
                            s.pick("全部继续", "Resume All"),
                            Some(IconName::Play),
                            PillStyle::Glass,
                            false,
                            g,
                        )
                    {
                        self.core.send(CoreCommand::ResumeAll);
                    }

                    if snap.bt_ready {
                        glass_badge(
                            ui,
                            s.pick("HTTP + BT 就绪", "HTTP + BT Ready"),
                            g.success.alpha(0.15),
                            g.success_text,
                        );
                    } else {
                        glass_badge(
                            ui,
                            s.pick("启动引擎中", "Booting"),
                            g.warning.alpha(0.15),
                            g.warning_text,
                        );
                    }
                }
            });
    }

    fn render_delete_modal(&mut self, ui: &mut Ui<'_>, g: &GlassTokens, s: Strings) {
        let Some(mut confirm) = self.pending_delete.clone() else {
            return;
        };
        let mut close_modal = false;

        ui.column()
            .absolute()
            .inset(0)
            .center()
            .bg(g.scrim)
            .children(|ui| {
                ui.column()
                    .w(420)
                    .p(20)
                    .gap(14)
                    .bg(g.popover_bg)
                    .border(1, g.popover_border)
                    .rounded(18)
                    .children(|ui| {
                        ui.row().w_fill().items_center().gap(12).children(|ui| {
                            squircle_icon(ui, g.danger, IconName::Trash, 34.0, 17.0);
                            ui.column().w_fill().gap(2).children(|ui| {
                                ui.text(s.pick("确认移除下载任务", "Confirm Task Removal"))
                                    .text_size(15.5)
                                    .font_semibold()
                                    .text_color(g.text);
                                ui.text(format!("“{}”", confirm.summary_label))
                                    .text_size(12.5)
                                    .text_color(g.text_muted)
                                    .truncate();
                            });
                        });

                        ui.checkbox(
                            &mut confirm.delete_files,
                            s.pick(
                                "同时删除本地已下载文件（遵循废纸篓/永久删除设置）",
                                "Also remove local downloaded files",
                            ),
                        );

                        glass_h_divider(ui, g);

                        ui.row().w_fill().items_center().gap(8).children(|ui| {
                            ui.spacer();
                            if pill_button(
                                ui,
                                s.pick("取消", "Cancel"),
                                None,
                                PillStyle::Glass,
                                false,
                                g,
                            ) {
                                close_modal = true;
                            }
                            if pill_button(
                                ui,
                                s.pick("确认移除", "Remove"),
                                Some(IconName::Trash),
                                PillStyle::Danger,
                                false,
                                g,
                            ) {
                                for id in &confirm.task_ids {
                                    self.core.send(CoreCommand::RemoveTask {
                                        id: id.clone(),
                                        delete_files: confirm.delete_files,
                                    });
                                    self.selected_task_ids.remove(id);
                                    self.expanded_rows.remove(id);
                                    self.bt_file_drafts.remove(id);
                                }
                                close_modal = true;
                            }
                        });
                    });
            });

        if close_modal {
            self.pending_delete = None;
        } else {
            self.pending_delete = Some(confirm);
        }
    }
}

#[cfg(target_os = "macos")]
fn macos_notification_init_result() -> &'static Result<String, String> {
    static READY: std::sync::OnceLock<Result<String, String>> = std::sync::OnceLock::new();
    READY.get_or_init(|| {
        let bundle_id = crate::macos_glass::resolve_notification_bundle_id();
        match notify_rust::set_application(&bundle_id) {
            Ok(()) => Ok(bundle_id),
            Err(err) => {
                warn!(
                    bundle_id = %bundle_id,
                    "failed to bind macOS notification bundle identifier ({err}); suppressing native banner to avoid AppleScript prompt"
                );
                Err(format!("bundle_id={bundle_id}: {err}"))
            }
        }
    })
}

fn ensure_os_notifications_initialized() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_notification_init_result().is_ok()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

fn dispatch_os_notification(event: &CoreEvent, snap: &CoreSnapshot) {
    let s = Strings::of(snap.settings.general.language);
    match event {
        CoreEvent::TaskCompleted {
            name, final_path, ..
        } => {
            if snap.settings.general.notify_on_complete && ensure_os_notifications_initialized() {
                let summary = s.pick("Baixar — 下载完成", "Baixar — Download Complete");
                if let Err(err) = notify_rust::Notification::new()
                    .summary(summary)
                    .body(name)
                    .show()
                {
                    warn!("failed to send OS completion notification: {err}");
                }
            }
            if snap.settings.general.auto_open_on_complete && !final_path.trim().is_empty() {
                baixar_core::open_task_file(final_path);
            }
        }
        CoreEvent::TaskFailed { name, message, .. }
            if snap.settings.general.notify_on_error && ensure_os_notifications_initialized() =>
        {
            let summary = match snap.settings.general.language {
                Language::ZhCn => format!("Baixar — 下载失败: {name}"),
                Language::EnUs => format!("Baixar — Download Failed: {name}"),
            };
            if let Err(err) = notify_rust::Notification::new()
                .summary(&summary)
                .body(message)
                .show()
            {
                warn!("failed to send OS error notification: {err}");
            }
        }
        _ => {}
    }
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("baixar {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "Baixar {} — Native pure-Rust system tray download manager\n\n\
             Usage: baixar [OPTIONS]\n\n\
             Options:\n  \
             --show, --open   Open the main window immediately on launch\n  \
             -V, --version    Print version information\n  \
             -h, --help       Print this help message",
            env!("CARGO_PKG_VERSION")
        );
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new(
                    "info,librqbit=error,librqbit_dht=error,librqbit_utp=error,librqbit_lsd=error,librqbit_upnp=error,librqbit_tracker_comms=error",
                )
            }),
        )
        .init();

    let open_on_launch = args.iter().any(|a| a == "--show" || a == "--open");

    let core = start_core(None)?;
    let initial = core.snapshot();

    let base_options = Options::new("Baixar")
        .appearance(to_cpui_appearance(initial.settings.general.theme))
        .themes(baixar_light_theme(), baixar_dark_theme());

    let app = BaixarApp::new(core, open_on_launch);
    cpui::run_in_background(base_options, app).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpui::{Context, Offscreen};
    use baixar_core::db::TaskDatabase;
    use baixar_core::{
        BtExtension, DownloadErrorCode, DownloadTask, TaskFile, TaskStatus, TaskType,
    };
    use std::collections::HashMap;
    use std::path::Path;

    /// Composite the transparent Liquid Glass frame over a simulated blurred macOS Sequoia/Tahoe
    /// desktop wallpaper so offscreen PNG previews accurately display the translucent glass depth.
    fn save_glass_preview_png(
        path: &Path,
        width: u32,
        height: u32,
        pixels: &[u32],
        dark: bool,
    ) {
        let mut rgba_out = Vec::with_capacity(pixels.len() * 4);
        let w = width.max(1) as f32;
        let h = height.max(1) as f32;

        for y in 0..height {
            let v = y as f32 / h;
            for x in 0..width {
                let u = x as f32 / w;
                // Soft macOS Sequoia/Tahoe wallpaper gradient backdrop (light airy pastel / dark aurora).
                let (bg_r, bg_g, bg_b) = if dark {
                    let r = 18.0 + 36.0 * (1.0 - u) * (1.0 - v) + 28.0 * u * v;
                    let g = 24.0 + 48.0 * u * (1.0 - v) + 22.0 * (1.0 - u) * v;
                    let b = 46.0 + 78.0 * (1.0 - v * 0.5) + 32.0 * u;
                    (r, g, b)
                } else {
                    let r = 198.0 + 44.0 * (1.0 - u) + 12.0 * v;
                    let g = 216.0 + 28.0 * u * (1.0 - v) + 10.0 * v;
                    let b = 242.0 + 13.0 * (1.0 - v);
                    (r, g, b)
                };

                let px = pixels[(y * width + x) as usize];
                let a = ((px >> 24) & 0xff) as f32 / 255.0;
                let fg_r = ((px >> 16) & 0xff) as f32;
                let fg_g = ((px >> 8) & 0xff) as f32;
                let fg_b = (px & 0xff) as f32;

                // CPUI offscreen pixels are premultiplied ARGB (`0xAARRGGBB`); Porter-Duff over.
                let out_r = (fg_r + bg_r * (1.0 - a)).clamp(0.0, 255.0) as u8;
                let out_g = (fg_g + bg_g * (1.0 - a)).clamp(0.0, 255.0) as u8;
                let out_b = (fg_b + bg_b * (1.0 - a)).clamp(0.0, 255.0) as u8;
                rgba_out.extend_from_slice(&[out_r, out_g, out_b, 255]);
            }
        }

        let file = std::fs::File::create(path).unwrap();
        let writer = std::io::BufWriter::new(file);
        let mut enc = png::Encoder::new(writer, width, height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&rgba_out).unwrap();
    }

    #[test]
    fn renders_all_liquid_glass_views_in_light_and_dark_modes() {
        let dir = tempfile::tempdir().unwrap();
        {
            let db = TaskDatabase::open(dir.path()).unwrap();
            let now = chrono::Utc::now().timestamp_millis();
            let tasks = vec![
                DownloadTask {
                    id: "demo-1".into(),
                    name: "macOS-Sequoia-15.4-Installer.iso".into(),
                    task_type: TaskType::Http,
                    status: TaskStatus::Paused,
                    progress: 0.64,
                    total_bytes: 3_200_000_000,
                    downloaded_bytes: 2_048_000_000,
                    uploaded_bytes: 0,
                    download_speed: 0,
                    upload_speed: 0,
                    eta_seconds: 0,
                    connections: 8,
                    save_dir: "/Users/demo/Downloads".into(),
                    filename: "macOS-Sequoia-15.4-Installer.iso".into(),
                    final_path: "/Users/demo/Downloads/macOS-Sequoia-15.4-Installer.iso".into(),
                    uris: vec!["https://cdn.example.com/macOS-Sequoia-15.4-Installer.iso".into()],
                    headers: HashMap::new(),
                    user_agent: None,
                    referer: None,
                    cookie: None,
                    proxy: None,
                    split: 8,
                    dl_limit: 0,
                    ul_limit: 0,
                    created_at: now - 300_000,
                    updated_at: now,
                    finished_at: None,
                    error_code: None,
                    error_message: None,
                    files: vec![TaskFile {
                        index: 0,
                        path: "macOS-Sequoia-15.4-Installer.iso".into(),
                        size: 3_200_000_000,
                        completed_bytes: 2_048_000_000,
                        selected: true,
                    }],
                    bt: None,
                },
                DownloadTask {
                    id: "demo-2".into(),
                    name: "Rust-1.100-Toolchains-Archive".into(),
                    task_type: TaskType::Bt,
                    status: TaskStatus::Completed,
                    progress: 1.0,
                    total_bytes: 1_450_000_000,
                    downloaded_bytes: 1_450_000_000,
                    uploaded_bytes: 620_000_000,
                    download_speed: 0,
                    upload_speed: 0,
                    eta_seconds: 0,
                    connections: 0,
                    save_dir: "/Users/demo/Downloads".into(),
                    filename: "Rust-1.100-Toolchains-Archive".into(),
                    final_path: "/Users/demo/Downloads/Rust-1.100-Toolchains-Archive".into(),
                    uris: vec![],
                    headers: HashMap::new(),
                    user_agent: None,
                    referer: None,
                    cookie: None,
                    proxy: None,
                    split: 1,
                    dl_limit: 0,
                    ul_limit: 0,
                    created_at: now - 600_000,
                    updated_at: now,
                    finished_at: Some(now - 60_000),
                    error_code: None,
                    error_message: None,
                    files: vec![
                        TaskFile {
                            index: 0,
                            path: "README.md".into(),
                            size: 12_000,
                            completed_bytes: 12_000,
                            selected: true,
                        },
                        TaskFile {
                            index: 1,
                            path: "toolchain-aarch64.tar.xz".into(),
                            size: 1_449_988_000,
                            completed_bytes: 1_449_988_000,
                            selected: true,
                        },
                    ],
                    bt: Some(BtExtension {
                        info_hash: "cab507494d02ebb1178b38f2e9d7be299c86b862".into(),
                        peers: 14,
                        seeds: 6,
                        ratio: 0.43,
                        trackers: vec!["udp://tracker.opentrackr.org:1337/announce".into()],
                        selected_files: vec![0, 1],
                        ..Default::default()
                    }),
                },
                DownloadTask {
                    id: "demo-3".into(),
                    name: "4K-Nature-Documentary-HDR.mkv".into(),
                    task_type: TaskType::Http,
                    status: TaskStatus::Completed,
                    progress: 1.0,
                    total_bytes: 2_100_000_000,
                    downloaded_bytes: 2_100_000_000,
                    uploaded_bytes: 0,
                    download_speed: 0,
                    upload_speed: 0,
                    eta_seconds: 0,
                    connections: 0,
                    save_dir: "/Users/demo/Movies".into(),
                    filename: "4K-Nature-Documentary-HDR.mkv".into(),
                    final_path: "/Users/demo/Movies/4K-Nature-Documentary-HDR.mkv".into(),
                    uris: vec!["https://media.example.com/4K-Nature-Documentary-HDR.mkv".into()],
                    headers: HashMap::new(),
                    user_agent: None,
                    referer: None,
                    cookie: None,
                    proxy: None,
                    split: 16,
                    dl_limit: 0,
                    ul_limit: 0,
                    created_at: now - 720_000,
                    updated_at: now,
                    finished_at: Some(now - 120_000),
                    error_code: None,
                    error_message: None,
                    files: vec![],
                    bt: None,
                },
                DownloadTask {
                    id: "demo-4".into(),
                    name: "broken-mirror-package.dmg".into(),
                    task_type: TaskType::Http,
                    status: TaskStatus::Error,
                    progress: 0.12,
                    total_bytes: 420_000_000,
                    downloaded_bytes: 50_400_000,
                    uploaded_bytes: 0,
                    download_speed: 0,
                    upload_speed: 0,
                    eta_seconds: 0,
                    connections: 0,
                    save_dir: "/Users/demo/Downloads".into(),
                    filename: "broken-mirror-package.dmg".into(),
                    final_path: "/Users/demo/Downloads/broken-mirror-package.dmg".into(),
                    uris: vec!["https://mirror.example.com/broken-mirror-package.dmg".into()],
                    headers: HashMap::new(),
                    user_agent: None,
                    referer: None,
                    cookie: None,
                    proxy: None,
                    split: 4,
                    dl_limit: 0,
                    ul_limit: 0,
                    created_at: now - 900_000,
                    updated_at: now,
                    finished_at: None,
                    error_code: Some(DownloadErrorCode::DlNotFound),
                    error_message: Some("HTTP 404 Not Found".into()),
                    files: vec![],
                    bt: None,
                },
            ];
            db.upsert_tasks_batch(&tasks).unwrap();
            db.add_transfer_delta(5_648_400_000, 620_000_000).unwrap();
        }

        let core = start_core(Some(dir.path().to_path_buf())).unwrap();
        let mut app = BaixarApp::new(core.clone(), false);
        let preview_dir =
            std::env::var_os("BAIXAR_RENDER_PREVIEW_DIR").map(std::path::PathBuf::from);
        if let Some(p) = &preview_dir {
            let _ = std::fs::create_dir_all(p);
        }

        for (tag, theme, is_dark) in [
            ("glass-light", baixar_light_theme(), false),
            ("glass-dark", baixar_dark_theme(), true),
        ] {
            let mut target =
                Offscreen::new_transparent(DEFAULT_SIZE.0, DEFAULT_SIZE.1, 2.0).unwrap();
            let mut ctx = Context::new(theme);

            for (name, view) in [
                ("downloads", PanelView::Downloads),
                ("dashboard", PanelView::Dashboard),
                ("settings", PanelView::Settings),
                ("add-task", PanelView::AddTask),
                ("notifications", PanelView::Notifications),
            ] {
                app.view = view;
                if view == PanelView::Downloads {
                    app.selected_task_ids.clear();
                    app.selected_task_ids.insert("demo-1".into());
                    app.selected_task_ids.insert("demo-3".into());
                    app.expanded_rows.clear();
                    app.expanded_rows.insert("demo-2".into());
                } else {
                    app.selected_task_ids.clear();
                }

                ctx.frame(&mut target, &mut app);
                let snap = target.snapshot();
                assert_eq!(snap.width, (DEFAULT_SIZE.0 * 2.0) as u32);
                assert_eq!(snap.height, (DEFAULT_SIZE.1 * 2.0) as u32);
                assert!(!snap.pixels.is_empty());
                if let Some(p) = &preview_dir {
                    save_glass_preview_png(
                        &p.join(format!("{tag}-{name}.png")),
                        snap.width,
                        snap.height,
                        &snap.pixels,
                        is_dark,
                    );
                }
            }
        }

        core.shutdown_and_wait(Duration::from_secs(2));
    }

    #[test]
    fn hidden_window_does_not_accumulate_pending_toasts_and_visible_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let core = start_core(Some(dir.path().to_path_buf())).unwrap();
        let mut app = BaixarApp::new(core.clone(), false);

        // Trigger many toast events via invalid empty-URL AddHttp commands.
        for _ in 0..32 {
            core.send(CoreCommand::AddHttp(baixar_core::CreateHttpTaskRequest {
                url: String::new(),
                ..Default::default()
            }));
        }
        std::thread::sleep(Duration::from_millis(120));

        // While hidden, draining must discard UI toasts so memory never grows unboundedly.
        app.drain_core_events(false);
        assert!(app.pending_toasts.is_empty());

        // While visible, pending toasts must stay capped at MAX_PENDING_TOASTS.
        for _ in 0..32 {
            core.send(CoreCommand::AddHttp(baixar_core::CreateHttpTaskRequest {
                url: String::new(),
                ..Default::default()
            }));
        }
        std::thread::sleep(Duration::from_millis(120));
        app.drain_core_events(true);
        assert!(app.pending_toasts.len() <= MAX_PENDING_TOASTS);

        core.shutdown_and_wait(Duration::from_secs(2));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_notification_bundle_id_resolves_without_applescript_prompt() {
        let bundle_id = crate::macos_glass::resolve_notification_bundle_id();
        assert!(
            !bundle_id.is_empty() && bundle_id.contains('.'),
            "expected LaunchServices bundle identifier, got {bundle_id:?}"
        );
        assert_ne!(bundle_id, "use_default");
        // Verify initialization never panics or triggers an AppleScript prompt; under a restricted
        // CI/Seatbelt sandbox that blocks `usernoted` Mach IPC, `set_application` gracefully falls
        // back to `Err` and suppresses native banners.
        match macos_notification_init_result() {
            Ok(bound) => assert_eq!(bound, &bundle_id),
            Err(msg) => assert!(
                msg.contains(&bundle_id),
                "unexpected init error message: {msg}"
            ),
        }
    }
}
