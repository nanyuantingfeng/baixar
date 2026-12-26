//! Pure Rust BitTorrent & Magnet engine powered by `librqbit` 9.x.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use librqbit::api::TorrentIdOrHash;
use librqbit::limits::LimitsConfig;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, DhtSessionConfig, ListenerMode,
    ListenerOptions, Session, SessionOptions, SessionPersistenceConfig, TorrentStatsState,
    torrent_from_bytes,
};
use tracing::{info, warn};
use url::Url;

use crate::error::{CoreError, CoreResult};
use crate::model::{TaskFile, TaskStatus, TorrentPreview};
use crate::settings::AppSettings;

#[derive(Debug, Clone)]
pub struct BtTaskSnapshot {
    pub rqbit_id: usize,
    pub info_hash: String,
    pub name: String,
    pub status: TaskStatus,
    pub total_bytes: u64,
    pub downloaded_bytes: u64,
    pub uploaded_bytes: u64,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub peers: u32,
    pub seeds: u32,
    pub files: Vec<TaskFile>,
    /// Lightweight per-file completed byte counts when metadata already exists (avoids cloning paths every tick).
    pub file_progress: Vec<u64>,
    pub selected_files: Vec<usize>,
    pub trackers: Vec<String>,
    pub output_folder: String,
    pub error_message: Option<String>,
}

/// Inspect a `.torrent` file offline without adding it to the session.
pub fn parse_torrent_preview(torrent_bytes: &[u8]) -> CoreResult<TorrentPreview> {
    let parsed = torrent_from_bytes(torrent_bytes)
        .map_err(|e| CoreError::BitTorrent(format!("failed to parse torrent: {e}")))?;

    let info_hash = parsed.info_hash.as_string();
    let trackers: Vec<String> = parsed
        .iter_announce()
        .map(|b| String::from_utf8_lossy(b.as_ref()).into_owned())
        .collect();

    let validated = parsed
        .info
        .data
        .validate()
        .map_err(|e| CoreError::BitTorrent(format!("invalid torrent metadata: {e}")))?;

    let is_private = validated.info().private;
    let name = validated
        .name()
        .map(|n| n.into_owned())
        .unwrap_or_else(|| info_hash.clone());

    let mut files = Vec::new();
    let mut total_size = 0u64;
    for (idx, details) in validated.iter_file_details().enumerate() {
        let path = details
            .filename
            .to_pathbuf()
            .to_string_lossy()
            .into_owned();
        total_size = total_size.saturating_add(details.len);
        files.push(TaskFile {
            index: idx,
            path,
            size: details.len,
            completed_bytes: 0,
            selected: true,
        });
    }

    Ok(TorrentPreview {
        name,
        info_hash,
        total_size,
        is_private,
        trackers,
        files,
    })
}

pub struct BtEngine {
    session: Arc<Session>,
}

impl BtEngine {
    pub async fn start(
        data_dir: &Path,
        settings: &AppSettings,
        extra_trackers: &[String],
    ) -> CoreResult<Self> {
        let default_dir = PathBuf::from(&settings.general.default_save_dir);
        let _ = tokio::fs::create_dir_all(&default_dir).await;

        let rqbit_state_dir = data_dir.join("rqbit");
        let _ = tokio::fs::create_dir_all(&rqbit_state_dir).await;

        let parsed_trackers: HashSet<Url> = extra_trackers
            .iter()
            .filter_map(|s| Url::parse(s).ok())
            .collect();

        let listen_addr = SocketAddr::new(
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            settings.download.bt_listen_port,
        );

        let ratelimits = LimitsConfig {
            download_bps: NonZeroU32::new(
                settings
                    .speed_limit
                    .base
                    .download
                    .min(u64::from(u32::MAX)) as u32,
            ),
            upload_bps: NonZeroU32::new(
                settings
                    .speed_limit
                    .base
                    .upload
                    .min(u64::from(u32::MAX)) as u32,
            ),
        };

        let opts = SessionOptions {
            dht: if settings.download.dht_enabled {
                Some(DhtSessionConfig::default())
            } else {
                None
            },
            fastresume: true,
            persistence: Some(SessionPersistenceConfig::Json {
                folder: Some(rqbit_state_dir),
            }),
            listen: Some(ListenerOptions {
                mode: ListenerMode::TcpAndUtp,
                listen_addr,
                enable_upnp_port_forwarding: true,
                ..Default::default()
            }),
            ratelimits,
            trackers: parsed_trackers.clone(),
            peer_limit: Some(settings.download.bt_max_peers),
            client_name_and_version: Some("Baixar/0.1".to_string()),
            ..Default::default()
        };

        let session = match Session::new_with_opts(default_dir.clone(), opts).await {
            Ok(s) => s,
            Err(first_err) => {
                warn!("librqbit failed on configured port ({first_err}); retrying with ephemeral port");
                let fallback = SessionOptions {
                    dht: if settings.download.dht_enabled {
                        Some(DhtSessionConfig::default())
                    } else {
                        None
                    },
                    fastresume: true,
                    persistence: Some(SessionPersistenceConfig::Json {
                        folder: Some(data_dir.join("rqbit")),
                    }),
                    listen: None,
                    ratelimits,
                    trackers: parsed_trackers,
                    peer_limit: Some(settings.download.bt_max_peers),
                    client_name_and_version: Some("Baixar/0.1".to_string()),
                    ..Default::default()
                };
                Session::new_with_opts(default_dir, fallback)
                    .await
                    .map_err(|e| CoreError::BitTorrent(format!("failed to start BT engine: {e}")))?
            }
        };

        info!("embedded librqbit BitTorrent engine started");
        Ok(Self { session })
    }

