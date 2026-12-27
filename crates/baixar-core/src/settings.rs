//! Persisted settings model and atomic JSON store (`settings.json`).

use std::path::{Path, PathBuf};

use chrono::Utc;
use directories::{ProjectDirs, UserDirs};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::error::CoreResult;
use crate::format::ByteUnitSystem;

pub const CURRENT_SETTINGS_VERSION: u32 = 1;
pub const DEFAULT_BROWSER_RPC_PORT: u16 = 21300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Language {
    #[default]
    ZhCn,
    EnUs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileDeletionMode {
    #[default]
    Trash,
    Permanent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TurtleMode {
    #[default]
    Off,
    On,
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SpeedLimitReason {
    #[default]
    None,
    Base,
    Turtle,
    Schedule,
    Adaptive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SpeedLimitProfile {
    /// Bytes per second; 0 means unlimited.
    pub download: u64,
    /// Bytes per second; 0 means unlimited.
    pub upload: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeedLimitSchedule {
    pub enabled: bool,
    /// 24-hour HH:MM start time.
    pub from: String,
    /// 24-hour HH:MM end time.
    pub to: String,
    /// 0 = Sunday .. 6 = Saturday. Empty means every day.
    pub days: Vec<u8>,
}

impl Default for SpeedLimitSchedule {
    fn default() -> Self {
        Self {
            enabled: false,
            from: "23:00".to_string(),
            to: "07:00".to_string(),
            days: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeedLimitAdaptive {
    pub enabled: bool,
    /// Link download bandwidth in bytes/sec.
    pub link_down: u64,
    /// Link upload bandwidth in bytes/sec.
    pub link_up: u64,
    /// Headroom percentage (1..=100).
    pub headroom_percent: u8,
}

impl Default for SpeedLimitAdaptive {
    fn default() -> Self {
        Self {
            enabled: false,
            link_down: 0,
            link_up: 0,
            headroom_percent: 80,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeedLimitSettings {
    pub base: SpeedLimitProfile,
    pub alt: SpeedLimitProfile,
    pub turtle: TurtleMode,
    pub schedule: SpeedLimitSchedule,
    pub adaptive: SpeedLimitAdaptive,
}

impl Default for SpeedLimitSettings {
    fn default() -> Self {
        Self {
            base: SpeedLimitProfile {
                download: 0,
                upload: 0,
            },
            alt: SpeedLimitProfile {
                download: 512 * 1024,
                upload: 64 * 1024,
            },
            turtle: TurtleMode::Off,
            schedule: SpeedLimitSchedule::default(),
            adaptive: SpeedLimitAdaptive::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProxyProtocol {
    #[default]
    Http,
    Https,
    Socks5,
}

impl ProxyProtocol {
    pub fn scheme(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
            Self::Socks5 => "socks5",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxySettings {
    pub enabled: bool,
    pub protocol: ProxyProtocol,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub bypass: Vec<String>,
    pub apply_to_downloads: bool,
    pub apply_to_trackers: bool,
}

impl Default for ProxySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            protocol: ProxyProtocol::Http,
            host: String::new(),
            port: 7890,
            username: String::new(),
            password: String::new(),
            bypass: vec!["localhost".to_string(), "127.0.0.1".to_string()],
            apply_to_downloads: true,
            apply_to_trackers: true,
        }
    }
}

impl ProxySettings {
    pub fn to_url(&self) -> Option<String> {
        if !self.enabled || self.host.trim().is_empty() || self.port == 0 {
            return None;
        }
        let scheme = self.protocol.scheme();
        let host = self.host.trim();
        if !self.username.is_empty() {
            Some(format!(
                "{scheme}://{}:{}@{host}:{}",
                self.username, self.password, self.port
            ))
        } else {
            Some(format!("{scheme}://{host}:{}", self.port))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackerSource {
    pub id: String,
    pub label: String,
    pub url: String,
    pub enabled: bool,
    pub builtin: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackerSettings {
    pub auto_sync: bool,
    pub sync_interval_hours: u32,
    pub max_tracker_count: usize,
    pub sources: Vec<TrackerSource>,
    pub custom_trackers: Vec<String>,
}

impl Default for TrackerSettings {
    fn default() -> Self {
        Self {
            auto_sync: true,
            sync_interval_hours: 12,
            max_tracker_count: 60,
            sources: default_tracker_sources(),
            custom_trackers: Vec::new(),
        }
    }
}

pub fn default_tracker_sources() -> Vec<TrackerSource> {
    vec![
        TrackerSource {
            id: "ngosang-best-cdn".to_string(),
            label: "ngosang/trackerslist (best, CDN)".to_string(),
            url: "https://cdn.jsdelivr.net/gh/ngosang/trackerslist/trackers_best.txt".to_string(),
            enabled: true,
            builtin: true,
        },
        TrackerSource {
            id: "xiu2-best-cdn".to_string(),
            label: "XIU2/TrackersListCollection (best, CDN)".to_string(),
            url: "https://cdn.jsdelivr.net/gh/XIU2/TrackersListCollection/best.txt".to_string(),
            enabled: true,
            builtin: true,
        },
        TrackerSource {
            id: "ngosang-best".to_string(),
            label: "ngosang/trackerslist (best, GitHub)".to_string(),
            url: "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_best.txt"
                .to_string(),
            enabled: false,
            builtin: true,
        },
        TrackerSource {
            id: "xiu2-best".to_string(),
            label: "XIU2/TrackersListCollection (best, GitHub)".to_string(),
            url: "https://raw.githubusercontent.com/XIU2/TrackersListCollection/master/best.txt"
                .to_string(),
            enabled: false,
            builtin: true,
        },
    ]
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DownloadSettings {
    pub max_concurrent_downloads: usize,
    pub split: u32,
    pub min_split_size: u64,
    pub user_agent: String,
    pub connect_timeout_secs: u64,
    pub socket_timeout_secs: u64,
    pub max_tries: u32,
    pub retry_wait_secs: u64,
    pub dht_enabled: bool,
    pub bt_listen_port: u16,
    pub seed_ratio: f64,
    pub seed_time_mins: u32,
    pub bt_max_peers: usize,
}

impl Default for DownloadSettings {
    fn default() -> Self {
        Self {
            max_concurrent_downloads: 5,
            split: 8,
            min_split_size: 256 * 1024,
            user_agent: "Baixar/0.1 (Rust)".to_string(),
            connect_timeout_secs: 20,
            socket_timeout_secs: 30,
            max_tries: 5,
            retry_wait_secs: 2,
            dht_enabled: true,
            bt_listen_port: 21301,
            seed_ratio: 1.0,
            seed_time_mins: 60,
            bt_max_peers: 128,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneralSettings {
    pub default_save_dir: String,
    pub recent_dirs: Vec<String>,
    pub theme: ThemeMode,
    pub language: Language,
    pub byte_unit_system: ByteUnitSystem,
    pub tray_speedometer: bool,
    pub notify_on_complete: bool,
    #[serde(default)]
    pub auto_open_on_complete: bool,
    pub notify_on_error: bool,
    pub autofill_clipboard: bool,
    pub file_deletion_mode: FileDeletionMode,
    pub warn_before_quit: bool,
}

impl Default for GeneralSettings {
    fn default() -> Self {
        Self {
            default_save_dir: default_downloads_dir().to_string_lossy().to_string(),
            recent_dirs: Vec::new(),
            theme: ThemeMode::System,
            language: Language::ZhCn,
            byte_unit_system: ByteUnitSystem::Decimal,
            tray_speedometer: true,
            notify_on_complete: true,
            auto_open_on_complete: false,
            notify_on_error: true,
            autofill_clipboard: true,
            file_deletion_mode: FileDeletionMode::Trash,
            warn_before_quit: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserIntegrationSettings {
    pub enabled: bool,
    pub port: u16,
    #[serde(default)]
    pub token: String,
}

impl Default for BrowserIntegrationSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            port: DEFAULT_BROWSER_RPC_PORT,
            token: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppSettings {
    pub version: u32,
    pub general: GeneralSettings,
    pub download: DownloadSettings,
    pub speed_limit: SpeedLimitSettings,
    pub proxy: ProxySettings,
    pub tracker: TrackerSettings,
    #[serde(default)]
    pub browser: BrowserIntegrationSettings,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            version: CURRENT_SETTINGS_VERSION,
            general: GeneralSettings::default(),
            download: DownloadSettings::default(),
            speed_limit: SpeedLimitSettings::default(),
            proxy: ProxySettings::default(),
            tracker: TrackerSettings::default(),
            browser: BrowserIntegrationSettings::default(),
        }
    }
}

impl AppSettings {
    pub fn clamp_in_place(&mut self) {
        self.download.max_concurrent_downloads = self.download.max_concurrent_downloads.clamp(1, 32);
        self.download.split = self.download.split.clamp(1, 32);
        self.download.min_split_size = self.download.min_split_size.clamp(16 * 1024, 256 * 1024 * 1024);
        self.download.connect_timeout_secs = self.download.connect_timeout_secs.clamp(3, 300);
        self.download.socket_timeout_secs = self.download.socket_timeout_secs.clamp(5, 600);
        self.download.max_tries = self.download.max_tries.clamp(1, 50);
        self.download.retry_wait_secs = self.download.retry_wait_secs.clamp(1, 120);
        self.download.bt_max_peers = self.download.bt_max_peers.clamp(8, 500);
        self.speed_limit.adaptive.headroom_percent =
            self.speed_limit.adaptive.headroom_percent.clamp(1, 100);
        self.tracker.max_tracker_count = self.tracker.max_tracker_count.clamp(5, 200);
        self.tracker.sync_interval_hours = self.tracker.sync_interval_hours.clamp(1, 168);
        if self.browser.port < 1024 {
            self.browser.port = DEFAULT_BROWSER_RPC_PORT;
        }
        if self.general.default_save_dir.trim().is_empty() {
            self.general.default_save_dir = default_downloads_dir().to_string_lossy().to_string();
        }
    }

    pub fn record_recent_dir(&mut self, dir: &str) {
        let trimmed = dir.trim();
        if trimmed.is_empty() {
            return;
        }
        self.general.recent_dirs.retain(|d| d != trimmed);
        self.general.recent_dirs.insert(0, trimmed.to_string());
        self.general.recent_dirs.truncate(8);
    }
}

pub fn default_data_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("BAIXAR_DATA_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Some(proj) = ProjectDirs::from("app", "baixar", "Baixar") {
        return proj.data_local_dir().to_path_buf();
    }
    std::env::temp_dir().join("baixar")
}

pub fn default_downloads_dir() -> PathBuf {
    if let Some(user_dirs) = UserDirs::new()
        && let Some(dl) = user_dirs.download_dir()
    {
        return dl.to_path_buf();
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join("settings.json"),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> CoreResult<AppSettings> {
        if !self.path.exists() {
            let mut defaults = AppSettings::default();
            defaults.clamp_in_place();
            let _ = self.save(&defaults);
            return Ok(defaults);
        }
        let raw = std::fs::read_to_string(&self.path)?;
        match serde_json::from_str::<AppSettings>(&raw) {
            Ok(mut settings) => {
                settings.clamp_in_place();
                Ok(settings)
            }
            Err(err) => {
                warn!("corrupt settings.json ({err}); backing up and resetting to defaults");
                let backup = self.path.with_extension(format!(
                    "json.corrupt-{}.bak",
                    Utc::now().format("%Y%m%dT%H%M%S")
                ));
                let _ = std::fs::copy(&self.path, &backup);
                let mut defaults = AppSettings::default();
                defaults.clamp_in_place();
                self.save(&defaults)?;
                Ok(defaults)
            }
        }
    }

    pub fn save(&self, settings: &AppSettings) -> CoreResult<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(settings)?;
        let tmp = self.path.with_extension(format!(
            "json.tmp-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_recovers_corrupt_settings() {
        let dir = tempfile::tempdir().unwrap();
        let store = SettingsStore::new(dir.path());
        let mut settings = store.load().unwrap();
        assert!(!settings.general.auto_open_on_complete);
        settings.download.split = 12;
        settings.speed_limit.turtle = TurtleMode::On;
        settings.general.auto_open_on_complete = true;
        store.save(&settings).unwrap();

        let reloaded = store.load().unwrap();
        assert_eq!(reloaded.download.split, 12);
        assert_eq!(reloaded.speed_limit.turtle, TurtleMode::On);
        assert!(reloaded.general.auto_open_on_complete);

        // Legacy settings.json files written before `auto_open_on_complete` existed must
        // deserialize cleanly without resetting user preferences, defaulting the toggle to false.
        let mut legacy_value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(store.path()).unwrap()).unwrap();
        legacy_value["general"]
            .as_object_mut()
            .unwrap()
            .remove("auto_open_on_complete");
        legacy_value.as_object_mut().unwrap().remove("browser");
        std::fs::write(
            store.path(),
            serde_json::to_string_pretty(&legacy_value).unwrap(),
        )
        .unwrap();
        let migrated = store.load().unwrap();
        assert_eq!(migrated.download.split, 12);
        assert!(!migrated.general.auto_open_on_complete);
        assert!(migrated.browser.enabled);
        assert_eq!(migrated.browser.port, DEFAULT_BROWSER_RPC_PORT);

        std::fs::write(store.path(), "{invalid json").unwrap();
        let recovered = store.load().unwrap();
        assert_eq!(recovered.download.split, DownloadSettings::default().split);
        assert!(!recovered.general.auto_open_on_complete);
    }
}
