//! Unified download coordinator bridging SQLite, Settings, HTTP engine, BT engine, Speed Limits, and Trackers.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use chrono::Utc;
use parking_lot::{Condvar, Mutex, RwLock};
use reqwest::Client;
use tokio::sync::{broadcast, mpsc, watch};
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use crate::bt_engine::{BtEngine, BtKnownState, BtTaskSnapshot, parse_torrent_preview};
use crate::db::TaskDatabase;
use crate::error::{CoreError, CoreResult, DownloadErrorCode};
use crate::host_limits::HostLimits;
use crate::http_engine::{
    HttpDownloadJob, HttpDownloadOutcome, HttpProgressTracker, build_http_client,
    filename_from_url, run_http_download,
};
use crate::model::{
    AppNotification, BtExtension, CoreCommand, CoreEvent, CoreSnapshot, CreateHttpTaskRequest,
    CreateMagnetTaskRequest, CreateTorrentTaskRequest, DownloadTask, GlobalStats,
    NotificationKind, SpeedLimitState, SpeedPoint, TaskFile, TaskStatus, TaskType, TrackerEntry,
    TransferStats,
};
use crate::sanitize::{incomplete_path, part_state_path, sanitize_filename};
use crate::rpc::{
    BrowserDispatchFn, BrowserRpcAction, BrowserRpcReply, BrowserRpcServer, BrowserTaskSpec,
};
use crate::settings::{
    AppSettings, FileDeletionMode, SettingsStore, TurtleMode, default_data_dir,
};
use crate::speed_limit::{BandwidthLimiter, compute_effective_limits_now};
use crate::tracker::sync_tracker_lists;
use crate::url_parser::{extract_magnet_display_name, extract_magnet_info_hash};

const SPEED_HISTORY_CAP: usize = 120;
const ACTIVE_TICK_MS: u64 = 500;
const IDLE_TICK_MS: u64 = 2500;

type WakeCallback = Arc<RwLock<Option<Arc<dyn Fn() + Send + Sync>>>>;
type ShutdownSignal = Arc<(Mutex<bool>, Condvar)>;
type SharedEventTx = Arc<RwLock<Option<broadcast::Sender<CoreEvent>>>>;

/// Lightweight read-only snapshot handle that does not own command or event senders,
/// preventing reference cycles in background observer threads.
#[derive(Clone)]
pub struct SnapshotReader {
    snapshot: Arc<RwLock<Arc<CoreSnapshot>>>,
    rev_rx: watch::Receiver<u64>,
}

impl SnapshotReader {
    pub fn snapshot(&self) -> Arc<CoreSnapshot> {
        self.snapshot.read().clone()
    }

    pub fn subscribe_revisions(&self) -> watch::Receiver<u64> {
        self.rev_rx.clone()
    }
}

/// Thread-safe handle held by UI and Tray layers to query snapshots and dispatch commands.
#[derive(Clone)]
pub struct CoreHandle {
    cmd_tx: mpsc::UnboundedSender<CoreCommand>,
    snapshot: Arc<RwLock<Arc<CoreSnapshot>>>,
    rev_rx: watch::Receiver<u64>,
    event_tx: SharedEventTx,
    wake_cb: WakeCallback,
    shutdown_done: ShutdownSignal,
    data_dir: PathBuf,
}

impl CoreHandle {
    pub fn send(&self, cmd: CoreCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    /// Request graceful shutdown and wait until persistence finishes (or timeout elapses).
    pub fn shutdown_and_wait(&self, timeout: Duration) {
        let _ = self.cmd_tx.send(CoreCommand::Shutdown);
        let (lock, cvar) = &*self.shutdown_done;
        let mut done = lock.lock();
        if !*done {
            cvar.wait_for(&mut done, timeout);
        }
    }

    pub fn snapshot(&self) -> Arc<CoreSnapshot> {
        self.snapshot.read().clone()
    }

    pub fn snapshot_reader(&self) -> SnapshotReader {
        SnapshotReader {
            snapshot: self.snapshot.clone(),
            rev_rx: self.rev_rx.clone(),
        }
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<CoreEvent> {
        if let Some(tx) = self.event_tx.read().as_ref() {
            tx.subscribe()
        } else {
            let (tx, rx) = broadcast::channel(1);
            drop(tx);
            rx
        }
    }

    /// Register a wake callback (e.g., `cpui::Waker::wake`) invoked whenever snapshot changes.
    pub fn set_wake_callback(&self, cb: impl Fn() + Send + Sync + 'static) {
        *self.wake_cb.write() = Some(Arc::new(cb));
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }
}

struct ActiveHttpRuntime {
    cancel: CancellationToken,
    tracker: Arc<HttpProgressTracker>,
    handle: tokio::task::JoinHandle<()>,
    last_bytes: u64,
    last_sample: Instant,
    smoothed_speed: f64,
}

enum InternalEvent {
    HttpResolved {
        task_id: String,
        filename: String,
        final_path: PathBuf,
        total_bytes: u64,
    },
    HttpFinished {
        task_id: String,
        result: CoreResult<HttpDownloadOutcome>,
    },
    TrackersSynced {
        result: CoreResult<Vec<TrackerEntry>>,
    },
    BtReady {
        engine: Arc<BtEngine>,
    },
    BtInitFailed {
        message: String,
    },
    BrowserRpc {
        action: BrowserRpcAction,
        reply: tokio::sync::oneshot::Sender<Result<BrowserRpcReply, String>>,
    },
}

/// Start the background Tokio download engine and return a thread-safe [`CoreHandle`].
pub fn start_core(data_dir_override: Option<PathBuf>) -> CoreResult<CoreHandle> {
    let data_dir = data_dir_override.unwrap_or_else(default_data_dir);
    std::fs::create_dir_all(&data_dir)?;

    let settings_store = SettingsStore::new(&data_dir);
    let settings = settings_store.load()?;
    let db = Arc::new(TaskDatabase::open(&data_dir)?);

    let mut tasks = db.load_all_tasks()?;
    // Interrupted in-flight HTTP downloads come back cleanly as Paused until resumed.
    let mut interrupted_tasks = Vec::new();
    for task in &mut tasks {
        task.download_speed = 0;
        task.upload_speed = 0;
        task.eta_seconds = 0;
        task.connections = 0;
        if task.task_type == TaskType::Http
            && matches!(
                task.status,
                TaskStatus::Downloading | TaskStatus::Finalizing | TaskStatus::Queued
            )
        {
            task.status = TaskStatus::Paused;
            interrupted_tasks.push(task.clone());
        }
    }
    if !interrupted_tasks.is_empty() {
        let _ = db.upsert_tasks_batch(&interrupted_tasks);
    }

    let transfer = db.load_transfer_totals()?;
    let notifications = db.load_notifications()?;
    let (trackers, tracker_last_sync_at) = db.load_trackers()?;
    let speed_limit = compute_effective_limits_now(&settings.speed_limit);

    let initial_stats = compute_global_stats(tasks.iter());
    let unread_notifications = notifications.iter().filter(|n| !n.read).count();

    let task_arcs: Vec<Arc<DownloadTask>> = tasks.into_iter().map(Arc::new).collect();
    let initial_tasks_slice: Arc<[Arc<DownloadTask>]> = Arc::from(task_arcs.as_slice());
    let settings_arc = Arc::new(settings.clone());
    let notifications_arc: Arc<[AppNotification]> = Arc::from(notifications.as_slice());
    let trackers_arc: Arc<[TrackerEntry]> = Arc::from(trackers.as_slice());
    let empty_history: Arc<[SpeedPoint]> = Arc::from([]);

    let initial_snapshot = Arc::new(CoreSnapshot {
        tasks: initial_tasks_slice.clone(),
        stats: initial_stats,
        speed_history: empty_history.clone(),
        transfer,
        settings: settings_arc.clone(),
        speed_limit,
        notifications: notifications_arc.clone(),
        unread_notifications,
        trackers: trackers_arc.clone(),
        tracker_syncing: false,
        tracker_last_sync_at,
        bt_ready: false,
        revision: 1,
        tasks_structure_rev: 1,
        notifications_rev: 1,
    });

    let snapshot = Arc::new(RwLock::new(initial_snapshot));
    let (rev_tx, rev_rx) = watch::channel(1u64);
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (raw_event_tx, _) = broadcast::channel(128);
    let event_tx: SharedEventTx = Arc::new(RwLock::new(Some(raw_event_tx)));
    let wake_cb: WakeCallback = Arc::new(RwLock::new(None));
    let shutdown_done: ShutdownSignal = Arc::new((Mutex::new(false), Condvar::new()));

    let handle = CoreHandle {
        cmd_tx,
        snapshot: snapshot.clone(),
        rev_rx: rev_rx.clone(),
        event_tx: event_tx.clone(),
        wake_cb: wake_cb.clone(),
        shutdown_done: shutdown_done.clone(),
        data_dir: data_dir.clone(),
    };

    let rt_data_dir = data_dir;
    std::thread::Builder::new()
        .name("baixar-core-rt".to_string())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_name("baixar-worker")
                .build()
                .expect("failed to build tokio runtime");
            runtime.block_on(async move {
                let mut runner = CoreRunner::new(
                    rt_data_dir,
                    settings_store,
                    db,
                    settings,
                    settings_arc,
                    task_arcs,
                    initial_tasks_slice,
                    initial_stats,
                    transfer,
                    notifications,
                    notifications_arc,
                    trackers,
                    trackers_arc,
                    empty_history,
                    tracker_last_sync_at,
                    speed_limit,
                    snapshot,
                    rev_tx,
                    rev_rx,
                    event_tx,
                    wake_cb,
                );
                runner.run(cmd_rx).await;
            });
            let (lock, cvar) = &*shutdown_done;
            *lock.lock() = true;
            cvar.notify_all();
        })?;

    Ok(handle)
}