    pub fn set_rate_limits(&self, download_bps: u64, upload_bps: u64) {
        let dl = NonZeroU32::new(download_bps.min(u64::from(u32::MAX)) as u32);
        let ul = NonZeroU32::new(upload_bps.min(u64::from(u32::MAX)) as u32);
        self.session.ratelimits.set_download_bps(dl);
        self.session.ratelimits.set_upload_bps(ul);
    }

    pub async fn add_magnet(
        &self,
        magnet_uri: &str,
        save_dir: &str,
        paused: bool,
        extra_trackers: Vec<String>,
    ) -> CoreResult<BtTaskSnapshot> {
        let opts = AddTorrentOptions {
            paused,
            overwrite: true,
            output_folder: Some(save_dir.to_string()),
            trackers: if extra_trackers.is_empty() {
                None
            } else {
                Some(extra_trackers)
            },
            ..Default::default()
        };
        let resp = self
            .session
            .add_torrent(AddTorrent::from_url(magnet_uri), Some(opts))
            .await
            .map_err(|e| CoreError::BitTorrent(format!("failed to add magnet: {e}")))?;
        self.response_to_snapshot(resp)
    }

    pub async fn add_torrent_bytes(
        &self,
        bytes: Vec<u8>,
        save_dir: &str,
        only_files: Option<Vec<usize>>,
        paused: bool,
        extra_trackers: Vec<String>,
    ) -> CoreResult<BtTaskSnapshot> {
        let opts = AddTorrentOptions {
            paused,
            overwrite: true,
            only_files,
            output_folder: Some(save_dir.to_string()),
            trackers: if extra_trackers.is_empty() {
                None
            } else {
                Some(extra_trackers)
            },
            ..Default::default()
        };
        let resp = self
            .session
            .add_torrent(AddTorrent::from_bytes(Bytes::from(bytes)), Some(opts))
            .await
            .map_err(|e| CoreError::BitTorrent(format!("failed to add torrent: {e}")))?;
        self.response_to_snapshot(resp)
    }

    fn response_to_snapshot(&self, resp: AddTorrentResponse) -> CoreResult<BtTaskSnapshot> {
        let handle = resp
            .into_handle()
            .ok_or_else(|| CoreError::BitTorrent("torrent response had no handle".to_string()))?;
        Ok(snapshot_handle(&handle, true, true))
    }

    pub async fn pause(&self, rqbit_id: usize) -> CoreResult<()> {
        let Some(handle) = self.session.get(TorrentIdOrHash::Id(rqbit_id)) else {
            return Ok(());
        };
        if !handle.is_paused() {
            self.session
                .pause(&handle)
                .await
                .map_err(|e| CoreError::BitTorrent(e.to_string()))?;
        }
        Ok(())
    }

    pub async fn unpause(&self, rqbit_id: usize) -> CoreResult<()> {
        let Some(handle) = self.session.get(TorrentIdOrHash::Id(rqbit_id)) else {
            return Err(CoreError::BitTorrent(format!(
                "torrent #{rqbit_id} not found in session"
            )));
        };
        if handle.is_paused() {
            self.session
                .unpause(&handle)
                .await
                .map_err(|e| CoreError::BitTorrent(e.to_string()))?;
        }
        Ok(())
    }

