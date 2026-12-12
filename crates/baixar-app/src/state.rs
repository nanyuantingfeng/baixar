//! Persistent UI state, sorting, multi-selection, and revision-cached summary metrics.

use std::cmp::Ordering as CmpOrdering;
use std::collections::HashSet;
use std::sync::Arc;

use cpui::Color;
use baixar_core::{
    AppSettings, ByteUnitSystem, CoreSnapshot, DownloadTask, ParsedSourceItem, TaskStatus,
    TorrentPreview, parse_download_input,
};

use crate::theme::PALETTE_16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PanelView {
    #[default]
    Downloads,
    AddTask,
    Dashboard,
    Notifications,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TaskFilter {
    #[default]
    All,
    Active,
    Completed,
    Error,
}

impl TaskFilter {
    pub fn matches(self, task: &DownloadTask) -> bool {
        match self {
            Self::All => true,
            Self::Active => task.status.is_active_group(),
            Self::Completed => task.status == TaskStatus::Completed,
            Self::Error => task.status == TaskStatus::Error,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TaskSort {
    #[default]
    Newest,
    SizeDesc,
    NameAsc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AddTaskTab {
    #[default]
    Links,
    Torrent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Download,
    SpeedLimit,
    BitTorrentProxy,
}

/// Precomputed per-revision summary metrics to avoid re-scanning tasks on static frames (Spec §6.4).
#[derive(Debug, Clone)]
pub struct CachedSummary {
    pub revision: u64,
    pub unit: ByteUnitSystem,
    pub all_count: usize,
    pub active_count: usize,
    pub completed_count: usize,
    pub error_count: usize,
    pub total_bytes_all: u64,
    #[allow(dead_code)]
    pub completed_bytes: u64,
    pub all_count_str: String,
    pub active_count_str: String,
    pub completed_count_str: String,
    pub error_count_str: String,
    pub mosaic_segments: Vec<(String, u64, usize)>,
    pub mosaic_bar_items: Arc<[(u64, Color)]>,
    pub mosaic_total: u64,
    pub task_ids: HashSet<String>,
}

impl Default for CachedSummary {
    fn default() -> Self {
        Self {
            revision: 0,
            unit: ByteUnitSystem::Decimal,
            all_count: 0,
            active_count: 0,
            completed_count: 0,
            error_count: 0,
            total_bytes_all: 0,
            completed_bytes: 0,
            all_count_str: "0".to_string(),
            active_count_str: String::new(),
            completed_count_str: String::new(),
            error_count_str: String::new(),
            mosaic_segments: Vec::new(),
            mosaic_bar_items: Arc::from([]),
            mosaic_total: 0,
            task_ids: HashSet::new(),
        }
    }
}

impl CachedSummary {
    pub fn sync_from(&mut self, snap: &CoreSnapshot) {
        let unit = snap.settings.general.byte_unit_system;
        if self.revision == snap.revision && self.unit == unit && self.revision != 0 {
            return;
        }
        self.revision = snap.revision;
        self.unit = unit;
        self.all_count = snap.tasks.len();

        let mut active_count = 0usize;
        let mut completed_count = 0usize;
        let mut error_count = 0usize;
        let mut total_bytes_all = 0u64;
        let mut completed_bytes = 0u64;
        let mut sized: Vec<(String, u64, usize)> = Vec::with_capacity(snap.tasks.len().min(32));

        self.task_ids.clear();
        self.task_ids.reserve(snap.tasks.len());

        // Single pass over all tasks instead of 6 separate scans.
        for (idx, t) in snap.tasks.iter().enumerate() {
            self.task_ids.insert(t.id.clone());
            let sz = t.total_bytes.max(t.downloaded_bytes);
            total_bytes_all = total_bytes_all.saturating_add(sz);
            if t.status.is_active_group() {
                active_count += 1;
            }
            if t.status == TaskStatus::Completed {
                completed_count += 1;
                completed_bytes = completed_bytes.saturating_add(sz);
            } else if t.status == TaskStatus::Error {
                error_count += 1;
            }
            if sz > 0 {
                sized.push((t.name.clone(), sz, idx));
            }
        }

        self.active_count = active_count;
        self.completed_count = completed_count;
        self.error_count = error_count;
        self.total_bytes_all = total_bytes_all;
        self.completed_bytes = completed_bytes;

        self.all_count_str = self.all_count.to_string();
        self.active_count_str = if active_count > 0 {
            active_count.to_string()
        } else {
            String::new()
        };
        self.completed_count_str = if completed_count > 0 {
            completed_count.to_string()
        } else {
            String::new()
        };
        self.error_count_str = if error_count > 0 {
            error_count.to_string()
        } else {
            String::new()
        };

        sized.sort_by_key(|a| std::cmp::Reverse(a.1));
        sized.truncate(12);
        let mosaic_total: u64 = sized.iter().map(|s| s.1).sum();
        let bar_items: Vec<(u64, Color)> = sized
            .iter()
            .map(|(_, bytes, idx)| (*bytes, PALETTE_16[*idx % PALETTE_16.len()]))
            .collect();
        self.mosaic_total = mosaic_total;
        self.mosaic_bar_items = Arc::from(bar_items);
        self.mosaic_segments = sized;
    }
}

/// Cached filtered & sorted task index list for `render_downloads`.
///
/// Recomputes only when `(revision, filter, sort, search)` changes instead of every UI frame.
#[derive(Debug, Clone, Default)]
pub struct DownloadsViewCache {
    revision: u64,
    filter: TaskFilter,
    sort: TaskSort,
    search: String,
    pub indices: Vec<usize>,
    pub total_visible_bytes: u64,
}

impl DownloadsViewCache {
    pub fn sync_from(
        &mut self,
        snap: &CoreSnapshot,
        filter: TaskFilter,
        sort: TaskSort,
        search: &str,
    ) {
        if self.revision == snap.revision
            && self.revision != 0
            && self.filter == filter
            && self.sort == sort
            && self.search == search
        {
            return;
        }
        self.revision = snap.revision;
        self.filter = filter;
        self.sort = sort;
        self.search.clear();
        self.search.push_str(search);

        let trimmed = search.trim();
        let query_lower = if trimmed.is_ascii() {
            None
        } else {
            Some(trimmed.to_lowercase())
        };

        self.indices.clear();
        let mut total_bytes = 0u64;

        for (idx, t) in snap.tasks.iter().enumerate() {
            if !filter.matches(t) {
                continue;
            }
            if !trimmed.is_empty() {
                let matched = if let Some(ref ql) = query_lower {
                    t.name.to_lowercase().contains(ql)
                        || t.final_path.to_lowercase().contains(ql)
                        || t.uris.iter().any(|u| u.to_lowercase().contains(ql))
                } else {
                    contains_ascii_ignore_case(&t.name, trimmed)
                        || contains_ascii_ignore_case(&t.final_path, trimmed)
                        || t.uris
                            .iter()
                            .any(|u| contains_ascii_ignore_case(u, trimmed))
                };
                if !matched {
                    continue;
                }
            }
            total_bytes = total_bytes.saturating_add(t.total_bytes.max(t.downloaded_bytes));
            self.indices.push(idx);
        }

        let tasks = &snap.tasks;
        match sort {
            TaskSort::Newest => {
                self.indices
                    .sort_by_key(|&i| std::cmp::Reverse(tasks[i].created_at));
            }
            TaskSort::SizeDesc => {
                self.indices.sort_by_key(|&i| {
                    std::cmp::Reverse(tasks[i].total_bytes.max(tasks[i].downloaded_bytes))
                });
            }
            TaskSort::NameAsc => {
                self.indices
                    .sort_by(|&a, &b| cmp_ignore_case(&tasks[a].name, &tasks[b].name));
            }
        }

        self.total_visible_bytes = total_bytes;
    }
}

/// Zero-allocation ASCII case-insensitive substring check.
pub fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    let n_bytes = needle.as_bytes();
    if n_bytes.is_empty() {
        return true;
    }
    let h_bytes = haystack.as_bytes();
    if n_bytes.len() > h_bytes.len() {
        return false;
    }
    h_bytes
        .windows(n_bytes.len())
        .any(|win| win.eq_ignore_ascii_case(n_bytes))
}

/// Zero-allocation case-insensitive string comparator (ASCII fast path + Unicode fallback).
pub fn cmp_ignore_case(a: &str, b: &str) -> CmpOrdering {
    if a.is_ascii() && b.is_ascii() {
        for (ba, bb) in a.bytes().zip(b.bytes()) {
            let ord = ba.to_ascii_lowercase().cmp(&bb.to_ascii_lowercase());
            if ord != CmpOrdering::Equal {
                return ord;
            }
        }
        return a.len().cmp(&b.len());
    }
    let mut ca = a.chars().flat_map(char::to_lowercase);
    let mut cb = b.chars().flat_map(char::to_lowercase);
    loop {
        match (ca.next(), cb.next()) {
            (Some(x), Some(y)) => {
                let ord = x.cmp(&y);
                if ord != CmpOrdering::Equal {
                    return ord;
                }
            }
            (None, None) => return CmpOrdering::Equal,
            (None, Some(_)) => return CmpOrdering::Less,
            (Some(_), None) => return CmpOrdering::Greater,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AddTaskDraft {
    pub tab: AddTaskTab,
    pub urls_text: String,
    pub save_dir: String,
    pub filename: String,
    pub split: u32,
    pub dl_limit_kbps: String,
    pub user_agent: String,
    pub referer: String,
    pub cookie: String,
    pub proxy: String,
    pub start_paused: bool,
    pub show_advanced: bool,
    // Torrent tab fields
    pub torrent_bytes: Option<Vec<u8>>,
    pub torrent_preview: Option<TorrentPreview>,
    pub torrent_selected_files: HashSet<usize>,
    pub torrent_error: Option<String>,
    // Cached URL parse results (recomputed only when `urls_text` changes)
    parsed_cache_input: String,
    parsed_cache_items: Vec<ParsedSourceItem>,
}

impl AddTaskDraft {
    pub fn parsed_links(&mut self) -> &[ParsedSourceItem] {
        if self.parsed_cache_input != self.urls_text {
            self.parsed_cache_input.clear();
            self.parsed_cache_input.push_str(&self.urls_text);
            self.parsed_cache_items = parse_download_input(&self.urls_text);
        }
        &self.parsed_cache_items
    }

    pub fn reset_from_settings(&mut self, settings: &AppSettings) {
        self.urls_text.clear();
        self.parsed_cache_input.clear();
        self.parsed_cache_items.clear();
        self.save_dir = settings.general.default_save_dir.clone();
        self.filename.clear();
        self.split = settings.download.split;
        self.dl_limit_kbps.clear();
        self.user_agent.clear();
        self.referer.clear();
        self.cookie.clear();
        self.proxy.clear();
        self.start_paused = false;
        self.show_advanced = false;
        self.torrent_bytes = None;
        self.torrent_preview = None;
        self.torrent_selected_files.clear();
        self.torrent_error = None;
    }

    pub fn load_torrent_bytes(&mut self, bytes: Vec<u8>) {
        match baixar_core::parse_torrent_preview(&bytes) {
            Ok(preview) => {
                self.torrent_selected_files = preview.files.iter().map(|f| f.index).collect();
                self.torrent_preview = Some(preview);
                self.torrent_bytes = Some(bytes);
                self.torrent_error = None;
                self.tab = AddTaskTab::Torrent;
            }
            Err(err) => {
                self.torrent_error = Some(err.to_string());
                self.torrent_preview = None;
                self.torrent_bytes = None;
                self.torrent_selected_files.clear();
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct SettingsDraft {
    pub settings: AppSettings,
    pub base_dl_kbps: String,
    pub base_ul_kbps: String,
    pub alt_dl_kbps: String,
    pub alt_ul_kbps: String,
    pub adaptive_dl_mbps: String,
    pub adaptive_ul_mbps: String,
    pub bt_port_text: String,
    pub proxy_port_text: String,
    pub proxy_bypass_text: String,
    pub custom_trackers_text: String,
    pub seed_ratio_text: String,
    pub dirty: bool,
}

impl SettingsDraft {
    pub fn from_settings(settings: &AppSettings) -> Self {
        Self {
            base_dl_kbps: bytes_to_kbps_str(settings.speed_limit.base.download),
            base_ul_kbps: bytes_to_kbps_str(settings.speed_limit.base.upload),
            alt_dl_kbps: bytes_to_kbps_str(settings.speed_limit.alt.download),
            alt_ul_kbps: bytes_to_kbps_str(settings.speed_limit.alt.upload),
            adaptive_dl_mbps: bytes_to_mbps_str(settings.speed_limit.adaptive.link_down),
            adaptive_ul_mbps: bytes_to_mbps_str(settings.speed_limit.adaptive.link_up),
            bt_port_text: settings.download.bt_listen_port.to_string(),
            proxy_port_text: settings.proxy.port.to_string(),
            proxy_bypass_text: settings.proxy.bypass.join(", "),
            custom_trackers_text: settings.tracker.custom_trackers.join("\n"),
            seed_ratio_text: format!("{:.2}", settings.download.seed_ratio),
            settings: settings.clone(),
            dirty: false,
        }
    }

    pub fn build_settings(&self) -> AppSettings {
        let mut s = self.settings.clone();
        s.speed_limit.base.download = parse_kbps_to_bytes(&self.base_dl_kbps);
        s.speed_limit.base.upload = parse_kbps_to_bytes(&self.base_ul_kbps);
        s.speed_limit.alt.download = parse_kbps_to_bytes(&self.alt_dl_kbps);
        s.speed_limit.alt.upload = parse_kbps_to_bytes(&self.alt_ul_kbps);
        s.speed_limit.adaptive.link_down = parse_mbps_to_bytes(&self.adaptive_dl_mbps);
        s.speed_limit.adaptive.link_up = parse_mbps_to_bytes(&self.adaptive_ul_mbps);

        if let Ok(port) = self.bt_port_text.trim().parse::<u16>()
            && port >= 1024
        {
            s.download.bt_listen_port = port;
        }
        if let Ok(port) = self.proxy_port_text.trim().parse::<u16>()
            && port > 0
        {
            s.proxy.port = port;
        }
        if let Ok(ratio) = self.seed_ratio_text.trim().parse::<f64>()
            && ratio.is_finite()
            && ratio >= 0.0
        {
            s.download.seed_ratio = ratio;
        }
        s.proxy.bypass = self
            .proxy_bypass_text
            .split([',', '\n'])
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        s.tracker.custom_trackers = self
            .custom_trackers_text
            .lines()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        s
    }
}

pub fn parse_kbps_to_bytes(raw: &str) -> u64 {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return 0;
    }
    trimmed
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| (v * 1024.0).round() as u64)
        .unwrap_or(0)
}

fn bytes_to_kbps_str(bps: u64) -> String {
    if bps == 0 {
        String::new()
    } else {
        format!("{}", bps / 1024)
    }
}

fn bytes_to_mbps_str(bps: u64) -> String {
    if bps == 0 {
        String::new()
    } else {
        format!("{:.1}", (bps as f64 * 8.0) / 1_000_000.0)
    }
}

fn parse_mbps_to_bytes(raw: &str) -> u64 {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return 0;
    }
    trimmed
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| ((v * 1_000_000.0) / 8.0).round() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
pub struct DeleteConfirmState {
    pub task_ids: Vec<String>,
    pub summary_label: String,
    pub delete_files: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_and_unicode_case_insensitive_helpers_match_expected() {
        assert!(contains_ascii_ignore_case("macOS-Sequoia.ISO", "sequoia"));
        assert!(contains_ascii_ignore_case("macOS-Sequoia.ISO", "ISO"));
        assert!(!contains_ascii_ignore_case("short", "muchlonger"));
        assert_eq!(cmp_ignore_case("alpha.zip", "Beta.zip"), CmpOrdering::Less);
        assert_eq!(cmp_ignore_case("Beta.zip", "beta.zip"), CmpOrdering::Equal);
        assert_eq!(cmp_ignore_case("文件A", "文件b"), CmpOrdering::Less);
    }
}