struct CoreRunner {
    data_dir: PathBuf,
    settings_store: SettingsStore,
    db: Arc<TaskDatabase>,
    settings: AppSettings,
    cached_settings_arc: Arc<AppSettings>,
    shared_http_client: Option<Client>,
    host_limits: Arc<HostLimits>,
    tasks: HashMap<String, Arc<DownloadTask>>,
    task_order: Vec<String>,
    cached_tasks_arc: Arc<[Arc<DownloadTask>]>,
    cached_stats: GlobalStats,
    tasks_dirty: bool,
    tasks_structure_rev: u64,
    rqbit_to_task: HashMap<usize, String>,
    infohash_to_task: HashMap<String, String>,
    bt_known_states: HashMap<usize, BtKnownState>,
    bt_has_torrents: bool,
    active_http: HashMap<String, ActiveHttpRuntime>,
    bt_engine: Option<Arc<BtEngine>>,
    browser_rpc: Option<BrowserRpcServer>,
    global_dl_limiter: Arc<BandwidthLimiter>,
    speed_limit: SpeedLimitState,
    speed_history: VecDeque<SpeedPoint>,
    cached_speed_history_arc: Arc<[SpeedPoint]>,
    speed_history_dirty: bool,
    transfer: TransferStats,
    pending_db_dl_delta: u64,
    pending_db_ul_delta: u64,
    notifications: Vec<AppNotification>,
    cached_notifications_arc: Arc<[AppNotification]>,
    notifications_rev: u64,
    trackers: Vec<TrackerEntry>,
    cached_trackers_arc: Arc<[TrackerEntry]>,
    tracker_syncing: bool,
    tracker_last_sync_at: Option<i64>,
    snapshot: Arc<RwLock<Arc<CoreSnapshot>>>,
    rev_tx: watch::Sender<u64>,
    rev_rx: watch::Receiver<u64>,
    event_tx: SharedEventTx,
    wake_cb: WakeCallback,
    internal_tx: mpsc::UnboundedSender<InternalEvent>,
    internal_rx: Option<mpsc::UnboundedReceiver<InternalEvent>>,
    revision: AtomicU64,
    dirty_tasks: HashSet<String>,
    last_db_flush: Instant,
    bt_completed_notified: HashSet<String>,
    bt_seeding_started: HashMap<String, Instant>,
    last_bt_bytes: HashMap<String, (u64, u64)>,
    recent_browser_handoffs: HashMap<String, (Instant, String)>,
}

impl Drop for CoreRunner {
    fn drop(&mut self) {
        *self.event_tx.write() = None;
        *self.wake_cb.write() = None;
    }
}

impl CoreRunner {
    #[allow(clippy::too_many_arguments)]
    fn new(
        data_dir: PathBuf,
        settings_store: SettingsStore,
        db: Arc<TaskDatabase>,
        settings: AppSettings,
        cached_settings_arc: Arc<AppSettings>,
        initial_tasks: Vec<Arc<DownloadTask>>,
        cached_tasks_arc: Arc<[Arc<DownloadTask>]>,
        cached_stats: GlobalStats,
        transfer: TransferStats,
        notifications: Vec<AppNotification>,
        cached_notifications_arc: Arc<[AppNotification]>,
        trackers: Vec<TrackerEntry>,
        cached_trackers_arc: Arc<[TrackerEntry]>,
        cached_speed_history_arc: Arc<[SpeedPoint]>,
        tracker_last_sync_at: Option<i64>,
        speed_limit: SpeedLimitState,
        snapshot: Arc<RwLock<Arc<CoreSnapshot>>>,
        rev_tx: watch::Sender<u64>,
        rev_rx: watch::Receiver<u64>,
        event_tx: SharedEventTx,
        wake_cb: WakeCallback,
    ) -> Self {
        let mut tasks = HashMap::with_capacity(initial_tasks.len());
        let mut task_order = Vec::with_capacity(initial_tasks.len());
        let mut bt_completed_notified = HashSet::new();
        let mut infohash_to_task = HashMap::new();
        for task in initial_tasks {
            if matches!(task.status, TaskStatus::Completed | TaskStatus::Seeding) {
                bt_completed_notified.insert(task.id.clone());
            }
            if let Some(bt) = &task.bt
                && !bt.info_hash.is_empty()
            {
                infohash_to_task.insert(bt.info_hash.to_ascii_lowercase(), task.id.clone());
            }
            task_order.push(task.id.clone());
            tasks.insert(task.id.clone(), task);
        }

        let global_dl_limiter = Arc::new(BandwidthLimiter::new(speed_limit.effective_download));
        let (internal_tx, internal_rx) = mpsc::unbounded_channel();

        Self {
            data_dir,
            settings_store,
            db,
            settings,
            cached_settings_arc,
            shared_http_client: None,
            host_limits: Arc::new(HostLimits::new()),
            tasks,
            task_order,
            cached_tasks_arc,
            cached_stats,
            tasks_dirty: false,
            tasks_structure_rev: 1,
            rqbit_to_task: HashMap::new(),
            infohash_to_task,
            bt_known_states: HashMap::new(),
            bt_has_torrents: false,
            active_http: HashMap::new(),
            bt_engine: None,
            browser_rpc: None,
            global_dl_limiter,
            speed_limit,
            speed_history: VecDeque::with_capacity(SPEED_HISTORY_CAP),
            cached_speed_history_arc,
            speed_history_dirty: false,
            transfer,
            pending_db_dl_delta: 0,
            pending_db_ul_delta: 0,
            notifications,
            cached_notifications_arc,
            notifications_rev: 1,
            trackers,
            cached_trackers_arc,
            tracker_syncing: false,
            tracker_last_sync_at,
            snapshot,
            rev_tx,
            rev_rx,
            event_tx,
            wake_cb,
            internal_tx,
            internal_rx: Some(internal_rx),
            revision: AtomicU64::new(1),
            dirty_tasks: HashSet::new(),
            last_db_flush: Instant::now(),
            bt_completed_notified,
            bt_seeding_started: HashMap::new(),
            last_bt_bytes: HashMap::new(),
            recent_browser_handoffs: HashMap::new(),
        }
    }

    fn mark_tasks_mutated(&mut self) {
        self.tasks_dirty = true;
    }

    fn mark_tasks_structure_changed(&mut self) {
        self.tasks_dirty = true;
        self.tasks_structure_rev = self.tasks_structure_rev.wrapping_add(1);
    }

    fn emit_event(&self, event: CoreEvent) {
        if let Some(tx) = self.event_tx.read().as_ref() {
            let _ = tx.send(event);
        }
    }

    fn is_active_loop(&self) -> bool {
        if !self.active_http.is_empty() || !self.dirty_tasks.is_empty() {
            return true;
        }
        if self.pending_db_dl_delta > 0 || self.pending_db_ul_delta > 0 {
            return true;
        }
        if self
            .speed_history
            .back()
            .is_some_and(|p| p.down > 0 || p.up > 0)
        {
            return true;
        }
        if self.bt_has_torrents
            && self.tasks.values().any(|t| {
                t.task_type.is_bt()
                    && matches!(
                        t.status,
                        TaskStatus::FetchingMetadata
                            | TaskStatus::Downloading
                            | TaskStatus::Finalizing
                    )
            })
        {
            return true;
        }
        false
    }

    fn next_tick_delay(&self) -> Duration {
        if self.is_active_loop() {
            Duration::from_millis(ACTIVE_TICK_MS)
        } else {
            Duration::from_millis(IDLE_TICK_MS)
        }
    }

    fn get_or_build_shared_http_client(&mut self) -> Option<Client> {
        if let Some(c) = &self.shared_http_client {
            return Some(c.clone());
        }
        match build_http_client(&self.settings.download, &self.settings.proxy, None) {
            Ok(client) => {
                self.shared_http_client = Some(client.clone());
                Some(client)
            }
            Err(err) => {
                warn!("failed to build cached shared HTTP client: {err}");
                None
            }
        }
    }

    fn refresh_settings_cache(&mut self) {
        self.cached_settings_arc = Arc::new(self.settings.clone());
    }

    fn refresh_notifications_cache(&mut self) {
        self.cached_notifications_arc = Arc::from(self.notifications.as_slice());
        self.notifications_rev = self.notifications_rev.wrapping_add(1);
    }

    fn refresh_trackers_cache(&mut self) {
        self.cached_trackers_arc = Arc::from(self.trackers.as_slice());
    }