    pub async fn delete(&self, rqbit_id: usize, delete_files: bool) -> CoreResult<()> {
        if self.session.get(TorrentIdOrHash::Id(rqbit_id)).is_none() {
            return Ok(());
        }
        self.session
            .delete(TorrentIdOrHash::Id(rqbit_id), delete_files)
            .await
            .map_err(|e| CoreError::BitTorrent(e.to_string()))?;
        Ok(())
    }

    pub async fn update_only_files(
        &self,
        rqbit_id: usize,
        selected_files: &[usize],
    ) -> CoreResult<()> {
        let Some(handle) = self.session.get(TorrentIdOrHash::Id(rqbit_id)) else {
            return Err(CoreError::BitTorrent(format!(
                "torrent #{rqbit_id} not found"
            )));
        };
        let set: HashSet<usize> = selected_files.iter().copied().collect();
        self.session
            .update_only_files(&handle, &set)
            .await
            .map_err(|e| CoreError::BitTorrent(e.to_string()))?;
        Ok(())
    }

    pub fn list_snapshots(&self) -> Vec<BtTaskSnapshot> {
        self.session.with_torrents(|iter| {
            iter.map(|(_, handle)| snapshot_handle(handle, true, true))
                .collect()
        })
    }

    /// Lightweight differential BT polling: skips static/unchanged torrents entirely and avoids
    /// rebuilding `files` or `trackers` when neither progress nor metadata changed.
    pub fn poll_changed_snapshots(
        &self,
        known: &HashMap<usize, BtKnownState>,
    ) -> (usize, Vec<BtTaskSnapshot>) {
        self.session.with_torrents(|iter| {
            let mut total_torrents = 0usize;
            let mut out = Vec::new();
            for (rqbit_id, handle) in iter {
                total_torrents += 1;
                let stats = handle.stats();
                let (download_speed, upload_speed, peers, seeds) =
                    if let Some(live) = &stats.live {
                        (
                            live.download_speed.as_bytes(),
                            live.upload_speed.as_bytes(),
                            live.snapshot.peer_stats.live,
                            live.snapshot.peer_stats.live_seeders,
                        )
                    } else {
                        (0, 0, 0, 0)
                    };
                let status = map_bt_status(&stats);

                if let Some(prev) = known.get(&rqbit_id) {
                    let unchanged = prev.status == status
                        && prev.total_bytes == stats.total_bytes
                        && prev.downloaded_bytes == stats.progress_bytes
                        && prev.uploaded_bytes == stats.uploaded_bytes
                        && prev.download_speed == download_speed
                        && prev.upload_speed == upload_speed
                        && prev.peers == peers
                        && prev.seeds == seeds
                        && (prev.has_files || stats.total_bytes == 0);
                    if unchanged {
                        continue;
                    }
                    // Full file metadata (with path strings) is only needed on initial discovery;
                    // subsequent progress ticks only carry flat `file_progress` byte counts.
                    let include_files = !prev.has_files && stats.total_bytes > 0;
                    let include_file_progress =
                        prev.has_files && prev.downloaded_bytes != stats.progress_bytes;
                    let include_trackers = !prev.has_trackers;
                    out.push(snapshot_handle_with_stats(
                        handle,
                        stats,
                        status,
                        download_speed,
                        upload_speed,
                        peers,
                        seeds,
                        include_files,
                        include_file_progress,
                        include_trackers,
                    ));
                } else {
                    out.push(snapshot_handle_with_stats(
                        handle,
                        stats,
                        status,
                        download_speed,
                        upload_speed,
                        peers,
                        seeds,
                        true,
                        false,
                        true,
                    ));
                }
            }
            (total_torrents, out)
        })
    }

    pub async fn stop(&self) {
        self.session.stop().await;
    }
}

#[derive(Debug, Clone, Copy)]
pub struct BtKnownState {
    pub status: TaskStatus,
    pub total_bytes: u64,
    pub downloaded_bytes: u64,
    pub uploaded_bytes: u64,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub peers: u32,
    pub seeds: u32,
    pub has_files: bool,
    pub has_trackers: bool,
}

fn map_bt_status(stats: &librqbit::TorrentStats) -> TaskStatus {
    match stats.state {
        TorrentStatsState::Initializing { paused } => {
            if paused {
                TaskStatus::Paused
            } else if stats.total_bytes == 0 {
                TaskStatus::FetchingMetadata
            } else {
                TaskStatus::Downloading
            }
        }
        TorrentStatsState::Live => {
            if stats.finished {
                TaskStatus::Seeding
            } else if stats.total_bytes == 0 {
                TaskStatus::FetchingMetadata
            } else {
                TaskStatus::Downloading
            }
        }
        TorrentStatsState::Paused => {
            if stats.finished && stats.total_bytes > 0 {
                TaskStatus::Completed
            } else {
                TaskStatus::Paused
            }
        }
        TorrentStatsState::Error => TaskStatus::Error,
    }
}

