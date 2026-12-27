pub mod bt_engine;
pub mod db;
pub mod dns;
pub mod error;
pub mod format;
pub mod host_limits;
pub mod http_engine;
pub mod manager;
pub mod model;
pub mod planner;
pub mod rpc;
pub mod sanitize;
pub mod settings;
pub mod speed_limit;
pub mod tracker;
pub mod url_parser;

pub use bt_engine::parse_torrent_preview;
pub use error::{CoreError, CoreResult, DownloadErrorCode};
pub use format::{
    ByteUnitSystem, format_bytes, format_eta, format_speed, format_speed_limit, format_tray_speed,
};
pub use manager::{CoreHandle, SnapshotReader, open_task_file, reveal_in_file_manager, start_core};
pub use model::{
    AppNotification, BtExtension, CoreCommand, CoreEvent, CoreSnapshot, CreateHttpTaskRequest,
    CreateMagnetTaskRequest, CreateTorrentTaskRequest, DownloadTask, GlobalStats,
    NotificationKind, SpeedLimitState, SpeedPoint, TaskFile, TaskStatus, TaskType, TorrentPreview,
    TrackerEntry, TransferStats,
};
pub use settings::{
    AppSettings, BrowserIntegrationSettings, DEFAULT_BROWSER_RPC_PORT, DownloadSettings,
    FileDeletionMode, GeneralSettings, Language, ProxyProtocol, ProxySettings, SettingsStore,
    SpeedLimitAdaptive, SpeedLimitProfile, SpeedLimitReason, SpeedLimitSchedule,
    SpeedLimitSettings, ThemeMode, TrackerSettings, TrackerSource, TurtleMode, default_data_dir,
    default_downloads_dir,
};
pub use url_parser::{
    ParsedSourceItem, ParsedSourceKind, extract_magnet_display_name, extract_magnet_info_hash,
    looks_like_download_text, parse_download_input,
};