    async fn run(&mut self, mut cmd_rx: mpsc::UnboundedReceiver<CoreCommand>) {
        let mut internal_rx = self.internal_rx.take().expect("internal_rx");

        // Boot embedded BitTorrent engine asynchronously so UI & HTTP are instant.
        {
            let data_dir = self.data_dir.clone();
            let settings = self.settings.clone();
            let trackers: Vec<String> = self
                .trackers
                .iter()
                .filter(|t| t.enabled)
                .map(|t| t.url.clone())
                .collect();
            let tx = self.internal_tx.clone();
            tokio::spawn(async move {
                match BtEngine::start(&data_dir, &settings, &trackers).await {
                    Ok(engine) => {
                        let _ = tx.send(InternalEvent::BtReady {
                            engine: Arc::new(engine),
                        });
                    }
                    Err(err) => {
                        error!("failed to start embedded BitTorrent engine: {err}");
                        let _ = tx.send(InternalEvent::BtInitFailed {
                            message: err.to_string(),
                        });
                    }
                }
            });
        }

        self.reconcile_browser_rpc().await;

        // Trigger initial tracker sync if auto-sync enabled and stale/empty.
        if self.settings.tracker.auto_sync {
            let interval_ms = i64::from(self.settings.tracker.sync_interval_hours) * 3_600_000;
            let now = Utc::now().timestamp_millis();
            let stale = self
                .tracker_last_sync_at
                .map(|ts| now - ts >= interval_ms)
                .unwrap_or(true);
            if self.trackers.is_empty() || stale {
                self.start_tracker_sync();
            }
        }

        let sleep = tokio::time::sleep(self.next_tick_delay());
        tokio::pin!(sleep);

        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => {
                    match cmd {
                        None | Some(CoreCommand::Shutdown) => {
                            self.handle_shutdown().await;
                            break;
                        }
                        Some(cmd) => {
                            self.handle_command(cmd).await;
                            self.schedule_queued_http();
                            self.publish_snapshot(None);
                            // Snap immediately to active cadence when work starts.
                            if self.is_active_loop() {
                                sleep.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(ACTIVE_TICK_MS));
                            }
                        }
                    }
                }
                Some(ev) = internal_rx.recv() => {
                    self.handle_internal(ev).await;
                    self.schedule_queued_http();
                    self.publish_snapshot(None);
                    if self.is_active_loop() {
                        sleep.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(ACTIVE_TICK_MS));
                    }
                }
                _ = &mut sleep => {
                    let (changed, stats) = self.on_tick().await;
                    if changed {
                        self.publish_snapshot(stats);
                    }
                    sleep.as_mut().reset(tokio::time::Instant::now() + self.next_tick_delay());
                }
            }
        }
    }

    async fn handle_command(&mut self, cmd: CoreCommand) {
        match cmd {
            CoreCommand::AddHttp(req) => self.cmd_add_http(req),
            CoreCommand::AddMagnet(req) => self.cmd_add_magnet(req).await,
            CoreCommand::AddTorrent(req) => self.cmd_add_torrent(req).await,
            CoreCommand::PauseTask(id) => self.cmd_pause_task(&id).await,
            CoreCommand::ResumeTask(id) => self.cmd_resume_task(&id).await,
            CoreCommand::StopSeeding(id) => self.cmd_stop_seeding(&id).await,
            CoreCommand::RetryTask(id) => self.cmd_retry_task(&id).await,
            CoreCommand::RemoveTask { id, delete_files } => {
                self.cmd_remove_task(&id, delete_files).await;
            }
            CoreCommand::PauseAll => {
                let ids: Vec<String> = self
                    .tasks
                    .values()
                    .filter(|t| t.status.is_pausable())
                    .map(|t| t.id.clone())
                    .collect();
                for id in ids {
                    self.cmd_pause_task(&id).await;
                }
            }
            CoreCommand::ResumeAll => {
                let ids: Vec<String> = self
                    .tasks
                    .values()
                    .filter(|t| t.status == TaskStatus::Paused)
                    .map(|t| t.id.clone())
                    .collect();
                for id in ids {
                    self.cmd_resume_task(&id).await;
                }
            }
            CoreCommand::ClearStopped => {
                let _ = self.clear_stopped_tasks().await;
            }
            CoreCommand::UpdateBtSelectedFiles { id, selected_files } => {
                self.cmd_update_bt_selected_files(&id, selected_files).await;
            }
            CoreCommand::SetTurtleMode(mode) => {
                self.settings.speed_limit.turtle = mode;
                self.refresh_settings_cache();
                let _ = self.settings_store.save(&self.settings);
                self.refresh_speed_limits();
            }
            CoreCommand::UpdateSettings(new_settings) => {
                let mut updated = *new_settings;
                updated.clamp_in_place();
                let http_client_changed = updated.proxy != self.settings.proxy
                    || updated.download.connect_timeout_secs
                        != self.settings.download.connect_timeout_secs
                    || updated.download.socket_timeout_secs
                        != self.settings.download.socket_timeout_secs;
                let browser_rpc_changed = updated.browser != self.settings.browser;
                self.settings = updated;
                self.refresh_settings_cache();
                if http_client_changed {
                    self.shared_http_client = None;
                }
                if browser_rpc_changed {
                    self.reconcile_browser_rpc().await;
                }
                if let Err(err) = self.settings_store.save(&self.settings) {
                    self.emit_toast(format!("保存设置失败: {err}"), true);
                } else {
                    self.refresh_speed_limits();
                }
            }
            CoreCommand::SyncTrackers => self.start_tracker_sync(),
            CoreCommand::MarkAllNotificationsRead => {
                for n in &mut self.notifications {
                    n.read = true;
                }
                self.refresh_notifications_cache();
                let _ = self.db.mark_all_notifications_read();
            }
            CoreCommand::ClearNotifications => {
                self.notifications.clear();
                self.refresh_notifications_cache();
                let _ = self.db.clear_notifications();
            }
            CoreCommand::Shutdown => {}
        }
    }

    fn handle_command_add_http(&mut self, req: CreateHttpTaskRequest) -> Option<String> {
        let url = req.url.trim().to_string();
        if url.is_empty() {
            self.emit_toast("请输入有效的下载链接".to_string(), true);
            return None;
        }
        let save_dir = req
            .save_dir
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.settings.general.default_save_dir.clone());
        self.settings.record_recent_dir(&save_dir);
        self.refresh_settings_cache();
        let _ = self.settings_store.save(&self.settings);

        let initial_name = req
            .filename
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| filename_from_url(&url))
            .unwrap_or_else(|| "download".to_string());
        let clean_name = sanitize_filename(&initial_name);
        let final_path = PathBuf::from(&save_dir)
            .join(&clean_name)
            .to_string_lossy()
            .into_owned();
        let now = Utc::now().timestamp_millis();
        let id = uuid::Uuid::new_v4().to_string();

        let task = DownloadTask {
            id: id.clone(),
            name: clean_name.clone(),
            task_type: TaskType::Http,
            status: if req.start_paused {
                TaskStatus::Paused
            } else {
                TaskStatus::Queued
            },
            progress: 0.0,
            total_bytes: 0,
            downloaded_bytes: 0,
            uploaded_bytes: 0,
            download_speed: 0,
            upload_speed: 0,
            eta_seconds: 0,
            connections: 0,
            save_dir,
            filename: clean_name.clone(),
            final_path,
            uris: vec![url],
            headers: req.headers,
            user_agent: req.user_agent,
            referer: req.referer,
            cookie: req.cookie,
            proxy: req.proxy,
            split: req.split.unwrap_or(self.settings.download.split).clamp(1, 32),
            dl_limit: req.dl_limit,
            ul_limit: 0,
            created_at: now,
            updated_at: now,
            finished_at: None,
            error_code: None,
            error_message: None,
            files: vec![TaskFile {
                index: 0,
                path: clean_name,
                size: 0,
                completed_bytes: 0,
                selected: true,
            }],
            bt: None,
        };

        let _ = self.db.upsert_task(&task);
        self.task_order.insert(0, id.clone());
        self.tasks.insert(id.clone(), Arc::new(task));
        self.mark_tasks_structure_changed();
        Some(id)
    }

    fn cmd_add_http(&mut self, req: CreateHttpTaskRequest) {
        let _ = self.handle_command_add_http(req);
    }

    async fn handle_command_add_magnet(
        &mut self,
        req: CreateMagnetTaskRequest,
    ) -> Result<String, String> {
        let Some(bt) = self.bt_engine.clone() else {
            let msg = "BitTorrent 引擎正在初始化，请稍候重试".to_string();
            self.emit_toast(msg.clone(), true);
            return Err(msg);
        };

        let magnet = req.magnet_uri.trim().to_string();
        let save_dir = req
            .save_dir
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.settings.general.default_save_dir.clone());
        self.settings.record_recent_dir(&save_dir);
        self.refresh_settings_cache();
        let _ = self.settings_store.save(&self.settings);

        let extra_trackers = self.enabled_tracker_urls();
        match bt
            .add_magnet(&magnet, &save_dir, req.start_paused, extra_trackers)
            .await
        {
            Ok(snap) => {
                let fallback_name = extract_magnet_display_name(&magnet)
                    .or_else(|| extract_magnet_info_hash(&magnet))
                    .unwrap_or_else(|| snap.name.clone());
                let id = self.upsert_bt_task_from_snapshot(
                    TaskType::Magnet,
                    Some(magnet),
                    None,
                    &save_dir,
                    fallback_name,
                    snap,
                );
                Ok(id)
            }
            Err(err) => {
                let msg = format!("添加磁力任务失败: {err}");
                self.emit_toast(msg.clone(), true);
                Err(msg)
            }
        }
    }

    async fn cmd_add_magnet(&mut self, req: CreateMagnetTaskRequest) {
        let _ = self.handle_command_add_magnet(req).await;
    }

    async fn cmd_add_torrent(&mut self, req: CreateTorrentTaskRequest) {
        let Some(bt) = self.bt_engine.clone() else {
            self.emit_toast("BitTorrent 引擎正在初始化，请稍候重试".to_string(), true);
            return;
        };

        let preview = match parse_torrent_preview(&req.torrent_bytes) {
            Ok(p) => p,
            Err(err) => {
                self.emit_toast(format!("种子文件解析失败: {err}"), true);
                return;
            }
        };

        let save_dir = req
            .save_dir
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.settings.general.default_save_dir.clone());
        self.settings.record_recent_dir(&save_dir);
        self.refresh_settings_cache();
        let _ = self.settings_store.save(&self.settings);

        // Persist a copy of the `.torrent` metadata in data_dir/torrents/ for retry/reseed.
        let meta_dir = self.data_dir.join("torrents");
        let _ = std::fs::create_dir_all(&meta_dir);
        let meta_path = meta_dir.join(format!("{}.torrent", preview.info_hash));
        let _ = std::fs::write(&meta_path, &req.torrent_bytes);

        let extra_trackers = if preview.is_private {
            Vec::new()
        } else {
            self.enabled_tracker_urls()
        };

        match bt
            .add_torrent_bytes(
                req.torrent_bytes,
                &save_dir,
                req.selected_files,
                req.start_paused,
                extra_trackers,
            )
            .await
        {
            Ok(snap) => {
                self.upsert_bt_task_from_snapshot(
                    TaskType::Bt,
                    None,
                    Some(meta_path.to_string_lossy().into_owned()),
                    &save_dir,
                    preview.name,
                    snap,
                );
            }
            Err(err) => {
                self.emit_toast(format!("添加种子任务失败: {err}"), true);
            }
        }
    }

    fn upsert_bt_task_from_snapshot(
        &mut self,
        task_type: TaskType,
        magnet_uri: Option<String>,
        torrent_meta_path: Option<String>,
        save_dir: &str,
        fallback_name: String,
        snap: BtTaskSnapshot,
    ) -> String {
        let now = Utc::now().timestamp_millis();

        // Check if an existing task matches this info_hash in O(1).
        let hash_lower = snap.info_hash.to_ascii_lowercase();
        let existing_id = self
            .rqbit_to_task
            .get(&snap.rqbit_id)
            .cloned()
            .or_else(|| self.infohash_to_task.get(&hash_lower).cloned());
        if let Some(existing_id) = existing_id {
            if let Some(task_arc) = self.tasks.get_mut(&existing_id) {
                let task = Arc::make_mut(task_arc);
                apply_bt_snapshot(task, &snap, now);
                if let Some(bt) = &mut task.bt {
                    if bt.magnet_uri.is_none() {
                        bt.magnet_uri = magnet_uri;
                    }
                    if bt.torrent_meta_path.is_none() {
                        bt.torrent_meta_path = torrent_meta_path;
                    }
                }
                let _ = self.db.upsert_task(task);
                self.rqbit_to_task
                    .insert(snap.rqbit_id, existing_id.clone());
                self.infohash_to_task
                    .insert(hash_lower, existing_id.clone());
                self.bt_has_torrents = true;
                let task_ref = task_arc.clone();
                self.update_bt_known_state(snap.rqbit_id, &task_ref);
                self.mark_tasks_structure_changed();
            }
            return existing_id;
        }

        let id = uuid::Uuid::new_v4().to_string();
        let name = if snap.name.is_empty() {
            fallback_name
        } else {
            snap.name.clone()
        };
        let final_path = PathBuf::from(&snap.output_folder)
            .join(&name)
            .to_string_lossy()
            .into_owned();
        let uris = magnet_uri.clone().into_iter().collect();

        let mut task = DownloadTask {
            id: id.clone(),
            name: name.clone(),
            task_type,
            status: snap.status,
            progress: if snap.total_bytes > 0 {
                (snap.downloaded_bytes as f64 / snap.total_bytes as f64).clamp(0.0, 1.0)
            } else {
                0.0
            },
            total_bytes: snap.total_bytes,
            downloaded_bytes: snap.downloaded_bytes,
            uploaded_bytes: snap.uploaded_bytes,
            download_speed: snap.download_speed,
            upload_speed: snap.upload_speed,
            eta_seconds: compute_eta(snap.total_bytes, snap.downloaded_bytes, snap.download_speed),
            connections: snap.peers,
            save_dir: save_dir.to_string(),
            filename: name,
            final_path,
            uris,
            headers: HashMap::new(),
            user_agent: None,
            referer: None,
            cookie: None,
            proxy: None,
            split: 1,
            dl_limit: 0,
            ul_limit: 0,
            created_at: now,
            updated_at: now,
            finished_at: None,
            error_code: None,
            error_message: snap.error_message.clone(),
            files: snap.files.clone(),
            bt: Some(BtExtension {
                info_hash: snap.info_hash.clone(),
                peers: snap.peers,
                seeds: snap.seeds,
                ratio: compute_ratio(snap.uploaded_bytes, snap.total_bytes),
                trackers: snap.trackers.clone(),
                selected_files: snap.selected_files.clone(),
                magnet_uri,
                torrent_meta_path,
                is_private: false,
                rqbit_id: Some(snap.rqbit_id),
            }),
        };

        if task.status == TaskStatus::Seeding {
            self.bt_seeding_started.insert(id.clone(), Instant::now());
        }
        apply_bt_snapshot(&mut task, &snap, now);
        let _ = self.db.upsert_task(&task);
        let task_arc = Arc::new(task);
        self.rqbit_to_task.insert(snap.rqbit_id, id.clone());
        self.infohash_to_task.insert(hash_lower, id.clone());
        self.bt_has_torrents = true;
        self.update_bt_known_state(snap.rqbit_id, &task_arc);
        self.task_order.insert(0, id.clone());
        self.tasks.insert(id.clone(), task_arc);
        self.mark_tasks_structure_changed();
        id
    }

    async fn cmd_pause_task(&mut self, id: &str) {
        if let Some(active) = self.active_http.remove(id) {
            active.cancel.cancel();
            if let Some(task_arc) = self.tasks.get_mut(id) {
                let task = Arc::make_mut(task_arc);
                task.status = TaskStatus::Paused;
                task.download_speed = 0;
                task.eta_seconds = 0;
                task.connections = 0;
                task.updated_at = Utc::now().timestamp_millis();
                let _ = self.db.upsert_task(task);
                self.mark_tasks_structure_changed();
            }
            return;
        }

        let Some(task_arc) = self.tasks.get_mut(id) else {
            return;
        };

        if task_arc.task_type == TaskType::Http {
            if task_arc.status == TaskStatus::Queued {
                let task = Arc::make_mut(task_arc);
                task.status = TaskStatus::Paused;
                task.updated_at = Utc::now().timestamp_millis();
                let _ = self.db.upsert_task(task);
                self.mark_tasks_structure_changed();
            }
            return;
        }

        if let (Some(bt), Some(rqbit_id)) = (
            self.bt_engine.clone(),
            task_arc.bt.as_ref().and_then(|b| b.rqbit_id),
        ) {
            if let Err(err) = bt.pause(rqbit_id).await {
                warn!(task_id = %id, "failed to pause BT task: {err}");
            } else if let Some(task_arc) = self.tasks.get_mut(id) {
                let task = Arc::make_mut(task_arc);
                task.status = if task.progress >= 1.0 && task.total_bytes > 0 {
                    TaskStatus::Completed
                } else {
                    TaskStatus::Paused
                };
                task.download_speed = 0;
                task.upload_speed = 0;
                task.eta_seconds = 0;
                task.connections = 0;
                task.updated_at = Utc::now().timestamp_millis();
                let _ = self.db.upsert_task(task);
                self.bt_known_states.remove(&rqbit_id);
                self.bt_seeding_started.remove(id);
                self.mark_tasks_structure_changed();
            }
        }
    }

    async fn cmd_stop_seeding(&mut self, id: &str) {
        let Some(task_arc) = self.tasks.get_mut(id) else {
            return;
        };
        let rqbit_id = task_arc.bt.as_ref().and_then(|b| b.rqbit_id);
        if let (Some(bt), Some(rid)) = (self.bt_engine.clone(), rqbit_id) {
            let _ = bt.pause(rid).await;
        }
        let now = Utc::now().timestamp_millis();
        if let Some(task_arc) = self.tasks.get_mut(id) {
            let task = Arc::make_mut(task_arc);
            task.status = TaskStatus::Completed;
            task.progress = 1.0;
            task.download_speed = 0;
            task.upload_speed = 0;
            task.eta_seconds = 0;
            task.connections = 0;
            task.finished_at.get_or_insert(now);
            task.updated_at = now;
            let _ = self.db.upsert_task(task);
            self.mark_tasks_structure_changed();
        }
        self.bt_seeding_started.remove(id);
        if let Some(rid) = rqbit_id {
            self.bt_known_states.remove(&rid);
        }
    }

    async fn cmd_resume_task(&mut self, id: &str) {
        let Some(task_clone) = self.tasks.get(id).cloned() else {
            return;
        };

        if task_clone.task_type == TaskType::Http {
            if let Some(task_arc) = self.tasks.get_mut(id)
                && matches!(task_arc.status, TaskStatus::Paused | TaskStatus::Error)
            {
                let task = Arc::make_mut(task_arc);
                task.status = TaskStatus::Queued;
                task.error_code = None;
                task.error_message = None;
                task.updated_at = Utc::now().timestamp_millis();
                let _ = self.db.upsert_task(task);
                self.mark_tasks_structure_changed();
            }
            return;
        }

        let Some(bt) = self.bt_engine.clone() else {
            self.emit_toast("BitTorrent 引擎尚未就绪".to_string(), true);
            return;
        };

        if let Some(rqbit_id) = task_clone.bt.as_ref().and_then(|b| b.rqbit_id) {
            if let Err(err) = bt.unpause(rqbit_id).await {
                self.emit_toast(format!("恢复 BT 任务失败: {err}"), true);
            } else if let Some(task_arc) = self.tasks.get_mut(id) {
                let task = Arc::make_mut(task_arc);
                task.status = TaskStatus::Downloading;
                task.error_message = None;
                task.updated_at = Utc::now().timestamp_millis();
                let _ = self.db.upsert_task(task);
                self.bt_known_states.remove(&rqbit_id);
                self.bt_has_torrents = true;
                self.mark_tasks_structure_changed();
            }
            return;
        }

        // Re-add from saved torrent metadata or magnet URI if not loaded in current session.
        let extra = self.enabled_tracker_urls();
        if let Some(meta_path) = task_clone
            .bt
            .as_ref()
            .and_then(|b| b.torrent_meta_path.as_deref())
            && let Ok(bytes) = std::fs::read(meta_path)
        {
            let selected = task_clone
                .bt
                .as_ref()
                .map(|b| b.selected_files.clone())
                .filter(|v| !v.is_empty());
            match bt
                .add_torrent_bytes(bytes, &task_clone.save_dir, selected, false, extra)
                .await
            {
                Ok(snap) => {
                    let hash_lower = snap.info_hash.to_ascii_lowercase();
                    if let Some(task_arc) = self.tasks.get_mut(id) {
                        let task = Arc::make_mut(task_arc);
                        apply_bt_snapshot(task, &snap, Utc::now().timestamp_millis());
                        let _ = self.db.upsert_task(task);
                        let task_ref = task_arc.clone();
                        self.rqbit_to_task.insert(snap.rqbit_id, id.to_string());
                        self.infohash_to_task.insert(hash_lower, id.to_string());
                        self.bt_has_torrents = true;
                        self.update_bt_known_state(snap.rqbit_id, &task_ref);
                        self.mark_tasks_structure_changed();
                    }
                }
                Err(err) => self.emit_toast(format!("恢复种子失败: {err}"), true),
            }
        } else if let Some(magnet) = task_clone
            .bt
            .as_ref()
            .and_then(|b| b.magnet_uri.as_deref())
            .or_else(|| task_clone.uris.first().map(String::as_str))
        {
            match bt.add_magnet(magnet, &task_clone.save_dir, false, extra).await {
                Ok(snap) => {
                    let hash_lower = snap.info_hash.to_ascii_lowercase();
                    if let Some(task_arc) = self.tasks.get_mut(id) {
                        let task = Arc::make_mut(task_arc);
                        apply_bt_snapshot(task, &snap, Utc::now().timestamp_millis());
                        let _ = self.db.upsert_task(task);
                        let task_ref = task_arc.clone();
                        self.rqbit_to_task.insert(snap.rqbit_id, id.to_string());
                        self.infohash_to_task.insert(hash_lower, id.to_string());
                        self.bt_has_torrents = true;
                        self.update_bt_known_state(snap.rqbit_id, &task_ref);
                        self.mark_tasks_structure_changed();
                    }
                }
                Err(err) => self.emit_toast(format!("恢复磁力失败: {err}"), true),
            }
        }
    }

    async fn cmd_retry_task(&mut self, id: &str) {
        if let Some(task_arc) = self.tasks.get_mut(id) {
            let task = Arc::make_mut(task_arc);
            task.error_code = None;
            task.error_message = None;
            if task.task_type == TaskType::Http {
                task.status = TaskStatus::Queued;
                task.updated_at = Utc::now().timestamp_millis();
                let _ = self.db.upsert_task(task);
                self.mark_tasks_structure_changed();
                return;
            }
        }
        self.cmd_resume_task(id).await;
    }

    async fn cmd_remove_task(&mut self, id: &str, delete_files: bool) {
        if let Some(active) = self.active_http.remove(id) {
            active.cancel.cancel();
        }
        self.remove_bt_if_present(id, delete_files).await;
        if let Some(task) = self.tasks.remove(id) {
            if delete_files && task.task_type == TaskType::Http {
                cleanup_http_files(&task, self.settings.general.file_deletion_mode);
            }
            self.purge_task_tracking(id, &task);
            self.task_order.retain(|tid| tid != id);
            self.mark_tasks_structure_changed();
            let _ = self.db.delete_task(id);
        } else {
            self.dirty_tasks.remove(id);
            self.bt_completed_notified.remove(id);
            self.bt_seeding_started.remove(id);
            self.last_bt_bytes.remove(id);
        }
    }

    fn purge_task_tracking(&mut self, id: &str, task: &DownloadTask) {
        self.unindex_bt_task(task);
        if let Some(meta_path) = task
            .bt
            .as_ref()
            .and_then(|b| b.torrent_meta_path.as_deref())
        {
            let _ = std::fs::remove_file(meta_path);
        }
        self.dirty_tasks.remove(id);
        self.bt_completed_notified.remove(id);
        self.bt_seeding_started.remove(id);
        self.last_bt_bytes.remove(id);
    }

    fn shrink_tracking_maps(&mut self) {
        if self.tasks.capacity() > self.tasks.len() * 4 + 64 {
            self.tasks.shrink_to_fit();
        }
        if self.task_order.capacity() > self.task_order.len() * 4 + 64 {
            self.task_order.shrink_to_fit();
        }
        if self.bt_completed_notified.capacity() > self.bt_completed_notified.len() * 4 + 64 {
            self.bt_completed_notified.shrink_to_fit();
        }
        if self.bt_seeding_started.capacity() > self.bt_seeding_started.len() * 4 + 64 {
            self.bt_seeding_started.shrink_to_fit();
        }
        if self.last_bt_bytes.capacity() > self.last_bt_bytes.len() * 4 + 64 {
            self.last_bt_bytes.shrink_to_fit();
        }
        if self.rqbit_to_task.capacity() > self.rqbit_to_task.len() * 4 + 64 {
            self.rqbit_to_task.shrink_to_fit();
        }
        if self.infohash_to_task.capacity() > self.infohash_to_task.len() * 4 + 64 {
            self.infohash_to_task.shrink_to_fit();
        }
        if self.bt_known_states.capacity() > self.bt_known_states.len() * 4 + 64 {
            self.bt_known_states.shrink_to_fit();
        }
    }

    fn unindex_bt_task(&mut self, task: &DownloadTask) {
        if let Some(bt) = &task.bt {
            if let Some(rid) = bt.rqbit_id {
                self.rqbit_to_task.remove(&rid);
                self.bt_known_states.remove(&rid);
            }
            if !bt.info_hash.is_empty() {
                self.infohash_to_task
                    .remove(&bt.info_hash.to_ascii_lowercase());
            }
        }
    }

    fn update_bt_known_state(&mut self, rqbit_id: usize, task: &DownloadTask) {
        let (peers, seeds, has_trackers) = task
            .bt
            .as_ref()
            .map(|b| (b.peers, b.seeds, !b.trackers.is_empty()))
            .unwrap_or((0, 0, false));
        self.bt_known_states.insert(
            rqbit_id,
            BtKnownState {
                status: task.status,
                total_bytes: task.total_bytes,
                downloaded_bytes: task.downloaded_bytes,
                uploaded_bytes: task.uploaded_bytes,
                download_speed: task.download_speed,
                upload_speed: task.upload_speed,
                peers,
                seeds,
                has_files: !task.files.is_empty(),
                has_trackers,
            },
        );
    }

    async fn remove_bt_if_present(&self, id: &str, delete_files: bool) {
        let Some(bt) = self.bt_engine.clone() else {
            return;
        };
        let rqbit_id = self
            .tasks
            .get(id)
            .and_then(|t| t.bt.as_ref())
            .and_then(|b| b.rqbit_id);
        if let Some(rid) = rqbit_id {
            let _ = bt.delete(rid, delete_files).await;
        }
    }

    async fn cmd_update_bt_selected_files(&mut self, id: &str, selected_files: Vec<usize>) {
        if selected_files.is_empty() {
            self.emit_toast("至少需要选择一个文件".to_string(), true);
            return;
        }
        let Some(bt) = self.bt_engine.clone() else {
            return;
        };
        let Some(rqbit_id) = self
            .tasks
            .get(id)
            .and_then(|t| t.bt.as_ref())
            .and_then(|b| b.rqbit_id)
        else {
            return;
        };
        if let Err(err) = bt.update_only_files(rqbit_id, &selected_files).await {
            self.emit_toast(format!("更新选中文件失败: {err}"), true);
            return;
        }
        let selected_set: HashSet<usize> = selected_files.iter().copied().collect();
        if let Some(task_arc) = self.tasks.get_mut(id) {
            let task = Arc::make_mut(task_arc);
            for f in &mut task.files {
                f.selected = selected_set.contains(&f.index);
            }
            if let Some(ext) = &mut task.bt {
                ext.selected_files = selected_files;
            }
            let _ = self.db.upsert_task(task);
            self.bt_known_states.remove(&rqbit_id);
            self.mark_tasks_mutated();
        }
    }

    fn schedule_queued_http(&mut self) {
        let limit = self.settings.download.max_concurrent_downloads.max(1);
        while self.active_http.len() < limit {
            let next_id = self
                .task_order
                .iter()
                .rev()
                .find(|id| {
                    self.tasks.get(*id).is_some_and(|t| {
                        t.task_type == TaskType::Http
                            && t.status == TaskStatus::Queued
                            && !self.active_http.contains_key(*id)
                    })
                })
                .cloned();
            let Some(id) = next_id else {
                break;
            };
            self.spawn_http_task(&id);
        }
    }

    fn spawn_http_task(&mut self, id: &str) {
        let shared_client = self.get_or_build_shared_http_client();
        let Some(task_arc) = self.tasks.get_mut(id) else {
            return;
        };
        let task = Arc::make_mut(task_arc);
        let Some(url) = task.uris.first().cloned() else {
            task.status = TaskStatus::Error;
            task.error_code = Some(DownloadErrorCode::DlInvalidInput);
            task.error_message = Some("Missing download URL".to_string());
            let _ = self.db.upsert_task(task);
            self.mark_tasks_structure_changed();
            return;
        };

        let now = Utc::now().timestamp_millis();
        task.status = TaskStatus::Downloading;
        task.error_code = None;
        task.error_message = None;
        task.updated_at = now;
        let _ = self.db.upsert_task(task);
        let existing_final = {
            let fp = PathBuf::from(&task.final_path);
            if incomplete_path(&fp).exists() || part_state_path(&fp).exists() {
                Some(fp)
            } else {
                None
            }
        };

        let job = HttpDownloadJob {
            url,
            save_dir: PathBuf::from(&task.save_dir),
            desired_filename: Some(task.filename.clone()),
            existing_final_path: existing_final,
            headers: task.headers.clone(),
            user_agent: task.user_agent.clone(),
            referer: task.referer.clone(),
            cookie: task.cookie.clone(),
            proxy_override: task.proxy.clone(),
            split: task.split,
            dl_limit: task.dl_limit,
        };

        let tracker = Arc::new(HttpProgressTracker::new(
            task.total_bytes,
            task.downloaded_bytes,
        ));
        let cancel = CancellationToken::new();
        let initial_bytes = task.downloaded_bytes;
        self.mark_tasks_structure_changed();

        let task_id = id.to_string();
        let resolved_id = task_id.clone();
        let tx_resolved = self.internal_tx.clone();
        let tx_done = self.internal_tx.clone();
        let download_cfg = self.settings.download.clone();
        let proxy_cfg = self.settings.proxy.clone();
        let host_limits = self.host_limits.clone();
        let global_limiter = self.global_dl_limiter.clone();
        let tracker_spawn = tracker.clone();
        let cancel_spawn = cancel.clone();

        let handle = tokio::spawn(async move {
            let res = run_http_download(
                job,
                download_cfg,
                proxy_cfg,
                shared_client,
                host_limits,
                global_limiter,
                tracker_spawn,
                cancel_spawn,
                move |filename, final_path, total_bytes| {
                    let _ = tx_resolved.send(InternalEvent::HttpResolved {
                        task_id: resolved_id,
                        filename,
                        final_path,
                        total_bytes,
                    });
                },
            )
            .await;
            let _ = tx_done.send(InternalEvent::HttpFinished {
                task_id,
                result: res,
            });
        });

        self.active_http.insert(
            id.to_string(),
            ActiveHttpRuntime {
                cancel,
                tracker,
                handle,
                last_bytes: initial_bytes,
                last_sample: Instant::now(),
                smoothed_speed: 0.0,
            },
        );
    }

    async fn handle_internal(&mut self, ev: InternalEvent) {
        match ev {
            InternalEvent::HttpResolved {
                task_id,
                filename,
                final_path,
                total_bytes,
            } => {
                if let Some(task_arc) = self.tasks.get_mut(&task_id) {
                    let name_changed = task_arc.name != filename;
                    let task = Arc::make_mut(task_arc);
                    task.name = filename.clone();
                    task.filename = filename.clone();
                    task.final_path = final_path.to_string_lossy().into_owned();
                    task.total_bytes = total_bytes;
                    if let Some(first) = task.files.first_mut() {
                        first.path = filename;
                        first.size = total_bytes;
                    }
                    task.updated_at = Utc::now().timestamp_millis();
                    let _ = self.db.upsert_task(task);
                    if name_changed {
                        self.mark_tasks_structure_changed();
                    } else {
                        self.mark_tasks_mutated();
                    }
                }
            }
            InternalEvent::HttpFinished { task_id, result } => {
                self.active_http.remove(&task_id);
                let now = Utc::now().timestamp_millis();
                match result {
                    Ok(HttpDownloadOutcome::Completed {
                        final_path,
                        filename,
                        total_bytes,
                    }) => {
                        let task_name = filename.clone();
                        let final_path_str = final_path.to_string_lossy().into_owned();
                        let mut transfer_delta = 0u64;
                        if let Some(task_arc) = self.tasks.get_mut(&task_id) {
                            let task = Arc::make_mut(task_arc);
                            transfer_delta = total_bytes.saturating_sub(task.downloaded_bytes);
                            task.name = filename.clone();
                            task.filename = filename.clone();
                            task.final_path = final_path_str.clone();
                            task.status = TaskStatus::Completed;
                            task.total_bytes = total_bytes;
                            task.downloaded_bytes = total_bytes;
                            task.progress = 1.0;
                            task.download_speed = 0;
                            task.eta_seconds = 0;
                            task.connections = 0;
                            task.finished_at = Some(now);
                            task.updated_at = now;
                            task.error_code = None;
                            task.error_message = None;
                            if let Some(first) = task.files.first_mut() {
                                first.path = filename;
                                first.size = total_bytes;
                                first.completed_bytes = total_bytes;
                            }
                            let _ = self.db.upsert_task(task);
                            self.dirty_tasks.remove(&task_id);
                            self.mark_tasks_structure_changed();
                        }
                        if transfer_delta > 0 {
                            self.record_transfer_delta(transfer_delta, 0);
                        }
                        self.push_notification(
                            NotificationKind::TaskComplete,
                            "下载完成".to_string(),
                            task_name.clone(),
                            Some(task_id.clone()),
                        );
                        self.emit_event(CoreEvent::TaskCompleted {
                            task_id,
                            name: task_name,
                            final_path: final_path_str,
                        });
                    }
                    Ok(HttpDownloadOutcome::Paused {
                        final_path,
                        filename,
                        total_bytes,
                        downloaded_bytes,
                    }) => {
                        if let Some(task_arc) = self.tasks.get_mut(&task_id) {
                            let task = Arc::make_mut(task_arc);
                            task.name = filename.clone();
                            task.filename = filename;
                            task.final_path = final_path.to_string_lossy().into_owned();
                            task.status = TaskStatus::Paused;
                            task.total_bytes = total_bytes;
                            task.downloaded_bytes = downloaded_bytes;
                            task.progress = if total_bytes > 0 {
                                (downloaded_bytes as f64 / total_bytes as f64).clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                            task.download_speed = 0;
                            task.eta_seconds = 0;
                            task.connections = 0;
                            task.updated_at = now;
                            if let Some(first) = task.files.first_mut() {
                                first.size = total_bytes;
                                first.completed_bytes = downloaded_bytes;
                            }
                            let _ = self.db.upsert_task(task);
                            self.dirty_tasks.remove(&task_id);
                            self.mark_tasks_structure_changed();
                        }
                    }
                    Err(err) => {
                        let (code, message) = match err {
                            CoreError::Download { code, message } => (code, message),
                            other => (DownloadErrorCode::DlUnknown, other.to_string()),
                        };
                        let mut task_name = String::new();
                        if let Some(task_arc) = self.tasks.get_mut(&task_id) {
                            let task = Arc::make_mut(task_arc);
                            task_name = task.name.clone();
                            task.status = TaskStatus::Error;
                            task.download_speed = 0;
                            task.eta_seconds = 0;
                            task.connections = 0;
                            task.error_code = Some(code);
                            task.error_message = Some(message.clone());
                            task.updated_at = now;
                            let _ = self.db.upsert_task(task);
                            self.dirty_tasks.remove(&task_id);
                            self.mark_tasks_structure_changed();
                        }
                        self.push_notification(
                            NotificationKind::TaskError,
                            format!("下载失败: {task_name}"),
                            message.clone(),
                            Some(task_id.clone()),
                        );
                        self.emit_event(CoreEvent::TaskFailed {
                            task_id,
                            name: task_name,
                            message,
                        });
                    }
                }
            }
            InternalEvent::TrackersSynced { result } => {
                self.tracker_syncing = false;
                match result {
                    Ok(entries) => {
                        let now = Utc::now().timestamp_millis();
                        let count = entries.len();
                        self.trackers = entries;
                        self.refresh_trackers_cache();
                        self.tracker_last_sync_at = Some(now);
                        let _ = self.db.replace_trackers(&self.trackers, now);
                        self.emit_toast(format!("Tracker 已同步（共 {count} 条）"), false);
                    }
                    Err(err) => {
                        self.emit_toast(format!("Tracker 同步失败: {err}"), true);
                    }
                }
            }
            InternalEvent::BtReady { engine } => {
                engine.set_rate_limits(
                    self.speed_limit.effective_download,
                    self.speed_limit.effective_upload,
                );
                self.bt_engine = Some(engine);
                self.bt_has_torrents = true; // Probe once on initial BT boot to adopt persisted torrents.
                self.reconcile_bt_snapshots(true).await;
            }
            InternalEvent::BtInitFailed { message } => {
                self.emit_toast(format!("BitTorrent 引擎初始化失败: {message}"), true);
            }
            InternalEvent::BrowserRpc { action, reply } => match action {
                BrowserRpcAction::ClearStopped => {
                    let count = self.clear_stopped_tasks().await;
                    let _ = reply.send(Ok(BrowserRpcReply::Cleared(count)));
                }
                BrowserRpcAction::AddTasks(specs) => {
                    const DEDUP_WINDOW: Duration = Duration::from_secs(2);
                    let now_inst = Instant::now();
                    self.recent_browser_handoffs
                        .retain(|_, (ts, _)| now_inst.saturating_duration_since(*ts) < DEDUP_WINDOW);

                    let mut created_ids = Vec::with_capacity(specs.len());
                    let mut newly_added_count = 0usize;
                    let mut last_err = None;
                    let mut first_label = None;

                    for spec in specs {
                        match spec {
                            BrowserTaskSpec::Http(req) => {
                                let url_key = req.url.trim().to_string();
                                if let Some((_, existing_id)) =
                                    self.recent_browser_handoffs.get(&url_key)
                                    && self.tasks.contains_key(existing_id)
                                {
                                    created_ids.push(existing_id.clone());
                                    continue;
                                }
                                let label = req
                                    .filename
                                    .clone()
                                    .or_else(|| filename_from_url(&req.url))
                                    .unwrap_or_else(|| req.url.clone());
                                if let Some(id) = self.handle_command_add_http(req) {
                                    self.recent_browser_handoffs
                                        .insert(url_key, (now_inst, id.clone()));
                                    if first_label.is_none() {
                                        first_label = Some(label);
                                    }
                                    newly_added_count += 1;
                                    created_ids.push(id);
                                } else {
                                    last_err = Some("invalid_http_url".to_string());
                                }
                            }
                            BrowserTaskSpec::Magnet(req) => {
                                let url_key = req.magnet_uri.trim().to_string();
                                if let Some((_, existing_id)) =
                                    self.recent_browser_handoffs.get(&url_key)
                                    && self.tasks.contains_key(existing_id)
                                {
                                    created_ids.push(existing_id.clone());
                                    continue;
                                }
                                let label = extract_magnet_display_name(&req.magnet_uri)
                                    .unwrap_or_else(|| "Magnet".to_string());
                                match self.handle_command_add_magnet(req).await {
                                    Ok(id) => {
                                        self.recent_browser_handoffs
                                            .insert(url_key, (now_inst, id.clone()));
                                        if first_label.is_none() {
                                            first_label = Some(label);
                                        }
                                        newly_added_count += 1;
                                        created_ids.push(id);
                                    }
                                    Err(err) => {
                                        last_err = Some(err);
                                    }
                                }
                            }
                        }
                    }

                    if !created_ids.is_empty() {
                        if newly_added_count > 0 {
                            let msg = if newly_added_count == 1 {
                                format!(
                                    "已接管浏览器下载: {}",
                                    first_label.unwrap_or_else(|| "新任务".to_string())
                                )
                            } else {
                                format!("已接管 {} 个浏览器下载任务", newly_added_count)
                            };
                            self.emit_toast(msg, false);
                        }
                        let _ = reply.send(Ok(BrowserRpcReply::Added(created_ids)));
                    } else {
                        let _ = reply.send(Err(
                            last_err.unwrap_or_else(|| "no_tasks_accepted".to_string())
                        ));
                    }
                }
            },
        }
    }

    async fn on_tick(&mut self) -> (bool, Option<GlobalStats>) {
        let mut changed = false;

        // 1. Re-evaluate speed limit schedule only when Auto + Schedule is active (avoids `Local::now()` every tick).
        if self.settings.speed_limit.turtle == TurtleMode::Auto
            && self.settings.speed_limit.schedule.enabled
        {
            let new_limit = compute_effective_limits_now(&self.settings.speed_limit);
            if new_limit != self.speed_limit {
                self.speed_limit = new_limit;
                self.apply_limits_to_engines();
                changed = true;
            }
        }

        // 2. Sample live HTTP tasks.
        let now_instant = Instant::now();
        let now_ms = Utc::now().timestamp_millis();
        for (task_id, runtime) in &mut self.active_http {
            let total = runtime.tracker.total_bytes.load(Ordering::Relaxed);
            let done = runtime.tracker.downloaded_bytes.load(Ordering::Relaxed);
            let conns = runtime.tracker.active_connections.load(Ordering::Relaxed);
            let elapsed = now_instant
                .saturating_duration_since(runtime.last_sample)
                .as_secs_f64();
            let delta = done.saturating_sub(runtime.last_bytes);
            if elapsed >= 0.1 {
                let instant_speed = delta as f64 / elapsed;
                runtime.smoothed_speed = if runtime.smoothed_speed <= 0.1 {
                    instant_speed
                } else {
                    runtime.smoothed_speed * 0.65 + instant_speed * 0.35
                };
                runtime.last_bytes = done;
                runtime.last_sample = now_instant;
                if delta > 0 {
                    self.transfer.total_downloaded = self.transfer.total_downloaded.saturating_add(delta);
                    self.transfer.session_downloaded = self.transfer.session_downloaded.saturating_add(delta);
                    self.pending_db_dl_delta = self.pending_db_dl_delta.saturating_add(delta);
                }
            }

            if let Some(task_arc) = self.tasks.get_mut(task_id) {
                let speed = runtime.smoothed_speed.round().max(0.0) as u64;
                let progress = if total > 0 {
                    (done as f64 / total as f64).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let eta = compute_eta(total, done, speed);
                if task_arc.total_bytes != total
                    || task_arc.downloaded_bytes != done
                    || task_arc.download_speed != speed
                    || task_arc.connections != conns
                    || task_arc.eta_seconds != eta
                {
                    let task = Arc::make_mut(task_arc);
                    task.total_bytes = total;
                    task.downloaded_bytes = done;
                    task.download_speed = speed;
                    task.connections = conns;
                    task.progress = progress;
                    task.eta_seconds = eta;
                    task.updated_at = now_ms;
                    if let Some(first) = task.files.first_mut() {
                        first.size = total;
                        first.completed_bytes = done;
                    }
                    self.dirty_tasks.insert(task_id.clone());
                    self.tasks_dirty = true;
                    changed = true;
                }
            }
        }

        // 3. Differential poll of embedded BitTorrent engine (skipped when no BT torrents exist).
        if self.bt_has_torrents && self.reconcile_bt_snapshots(false).await {
            changed = true;
        }

        // 3b. Enforce `seed_time_mins` directly without polling unchanged seeding torrents.
        if self.settings.download.seed_time_mins > 0 && !self.bt_seeding_started.is_empty() {
            let max_seed_dur =
                Duration::from_secs(u64::from(self.settings.download.seed_time_mins) * 60);
            let expired: Vec<String> = self
                .bt_seeding_started
                .iter()
                .filter(|(id, started)| {
                    started.elapsed() >= max_seed_dur
                        && self
                            .tasks
                            .get(*id)
                            .is_some_and(|t| t.status == TaskStatus::Seeding)
                })
                .map(|(id, _)| id.clone())
                .collect();
            for id in expired {
                self.cmd_stop_seeding(&id).await;
                changed = true;
            }
        }

        // 4. Record global speed sparkline when active or non-zero tail (reuse stats for snapshot).
        let stats = if self.tasks_dirty {
            compute_global_stats(self.tasks.values().map(Arc::as_ref))
        } else {
            self.cached_stats
        };
        let has_motion = stats.total_download_speed > 0
            || stats.total_upload_speed > 0
            || stats.active_tasks > 0
            || stats.seeding_tasks > 0;
        let last_non_zero = self
            .speed_history
            .back()
            .is_some_and(|p| p.down > 0 || p.up > 0);
        if has_motion || last_non_zero {
            if self.speed_history.len() >= SPEED_HISTORY_CAP {
                self.speed_history.pop_front();
            }
            self.speed_history.push_back(SpeedPoint {
                timestamp_ms: now_ms,
                down: stats.total_download_speed,
                up: stats.total_upload_speed,
            });
            self.speed_history_dirty = true;
            changed = true;
        }

        // 5. Periodic SQLite checkpoint (every 5s while dirty), offloaded to blocking pool.
        if (!self.dirty_tasks.is_empty()
            || self.pending_db_dl_delta > 0
            || self.pending_db_ul_delta > 0)
            && self.last_db_flush.elapsed() >= Duration::from_secs(5)
        {
            self.flush_dirty_to_db().await;
        }

        (changed, Some(stats))
    }

    async fn reconcile_bt_snapshots(&mut self, full_scan: bool) -> bool {
        let Some(bt) = self.bt_engine.clone() else {
            return false;
        };
        let (total_torrents, snapshots) = if full_scan {
            let list = bt.list_snapshots();
            (list.len(), list)
        } else {
            bt.poll_changed_snapshots(&self.bt_known_states)
        };
        self.bt_has_torrents = total_torrents > 0;
        if snapshots.is_empty() {
            return false;
        }

        let now = Utc::now().timestamp_millis();
        let mut changed = false;
        let mut to_stop_seeding = Vec::new();
        let mut newly_completed: Vec<(String, String, String)> = Vec::new();

        for snap in snapshots {
            let hash_lower = snap.info_hash.to_ascii_lowercase();
            let matched_id = self
                .rqbit_to_task
                .get(&snap.rqbit_id)
                .cloned()
                .or_else(|| self.infohash_to_task.get(&hash_lower).cloned());

            let task_id = if let Some(id) = matched_id {
                self.rqbit_to_task.insert(snap.rqbit_id, id.clone());
                self.infohash_to_task.insert(hash_lower, id.clone());
                id
            } else {
                // Adopt persisted librqbit torrent on first boot.
                let fallback = snap.name.clone();
                let save_dir = snap.output_folder.clone();
                self.upsert_bt_task_from_snapshot(
                    TaskType::Bt,
                    None,
                    None,
                    &save_dir,
                    fallback,
                    snap,
                );
                changed = true;
                continue;
            };

            // Track transfer byte deltas accurately.
            let prev = self
                .last_bt_bytes
                .insert(task_id.clone(), (snap.downloaded_bytes, snap.uploaded_bytes));
            if let Some((prev_dl, prev_ul)) = prev {
                let dl_delta = snap.downloaded_bytes.saturating_sub(prev_dl);
                let ul_delta = snap.uploaded_bytes.saturating_sub(prev_ul);
                if dl_delta > 0 || ul_delta > 0 {
                    self.record_transfer_delta(dl_delta, ul_delta);
                }
            }

            if let Some(task_arc) = self.tasks.get_mut(&task_id) {
                let prev_status = task_arc.status;
                let prev_name_changed = !snap.name.is_empty() && task_arc.name != snap.name;
                let prev_dl = task_arc.downloaded_bytes;
                let prev_ul = task_arc.uploaded_bytes;
                let prev_speed = (task_arc.download_speed, task_arc.upload_speed);

                let task = Arc::make_mut(task_arc);
                apply_bt_snapshot(task, &snap, now);

                let status_changed = task.status != prev_status;
                let metrics_changed = status_changed
                    || prev_name_changed
                    || task.downloaded_bytes != prev_dl
                    || task.uploaded_bytes != prev_ul
                    || (task.download_speed, task.upload_speed) != prev_speed;
                if metrics_changed {
                    self.dirty_tasks.insert(task_id.clone());
                    changed = true;
                }

                // Detect transition to Seeding / Completed.
                if matches!(task.status, TaskStatus::Seeding | TaskStatus::Completed)
                    && task.total_bytes > 0
                    && self.bt_completed_notified.insert(task_id.clone())
                {
                    task.finished_at.get_or_insert(now);
                    newly_completed.push((
                        task_id.clone(),
                        task.name.clone(),
                        task.final_path.clone(),
                    ));
                }

                // Enforce seed_ratio & seed_time_mins policy automatically.
                if task.status == TaskStatus::Seeding {
                    let started = *self
                        .bt_seeding_started
                        .entry(task_id.clone())
                        .or_insert_with(Instant::now);
                    let ratio = task.bt.as_ref().map(|b| b.ratio).unwrap_or(0.0);
                    let ratio_hit = self.settings.download.seed_ratio > 0.0
                        && ratio >= self.settings.download.seed_ratio;
                    let time_hit = self.settings.download.seed_time_mins > 0
                        && started.elapsed()
                            >= Duration::from_secs(u64::from(self.settings.download.seed_time_mins) * 60);
                    if ratio_hit || time_hit {
                        to_stop_seeding.push(task_id.clone());
                    }
                } else {
                    self.bt_seeding_started.remove(&task_id);
                }

                let task_ref = task_arc.clone();
                self.update_bt_known_state(snap.rqbit_id, &task_ref);
                if status_changed || prev_name_changed {
                    self.mark_tasks_structure_changed();
                } else if metrics_changed {
                    self.mark_tasks_mutated();
                }
            }
        }

        for (task_id, name, final_path) in newly_completed {
            self.push_notification(
                NotificationKind::TaskComplete,
                "下载完成".to_string(),
                name.clone(),
                Some(task_id.clone()),
            );
            self.emit_event(CoreEvent::TaskCompleted {
                task_id,
                name,
                final_path,
            });
            changed = true;
        }

        for id in to_stop_seeding {
            self.cmd_stop_seeding(&id).await;
            changed = true;
        }

        changed
    }

    fn refresh_speed_limits(&mut self) {
        self.speed_limit = compute_effective_limits_now(&self.settings.speed_limit);
        self.apply_limits_to_engines();
    }

    fn apply_limits_to_engines(&self) {
        self.global_dl_limiter
            .set_limit(self.speed_limit.effective_download);
        if let Some(bt) = &self.bt_engine {
            bt.set_rate_limits(
                self.speed_limit.effective_download,
                self.speed_limit.effective_upload,
            );
        }
    }

    fn start_tracker_sync(&mut self) {
        if self.tracker_syncing {
            return;
        }
        self.tracker_syncing = true;
        let tracker_cfg = self.settings.tracker.clone();
        let proxy_cfg = self.settings.proxy.clone();
        let tx = self.internal_tx.clone();
        tokio::spawn(async move {
            let res = sync_tracker_lists(&tracker_cfg, &proxy_cfg).await;
            let _ = tx.send(InternalEvent::TrackersSynced { result: res });
        });
    }

    fn enabled_tracker_urls(&self) -> Vec<String> {
        self.trackers
            .iter()
            .filter(|t| t.enabled)
            .map(|t| t.url.clone())
            .collect()
    }

    fn record_transfer_delta(&mut self, dl_delta: u64, ul_delta: u64) {
        self.transfer.total_downloaded = self.transfer.total_downloaded.saturating_add(dl_delta);
        self.transfer.total_uploaded = self.transfer.total_uploaded.saturating_add(ul_delta);
        self.transfer.session_downloaded = self.transfer.session_downloaded.saturating_add(dl_delta);
        self.transfer.session_uploaded = self.transfer.session_uploaded.saturating_add(ul_delta);
        self.pending_db_dl_delta = self.pending_db_dl_delta.saturating_add(dl_delta);
        self.pending_db_ul_delta = self.pending_db_ul_delta.saturating_add(ul_delta);
    }

    fn push_notification(
        &mut self,
        kind: NotificationKind,
        title: String,
        body: String,
        task_id: Option<String>,
    ) {
        let item = AppNotification {
            id: uuid::Uuid::new_v4().to_string(),
            kind,
            title,
            body,
            task_id,
            read: false,
            created_at: Utc::now().timestamp_millis(),
        };
        let _ = self.db.insert_notification(&item);
        self.notifications.insert(0, item);
        self.notifications.truncate(100);
        self.refresh_notifications_cache();
    }

    fn emit_toast(&self, message: String, is_error: bool) {
        self.emit_event(CoreEvent::Toast { message, is_error });
    }

    fn ordered_tasks(&self) -> Arc<[Arc<DownloadTask>]> {
        let list: Vec<Arc<DownloadTask>> = self
            .task_order
            .iter()
            .filter_map(|id| self.tasks.get(id).cloned())
            .collect();
        Arc::from(list)
    }

    async fn flush_dirty_to_db(&mut self) {
        let batch: Vec<Arc<DownloadTask>> = self
            .dirty_tasks
            .drain()
            .filter_map(|id| self.tasks.get(&id).cloned())
            .collect();
        let dl_delta = self.pending_db_dl_delta;
        let ul_delta = self.pending_db_ul_delta;
        if !batch.is_empty() || dl_delta > 0 || ul_delta > 0 {
            self.pending_db_dl_delta = 0;
            self.pending_db_ul_delta = 0;
            let db = self.db.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = db.flush_dirty_batch(&batch, dl_delta, ul_delta);
            })
            .await;
        }
        self.last_db_flush = Instant::now();
    }

    fn publish_snapshot(&mut self, precomputed_stats: Option<GlobalStats>) {
        if self.tasks_dirty {
            self.cached_tasks_arc = self.ordered_tasks();
            self.cached_stats = precomputed_stats.unwrap_or_else(|| {
                compute_global_stats(self.cached_tasks_arc.iter().map(Arc::as_ref))
            });
            self.tasks_dirty = false;
        }

        let unread_notifications = self.notifications.iter().filter(|n| !n.read).count();
        let rev = self.revision.fetch_add(1, Ordering::Relaxed) + 1;

        if self.speed_history_dirty {
            let pts: Vec<SpeedPoint> = self.speed_history.iter().copied().collect();
            self.cached_speed_history_arc = Arc::from(pts);
            self.speed_history_dirty = false;
        }

        let next = Arc::new(CoreSnapshot {
            tasks: self.cached_tasks_arc.clone(),
            stats: self.cached_stats,
            speed_history: self.cached_speed_history_arc.clone(),
            transfer: self.transfer,
            settings: self.cached_settings_arc.clone(),
            speed_limit: self.speed_limit,
            notifications: self.cached_notifications_arc.clone(),
            unread_notifications,
            trackers: self.cached_trackers_arc.clone(),
            tracker_syncing: self.tracker_syncing,
            tracker_last_sync_at: self.tracker_last_sync_at,
            bt_ready: self.bt_engine.is_some(),
            revision: rev,
            tasks_structure_rev: self.tasks_structure_rev,
            notifications_rev: self.notifications_rev,
        });

        *self.snapshot.write() = next;
        let _ = self.rev_tx.send(rev);
        if let Some(cb) = self.wake_cb.read().as_ref() {
            cb();
        }
    }

    async fn clear_stopped_tasks(&mut self) -> usize {
        let ids: Vec<String> = self
            .tasks
            .values()
            .filter(|t| t.status.is_stopped_group())
            .map(|t| t.id.clone())
            .collect();
        let count = ids.len();
        if !ids.is_empty() {
            for id in &ids {
                self.remove_bt_if_present(id, false).await;
                if let Some(removed) = self.tasks.remove(id) {
                    self.purge_task_tracking(id, &removed);
                }
            }
            self.task_order.retain(|id| self.tasks.contains_key(id));
            self.shrink_tracking_maps();
            self.mark_tasks_structure_changed();
            let _ = self.db.delete_tasks(&ids);
        }
        count
    }

    async fn reconcile_browser_rpc(&mut self) {
        if let Some(prev) = self.browser_rpc.take() {
            prev.stop().await;
        }
        if !self.settings.browser.enabled {
            return;
        }
        let port = self.settings.browser.port;
        let token = self.settings.browser.token.clone();
        let reader = SnapshotReader {
            snapshot: self.snapshot.clone(),
            rev_rx: self.rev_rx.clone(),
        };
        let internal_tx = self.internal_tx.clone();
        let dispatch: BrowserDispatchFn = Arc::new(move |action| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let _ = internal_tx.send(InternalEvent::BrowserRpc { action, reply: tx });
            rx
        });
        match BrowserRpcServer::start(port, token, reader, dispatch).await {
            Ok(server) => {
                self.browser_rpc = Some(server);
            }
            Err(err) => {
                warn!(
                    port,
                    "browser extension RPC bridge could not bind 127.0.0.1:{port}: {err}"
                );
            }
        }
    }

    async fn handle_shutdown(&mut self) {
        info!("shutting down baixar-core");
        *self.event_tx.write() = None;
        *self.wake_cb.write() = None;
        if let Some(rpc) = self.browser_rpc.take() {
            rpc.stop().await;
        }
        self.shared_http_client = None;
        let mut http_handles = Vec::new();
        for (_, active) in self.active_http.drain() {
            active.cancel.cancel();
            http_handles.push(active.handle);
        }
        // Give active HTTP workers a short grace window to flush in-flight disk buffers
        // and write crash-safe `.baixar.partstate.json` checkpoints before exit.
        if !http_handles.is_empty() {
            let _ = tokio::time::timeout(Duration::from_secs(2), async {
                for handle in http_handles {
                    let _ = handle.await;
                }
            })
            .await;
        }
        if let Some(bt) = self.bt_engine.take() {
            bt.stop().await;
        }
        for task_arc in self.tasks.values_mut() {
            if task_arc.task_type == TaskType::Http
                && matches!(task_arc.status, TaskStatus::Downloading | TaskStatus::Queued)
            {
                let task = Arc::make_mut(task_arc);
                task.status = TaskStatus::Paused;
                task.download_speed = 0;
                task.eta_seconds = 0;
                task.connections = 0;
                self.dirty_tasks.insert(task.id.clone());
            }
        }
        self.flush_dirty_to_db().await;
        let _ = self.settings_store.save(&self.settings);
    }
}