fn snapshot_handle(
    handle: &Arc<librqbit::ManagedTorrent>,
    include_files: bool,
    include_trackers: bool,
) -> BtTaskSnapshot {
    let stats = handle.stats();
    let (download_speed, upload_speed, peers, seeds) = if let Some(live) = &stats.live {
        (
            live.download_speed.as_bytes(),
            live.upload_speed.as_bytes(),
            live.snapshot.peer_stats.live,
            live.snapshot.peer_stats.live_seeders,
        )
    } else {
        (0, 0, 0, 0)
    };
    let status = map_bt_status(&stats);
    snapshot_handle_with_stats(
        handle,
        stats,
        status,
        download_speed,
        upload_speed,
        peers,
        seeds,
        include_files,
        false,
        include_trackers,
    )
}

#[allow(clippy::too_many_arguments)]
fn snapshot_handle_with_stats(
    handle: &Arc<librqbit::ManagedTorrent>,
    stats: librqbit::TorrentStats,
    status: TaskStatus,
    download_speed: u64,
    upload_speed: u64,
    peers: u32,
    seeds: u32,
    include_files: bool,
    include_file_progress: bool,
    include_trackers: bool,
) -> BtTaskSnapshot {
    let info_hash = handle.info_hash().as_string();
    let name = handle.name().unwrap_or_else(|| info_hash.clone());
    let output_folder = handle.output_folder().to_string_lossy().into_owned();
    let trackers: Vec<String> = if include_trackers {
        handle
            .shared()
            .trackers
            .iter()
            .map(Url::to_string)
            .collect()
    } else {
        Vec::new()
    };

    let (files, file_progress, selected_files) = if include_files {
        let only_files_set: Option<HashSet<usize>> = handle
            .only_files()
            .map(|v| v.into_iter().collect());
        let files: Vec<TaskFile> = handle
            .with_metadata(|meta| {
                meta.file_infos
                    .iter()
                    .enumerate()
                    .map(|(idx, fi)| {
                        let completed = stats.file_progress.get(idx).copied().unwrap_or(0);
                        let selected = only_files_set
                            .as_ref()
                            .map(|s| s.contains(&idx))
                            .unwrap_or(true);
                        TaskFile {
                            index: idx,
                            path: fi.relative_filename.to_string_lossy().into_owned(),
                            size: fi.len,
                            completed_bytes: completed.min(fi.len),
                            selected,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let selected_files: Vec<usize> = files
            .iter()
            .filter(|f| f.selected)
            .map(|f| f.index)
            .collect();
        (files, Vec::new(), selected_files)
    } else if include_file_progress {
        (Vec::new(), stats.file_progress, Vec::new())
    } else {
        (Vec::new(), Vec::new(), Vec::new())
    };

    BtTaskSnapshot {
        rqbit_id: handle.id(),
        info_hash,
        name,
        status,
        total_bytes: stats.total_bytes,
        downloaded_bytes: stats.progress_bytes,
        uploaded_bytes: stats.uploaded_bytes,
        download_speed,
        upload_speed,
        peers,
        seeds,
        files,
        file_progress,
        selected_files,
        trackers,
        output_folder,
        error_message: stats.error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_file_torrent_preview() {
        // Minimal valid bencoded v1 torrent: announce + info { length, name, piece length, pieces(20 bytes), private }
        let announce = b"udp://tracker.example:1337/announce";
        let mut raw = Vec::new();
        raw.extend_from_slice(format!("d8:announce{}:", announce.len()).as_bytes());
        raw.extend_from_slice(announce);
        raw.extend_from_slice(
            b"4:infod6:lengthi262144e4:name10:ubuntu.iso12:piece lengthi262144e6:pieces20:",
        );
        raw.extend_from_slice(&[0x11u8; 20]);
        raw.extend_from_slice(b"7:privatei1eee");

        let preview = parse_torrent_preview(&raw).unwrap();
        assert_eq!(preview.name, "ubuntu.iso");
        assert_eq!(preview.total_size, 262_144);
        assert!(preview.is_private);
        assert_eq!(preview.files.len(), 1);
        assert_eq!(preview.files[0].path, "ubuntu.iso");
        assert_eq!(preview.trackers, vec!["udp://tracker.example:1337/announce"]);
        assert_eq!(preview.info_hash.len(), 40);
    }
}
