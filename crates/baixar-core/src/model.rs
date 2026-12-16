use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::error::DownloadErrorCode;
use crate::settings::{AppSettings, SpeedLimitReason, TurtleMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Queued,
    FetchingMetadata,
    MetadataReady,
    Downloading,
    Finalizing,
    Seeding,
    Paused,
    Completed,
    Error,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::FetchingMetadata => "fetching_metadata",
            Self::MetadataReady => "metadata_ready",
            Self::Downloading => "downloading",
            Self::Finalizing => "finalizing",
            Self::Seeding => "seeding",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Error => "error",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "queued" => Self::Queued,
            "fetching_metadata" => Self::FetchingMetadata,
            "metadata_ready" => Self::MetadataReady,
            "downloading" => Self::Downloading,
            "finalizing" => Self::Finalizing,
            "seeding" => Self::Seeding,
            "paused" => Self::Paused,
            "completed" => Self::Completed,
            "error" => Self::Error,
            _ => Self::Paused,
        }
    }

    pub fn is_active_group(self) -> bool {
        matches!(
            self,
            Self::Queued
                | Self::FetchingMetadata
                | Self::MetadataReady
                | Self::Downloading
                | Self::Finalizing
                | Self::Seeding
                | Self::Paused
        )
    }

    pub fn is_running(self) -> bool {
        matches!(
            self,
            Self::FetchingMetadata | Self::Downloading | Self::Finalizing | Self::Seeding
        )
    }

    pub fn is_pausable(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::FetchingMetadata | Self::Downloading | Self::Seeding
        )
    }

    pub fn is_resumable(self) -> bool {
        matches!(self, Self::Paused | Self::Error)
    }

    pub fn is_stopped_group(self) -> bool {
        matches!(self, Self::Completed | Self::Error)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskType {
    Http,
    Bt,
    Magnet,
}

impl TaskType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Bt => "bt",
            Self::Magnet => "magnet",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "bt" => Self::Bt,
            "magnet" => Self::Magnet,
            _ => Self::Http,
        }
    }

    pub fn is_bt(self) -> bool {
        matches!(self, Self::Bt | Self::Magnet)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskFile {
    pub index: usize,
    pub path: String,
    pub size: u64,
    pub completed_bytes: u64,
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct BtExtension {
    pub info_hash: String,
    pub peers: u32,
    pub seeds: u32,
    pub ratio: f64,
    pub trackers: Vec<String>,
    pub selected_files: Vec<usize>,
    pub magnet_uri: Option<String>,
    pub torrent_meta_path: Option<String>,
    pub is_private: bool,
    #[serde(skip)]
    pub rqbit_id: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DownloadTask {
    pub id: String,
    pub name: String,
    pub task_type: TaskType,
    pub status: TaskStatus,
    pub progress: f64,
    pub total_bytes: u64,
    pub downloaded_bytes: u64,
    pub uploaded_bytes: u64,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub eta_seconds: u64,
    pub connections: u32,
    pub save_dir: String,
    pub filename: String,
    pub final_path: String,
    pub uris: Vec<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    pub user_agent: Option<String>,
    pub referer: Option<String>,
    pub cookie: Option<String>,
    pub proxy: Option<String>,
    pub split: u32,
    pub dl_limit: u64,
    pub ul_limit: u64,
    pub created_at: i64,
    pub updated_at: i64,
    pub finished_at: Option<i64>,
    pub error_code: Option<DownloadErrorCode>,
    pub error_message: Option<String>,
    #[serde(default)]
    pub files: Vec<TaskFile>,
    pub bt: Option<BtExtension>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalStats {
    pub total_download_speed: u64,
    pub total_upload_speed: u64,
    pub active_tasks: usize,
    pub waiting_tasks: usize,
    pub seeding_tasks: usize,
    pub paused_tasks: usize,
    pub completed_tasks: usize,
    pub error_tasks: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeedPoint {
    pub timestamp_ms: i64,
    pub down: u64,
    pub up: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferStats {
    pub total_downloaded: u64,
    pub total_uploaded: u64,
    pub session_downloaded: u64,
    pub session_uploaded: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    TaskComplete,
    TaskError,
    Info,
    Warning,
}

impl NotificationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TaskComplete => "task_complete",
            Self::TaskError => "task_error",
            Self::Info => "info",
            Self::Warning => "warning",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "task_complete" => Self::TaskComplete,
            "task_error" => Self::TaskError,
            "warning" => Self::Warning,
            _ => Self::Info,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppNotification {
    pub id: String,
    pub kind: NotificationKind,
    pub title: String,
    pub body: String,
    pub task_id: Option<String>,
    pub read: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackerEntry {
    pub url: String,
    pub source: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentPreview {
    pub name: String,
    pub info_hash: String,
    pub total_size: u64,
    pub is_private: bool,
    pub trackers: Vec<String>,
    pub files: Vec<TaskFile>,
}

#[derive(Debug, Clone, Default)]
pub struct CreateHttpTaskRequest {
    pub url: String,
    pub save_dir: Option<String>,
    pub filename: Option<String>,
    pub headers: HashMap<String, String>,
    pub user_agent: Option<String>,
    pub referer: Option<String>,
    pub cookie: Option<String>,
    pub proxy: Option<String>,
    pub split: Option<u32>,
    pub dl_limit: u64,
    pub start_paused: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CreateMagnetTaskRequest {
    pub magnet_uri: String,
    pub save_dir: Option<String>,
    pub start_paused: bool,
}

#[derive(Debug, Clone)]
pub struct CreateTorrentTaskRequest {
    pub torrent_bytes: Vec<u8>,
    pub save_dir: Option<String>,
    pub selected_files: Option<Vec<usize>>,
    pub start_paused: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeedLimitState {
    pub mode: TurtleMode,
    pub effective_download: u64,
    pub effective_upload: u64,
    pub reason: SpeedLimitReason,
}

impl Default for SpeedLimitState {
    fn default() -> Self {
        Self {
            mode: TurtleMode::Off,
            effective_download: 0,
            effective_upload: 0,
            reason: SpeedLimitReason::None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CoreSnapshot {
    pub tasks: Arc<[Arc<DownloadTask>]>,
    pub stats: GlobalStats,
    pub speed_history: Arc<[SpeedPoint]>,
    pub transfer: TransferStats,
    pub settings: Arc<AppSettings>,
    pub speed_limit: SpeedLimitState,
    pub notifications: Arc<[AppNotification]>,
    pub unread_notifications: usize,
    pub trackers: Arc<[TrackerEntry]>,
    pub tracker_syncing: bool,
    pub tracker_last_sync_at: Option<i64>,
    pub bt_ready: bool,
    pub revision: u64,
    /// Monotonically incremented only when tasks are added, removed, reordered, renamed, or change status.
    pub tasks_structure_rev: u64,
    /// Monotonically incremented only when the notification list changes.
    pub notifications_rev: u64,
}

#[derive(Debug, Clone)]
pub enum CoreCommand {
    AddHttp(CreateHttpTaskRequest),
    AddMagnet(CreateMagnetTaskRequest),
    AddTorrent(CreateTorrentTaskRequest),
    PauseTask(String),
    ResumeTask(String),
    StopSeeding(String),
    RetryTask(String),
    RemoveTask { id: String, delete_files: bool },
    PauseAll,
    ResumeAll,
    ClearStopped,
    UpdateBtSelectedFiles { id: String, selected_files: Vec<usize> },
    SetTurtleMode(TurtleMode),
    UpdateSettings(Box<AppSettings>),
    SyncTrackers,
    MarkAllNotificationsRead,
    ClearNotifications,
    Shutdown,
}

#[derive(Debug, Clone)]
pub enum CoreEvent {
    TaskCompleted {
        task_id: String,
        name: String,
        final_path: String,
    },
    TaskFailed {
        task_id: String,
        name: String,
        message: String,
    },
    Toast {
        message: String,
        is_error: bool,
    },
}