fn apply_bt_snapshot(task: &mut DownloadTask, snap: &BtTaskSnapshot, now_ms: i64) {
    if !snap.name.is_empty() && task.name != snap.name {
        task.name = snap.name.clone();
        task.filename = snap.name.clone();
        task.final_path = PathBuf::from(&snap.output_folder)
            .join(&snap.name)
            .to_string_lossy()
            .into_owned();
    }
    task.status = snap.status;
    task.total_bytes = snap.total_bytes;
    task.downloaded_bytes = snap.downloaded_bytes;
    task.uploaded_bytes = snap.uploaded_bytes;
    task.download_speed = snap.download_speed;
    task.upload_speed = snap.upload_speed;
    task.connections = snap.peers;
    task.progress = if snap.total_bytes > 0 {
        (snap.downloaded_bytes as f64 / snap.total_bytes as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };
    task.eta_seconds = compute_eta(snap.total_bytes, snap.downloaded_bytes, snap.download_speed);
    task.error_message = snap.error_message.clone();
    task.updated_at = now_ms;
    if !snap.files.is_empty() {
        task.files = snap.files.clone();
    } else if !snap.file_progress.is_empty() {
        for (file, &done) in task.files.iter_mut().zip(snap.file_progress.iter()) {
            file.completed_bytes = done.min(file.size);
        }
    }
    let ext = task.bt.get_or_insert_with(BtExtension::default);
    if ext.info_hash != snap.info_hash {
        ext.info_hash = snap.info_hash.clone();
    }
    ext.peers = snap.peers;
    ext.seeds = snap.seeds;
    ext.ratio = compute_ratio(snap.uploaded_bytes, snap.total_bytes);
    if !snap.trackers.is_empty() {
        ext.trackers = snap.trackers.clone();
    }
    if !snap.files.is_empty() {
        ext.selected_files = snap.selected_files.clone();
    }
    ext.rqbit_id = Some(snap.rqbit_id);
}

fn compute_global_stats<'a>(tasks: impl IntoIterator<Item = &'a DownloadTask>) -> GlobalStats {
    let mut stats = GlobalStats::default();
    for task in tasks {
        stats.total_download_speed = stats
            .total_download_speed
            .saturating_add(task.download_speed);
        stats.total_upload_speed = stats.total_upload_speed.saturating_add(task.upload_speed);
        match task.status {
            TaskStatus::Downloading | TaskStatus::FetchingMetadata | TaskStatus::Finalizing => {
                stats.active_tasks += 1;
            }
            TaskStatus::Queued | TaskStatus::MetadataReady => stats.waiting_tasks += 1,
            TaskStatus::Seeding => stats.seeding_tasks += 1,
            TaskStatus::Paused => stats.paused_tasks += 1,
            TaskStatus::Completed => stats.completed_tasks += 1,
            TaskStatus::Error => stats.error_tasks += 1,
        }
    }
    stats
}

fn compute_eta(total: u64, downloaded: u64, speed: u64) -> u64 {
    if total == 0 || downloaded >= total || speed == 0 {
        return 0;
    }
    (total - downloaded) / speed
}

fn compute_ratio(uploaded: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        uploaded as f64 / total as f64
    }
}

fn cleanup_http_files(task: &DownloadTask, mode: FileDeletionMode) {
    let final_path = PathBuf::from(&task.final_path);
    let save_dir = PathBuf::from(&task.save_dir);
    if final_path == save_dir || final_path.parent().is_none() {
        return;
    }
    let part_state = part_state_path(&final_path);
    let targets = [
        final_path.clone(),
        incomplete_path(&final_path),
        part_state.clone(),
        part_state.with_extension("json.tmp"),
    ];
    for target in targets {
        if !target.exists() {
            continue;
        }
        match mode {
            FileDeletionMode::Trash => {
                if trash::delete(&target).is_err() {
                    let _ = std::fs::remove_file(&target);
                }
            }
            FileDeletionMode::Permanent => {
                let _ = std::fs::remove_file(&target);
            }
        }
    }
}

/// Open a task's output file or reveal it in the platform's file manager.
pub fn reveal_in_file_manager(path: &str) {
    let target = Path::new(path);
    #[cfg(target_os = "macos")]
    {
        if target.exists() {
            if let Ok(mut child) = std::process::Command::new("open")
                .arg("-R")
                .arg(target)
                .spawn()
            {
                // Reap short-lived `open` process so it never lingers as a zombie.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            return;
        }
    }
    #[cfg(target_os = "windows")]
    {
        if target.exists() {
            let _ = std::process::Command::new("explorer")
                .arg(format!("/select,{}", target.display()))
                .spawn();
            return;
        }
    }
    let dir = if target.is_dir() {
        target
    } else {
        target.parent().unwrap_or(target)
    };
    let _ = open::that_detached(dir);
}

pub fn open_task_file(path: &str) {
    let target = Path::new(path);
    if target.exists() {
        let _ = open::that_detached(target);
    } else if let Some(parent) = target.parent() {
        let _ = open::that_detached(parent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_closes_event_subscribers_and_signals_done() {
        let dir = tempfile::tempdir().unwrap();
        let handle = start_core(Some(dir.path().to_path_buf())).unwrap();
        let reader = handle.snapshot_reader();
        let mut rx = handle.subscribe_events();

        // SnapshotReader works without owning command/event senders.
        assert_eq!(reader.snapshot().revision, 1);

        handle.shutdown_and_wait(Duration::from_secs(2));
        // Event channel must close immediately on shutdown so bridge threads exit cleanly.
        assert!(matches!(
            rx.blocking_recv(),
            Err(broadcast::error::RecvError::Closed)
        ));
    }

    #[test]
    fn dropping_all_core_handles_shuts_down_runtime_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let handle = start_core(Some(dir.path().to_path_buf())).unwrap();
        let mut rx = handle.subscribe_events();
        let done = handle.shutdown_done.clone();

        // Drop the only CoreHandle without sending CoreCommand::Shutdown.
        drop(handle);

        let (lock, cvar) = &*done;
        let mut finished = lock.lock();
        if !*finished {
            cvar.wait_for(&mut finished, Duration::from_secs(3));
        }
        assert!(*finished, "core runtime thread leaked after CoreHandle drop");
        assert!(matches!(
            rx.blocking_recv(),
            Err(broadcast::error::RecvError::Closed)
        ));
    }

    #[test]
    fn clear_stopped_removes_tasks_and_torrent_meta_files() {
        let dir = tempfile::tempdir().unwrap();
        let meta_file = dir.path().join("torrents").join("deadbeef.torrent");
        std::fs::create_dir_all(meta_file.parent().unwrap()).unwrap();
        std::fs::write(&meta_file, b"dummy").unwrap();

        {
            let db = TaskDatabase::open(dir.path()).unwrap();
            let now = Utc::now().timestamp_millis();
            let completed = DownloadTask {
                id: "done-1".into(),
                name: "done.iso".into(),
                task_type: TaskType::Bt,
                status: TaskStatus::Completed,
                progress: 1.0,
                total_bytes: 1000,
                downloaded_bytes: 1000,
                uploaded_bytes: 0,
                download_speed: 0,
                upload_speed: 0,
                eta_seconds: 0,
                connections: 0,
                save_dir: dir.path().to_string_lossy().into_owned(),
                filename: "done.iso".into(),
                final_path: dir.path().join("done.iso").to_string_lossy().into_owned(),
                uris: vec![],
                headers: HashMap::new(),
                user_agent: None,
                referer: None,
                cookie: None,
                proxy: None,
                split: 1,
                dl_limit: 0,
                ul_limit: 0,
                created_at: now,
                updated_at: now,
                finished_at: Some(now),
                error_code: None,
                error_message: None,
                files: vec![],
                bt: Some(BtExtension {
                    info_hash: "deadbeef".into(),
                    torrent_meta_path: Some(meta_file.to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            };
            db.upsert_task(&completed).unwrap();
        }

        let handle = start_core(Some(dir.path().to_path_buf())).unwrap();
        assert_eq!(handle.snapshot().tasks.len(), 1);
        let initial_struct_rev = handle.snapshot().tasks_structure_rev;

        handle.send(CoreCommand::ClearStopped);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !handle.snapshot().tasks.is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
        }

        let snap = handle.snapshot();
        assert!(snap.tasks.is_empty());
        assert!(snap.tasks_structure_rev > initial_struct_rev);
        assert!(
            !meta_file.exists(),
            "ClearStopped should remove orphaned .torrent metadata file"
        );
        handle.shutdown_and_wait(Duration::from_secs(2));
    }
}
