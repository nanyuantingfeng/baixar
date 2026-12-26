//! Pure Rust high-performance dynamic multi-segment resumable HTTP/HTTPS download engine.
//!
//! Download strategy & performance architecture inspired by Mister Download Manager (`mdm-engine`):
//! - **True multi-TCP parallelism (`.http1_only()`)**: prevents HTTP/2 from multiplexing all
//!   range workers onto a single congested TCP flow, while keeping keep-alive socket reuse and
//!   TLS session resumption via connection pooling (`pool_idle_timeout = 15s`).
//! - **Happy-Eyeballs DNS racing (`RacingDnsResolver`)**: avoids stalls on dead IPv6/IPv4 records.
//! - **Zero-waste streaming probe**: fresh downloads open a single plain `GET` whose response
//!   streams immediately on connection 0 while extra workers fetch the spread ranges; if the
//!   server ignores `Range`, connection 0 seamlessly completes the whole file without restarting.
//! - **Dynamic work-stealing segmentation (`Planner`)**: finished workers preempt slow starters
//!   or proportionally split the slowest remaining segment (4 KiB-aligned, guarded by
//!   `worth_splitting`) instead of sitting idle during the tail.
//! - **Stall & slow-connection shedding**: reconnects stalled connections after ~2s (excluding
//!   disk wait) and sheds crawling paths (< 1/4 fair per-connection share via `LinkMeter`).
//! - **Adaptive per-host concurrency limits (`HostLimits`)**: learns host caps on 429/503/403
//!   refusals, isolates single-worker failures, respects `Retry-After`, and wakes throttled
//!   workers as soon as one of our own connections ends.
//! - **Overlapped pipelined positional disk I/O**: single shared `Arc<std::fs::File>` written via
//!   lockless `pwrite`/`seek_write` with pooled fixed 256 KiB batches, 4 MiB write coalescing,
//!   and bounded memory backpressure while network reads continue concurrently.
//! - **Safe resume & auto-refresh**: RFC 9110 strong validators + `If-Range`, 64-byte disk
//!   overlap verification on resume, adaptive crash-safe `sync_data` checkpointing, credential
//!   scoping across cross-host redirects, and automatic expired redirect URL refresh.

use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use reqwest::header::{
    ACCEPT_RANGES, AUTHORIZATION, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, COOKIE, DATE,
    ETAG, HeaderMap, HeaderName, HeaderValue, IF_RANGE, LAST_MODIFIED, PROXY_AUTHORIZATION, RANGE,
    REFERER, RETRY_AFTER, USER_AGENT,
};
use reqwest::{Client, Proxy, Response, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use url::Url;

use crate::dns::RacingDnsResolver;
use crate::error::{CoreError, CoreResult, DownloadErrorCode};
use crate::host_limits::{HostLimits, server_key};
use crate::planner::{Claim, Planner, SavedSegment, WorkerId};
use crate::sanitize::{incomplete_path, part_state_path, pick_unique_filename, sanitize_filename};
use crate::settings::{DownloadSettings, ProxySettings};
use crate::speed_limit::BandwidthLimiter;

/// Fixed pooled buffer size per batch (never grown, recycled via `spare`).
const BATCH_BYTES: usize = 256 * 1024;
/// Maximum coalesced bytes per `spawn_blocking` positional disk write.
const WRITE_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Maximum recycled empty buffers retained per worker.
const SPARE_MAX: usize = WRITE_MAX_BYTES / BATCH_BYTES;
/// Partial buffer flush interval so slow connections show smooth progress and preserve data.
const FLUSH_EVERY: Duration = Duration::from_secs(1);

/// Steady-state in-memory pipeline budget across workers (keeps disk & network overlapped
/// without ballooning RSS when the disk is slower than the network).
const HOLD_STEADY_BYTES: u64 = 32 * 1024 * 1024;
/// Expanded memory budget while a checkpoint `sync_data` is running so connections keep receiving.
const HOLD_MAX_BYTES: u64 = 128 * 1024 * 1024;
/// Disk write wait duration that signals the disk is currently setting the pace.
const DISK_HELD_THRESHOLD: Duration = Duration::from_millis(50);

/// Minimum response duration & bytes before its speed sets the single-connection yardstick.
const BEST_AFTER: Duration = Duration::from_millis(100);
const BEST_MIN_BYTES: u64 = 256 * 1024;
/// Window for measuring aggregate download throughput across connections.
const LINK_WINDOW: Duration = Duration::from_secs(1);

/// Slow-connection shedding thresholds (MDM `SHED_*`).
const SHED_GRACE: Duration = Duration::from_secs(2);
const SHED_RATIO: u64 = 4;
const SHED_LEFT: Duration = Duration::from_secs(2);

/// Stalled-connection detection & idle tail-takeover polling intervals.
const STALL_AFTER: Duration = Duration::from_secs(2);
const LOOK_UP_EVERY: Duration = Duration::from_millis(250);
const IDLE_LOOK: Duration = Duration::from_millis(200);

/// Preemption grace period multiplier over probe TTFB and floor.
const PREEMPT_TTFB_MULT: u32 = 2;
const PREEMPT_MIN: Duration = Duration::from_millis(20);

/// Resume overlap check: re-fetch up to 64 trailing bytes of a resumed segment to detect
/// remote file changes even when the server omits ETag/Last-Modified.
const VERIFY_OVERLAP_BYTES: u64 = 64;

/// Keep-alive idle timeout shorter than most servers' keep-alive window to avoid stale resets.
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_REDIRECTS: usize = 20;

/// Retry & throttling bounds.
const RETRY_AFTER_MAX: Duration = Duration::from_secs(60);
const BUSY_GIVE_UP: Duration = Duration::from_secs(5 * 60);
const OWN_END_GRACE_DIV: u32 = 4;
const FIRST_SILENCES_LIMIT: u32 = 2;
const REFRESH_COOLDOWN: Duration = Duration::from_secs(120);

/// Adaptive crash-safe checkpoint thresholds (MDM `Synced`).
const SYNC_BYTES_MIN: u64 = 16 * 1024 * 1024;
const SYNC_BYTES_MAX: u64 = 128 * 1024 * 1024;
const SYNC_EVERY: Duration = Duration::from_secs(30);
const FIRST_SYNC_RATE: u64 = 32 * 1024 * 1024;
const CHECKPOINT_TICK: Duration = Duration::from_secs(2);

/// Range support state learned dynamically from server answers.
const RANGES_UNKNOWN: u8 = 0;
const RANGES_YES: u8 = 1;
const RANGES_NO: u8 = 2;

#[derive(Debug, Clone)]
pub struct HttpProbeResult {
    pub final_url: String,
    pub total_bytes: u64,
    pub accept_ranges: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub suggested_filename: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Validators {
    etag: Option<String>,
    etag_host: Option<String>,
    last_modified: Option<String>,
}

impl Validators {
    fn from_headers(headers: &HeaderMap, host: Option<&str>) -> Self {
        let raw_etag = header_string(headers, &ETAG);
        let etag = match raw_etag.as_deref().map(str::trim) {
            Some(e) if is_strong_etag(e) => Some(e.to_owned()),
            Some(_) => return Self::default(),
            None => None,
        };
        let raw_lm = header_string(headers, &LAST_MODIFIED);
        let raw_date = header_string(headers, &DATE);
        let last_modified = raw_lm.filter(|lm| is_strong_date(lm, raw_date.as_deref()));
        Self {
            etag_host: etag.as_ref().and_then(|_| host.map(str::to_owned)),
            etag,
            last_modified,
        }
    }

    fn from_saved(
        etag: Option<String>,
        etag_host: Option<String>,
        last_modified: Option<String>,
        fallback_host: Option<&str>,
    ) -> Self {
        let etag = etag.filter(|e| is_strong_etag(e.trim()));
        let etag_host = etag
            .as_ref()
            .and_then(|_| etag_host.or_else(|| fallback_host.map(str::to_owned)));
        Self {
            etag,
            etag_host,
            last_modified,
        }
    }

    fn if_range(&self, host: Option<&str>) -> Option<&str> {
        self.etag
            .as_deref()
            .filter(|_| self.etag_host.as_deref() == host)
            .or(self.last_modified.as_deref())
    }

    fn contradicts(&self, other: &Validators) -> bool {
        if let (Some(a), Some(b)) = (&self.etag, &other.etag)
            && self.etag_host == other.etag_host
            && a != b
        {
            return true;
        }
        if let (Some(a), Some(b)) = (&self.last_modified, &other.last_modified)
            && a != b
        {
            return true;
        }
        false
    }
}

/// Persisted segment checkpoint (inclusive `end`, compatible with existing `.baixar.partstate.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SegmentCheckpoint {
    start: u64,
    end: u64,
    downloaded: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PartStateFile {
    url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin_url: Option<String>,
    total_bytes: u64,
    etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    etag_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_modified: Option<String>,
    segments: Vec<SegmentCheckpoint>,
}

impl PartStateFile {
    fn from_saved(
        url: String,
        origin_url: Option<String>,
        total_bytes: u64,
        validators: &Validators,
        segments: &[SavedSegment],
    ) -> Self {
        let checkpoints = segments
            .iter()
            .filter(|s| s.end > s.start)
            .map(|s| SegmentCheckpoint {
                start: s.start,
                end: s.end - 1,
                downloaded: s.cursor.saturating_sub(s.start),
            })
            .collect();
        Self {
            url,
            origin_url,
            total_bytes,
            etag: validators.etag.clone(),
            etag_host: validators.etag_host.clone(),
            last_modified: validators.last_modified.clone(),
            segments: checkpoints,
        }
    }

    fn to_saved_segments(&self) -> Vec<SavedSegment> {
        self.segments
            .iter()
            .map(|s| {
                let end = s.end.saturating_add(1);
                let cursor = s.start.saturating_add(s.downloaded).min(end);
                SavedSegment {
                    start: s.start,
                    cursor,
                    end,
                }
            })
            .collect()
    }
}

/// Live atomic metrics shared between active HTTP download workers and the coordinator.
pub struct HttpProgressTracker {
    pub total_bytes: AtomicU64,
    pub downloaded_bytes: AtomicU64,
    pub active_connections: AtomicU32,
}

impl HttpProgressTracker {
    pub fn new(total_bytes: u64, downloaded_bytes: u64) -> Self {
        Self {
            total_bytes: AtomicU64::new(total_bytes),
            downloaded_bytes: AtomicU64::new(downloaded_bytes),
            active_connections: AtomicU32::new(0),
        }
    }
}

#[derive(Debug, Clone)]
pub struct HttpDownloadJob {
    pub url: String,
    pub save_dir: PathBuf,
    pub desired_filename: Option<String>,
    pub existing_final_path: Option<PathBuf>,
    pub headers: HashMap<String, String>,
    pub user_agent: Option<String>,
    pub referer: Option<String>,
    pub cookie: Option<String>,
    pub proxy_override: Option<String>,
    pub split: u32,
    pub dl_limit: u64,
}

#[derive(Debug, Clone)]
pub enum HttpDownloadOutcome {
    Completed {
        final_path: PathBuf,
        filename: String,
        total_bytes: u64,
    },
    Paused {
        final_path: PathBuf,
        filename: String,
        total_bytes: u64,
        downloaded_bytes: u64,
    },
}

/// Build an HTTP/1.1 download client tuned for true multi-TCP parallel segmentation,
/// keep-alive reuse, Happy-Eyeballs DNS racing, and raw byte integrity.
pub fn build_http_client(
    download_cfg: &DownloadSettings,
    global_proxy: &ProxySettings,
    proxy_override: Option<&str>,
) -> CoreResult<Client> {
    let connect_timeout = Duration::from_secs(download_cfg.connect_timeout_secs);
    let mut builder = Client::builder()
        .connect_timeout(connect_timeout)
        .read_timeout(Duration::from_secs(download_cfg.socket_timeout_secs))
        // Force HTTP/1.1 so each segment worker uses its own real TCP connection & congestion
        // window instead of multiplexing onto a single HTTP/2 stream (MDM `client_with`).
        .http1_only()
        .tcp_nodelay(true)
        .tcp_keepalive(Some(Duration::from_secs(30)))
        .pool_max_idle_per_host(64)
        .pool_idle_timeout(POOL_IDLE_TIMEOUT)
        .referer(false)
        .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS))
        .dns_resolver(Arc::new(RacingDnsResolver::new(443, connect_timeout)))
        // Keep raw wire lengths intact for accurate Range offsets and Content-Length.
        .no_gzip()
        .no_brotli()
        .no_deflate();

    let effective_proxy = proxy_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            if global_proxy.apply_to_downloads {
                global_proxy.to_url()
            } else {
                None
            }
        });

    if let Some(proxy_url) = effective_proxy {
        let mut proxy = Proxy::all(&proxy_url)
            .map_err(|e| CoreError::InvalidInput(format!("invalid proxy URL: {e}")))?;
        if !global_proxy.bypass.is_empty() && proxy_override.is_none() {
            let no_proxy_str = global_proxy.bypass.join(",");
            if let Some(np) = reqwest::NoProxy::from_string(&no_proxy_str) {
                proxy = proxy.no_proxy(Some(np));
            }
        }
        builder = builder.proxy(proxy);
    } else {
        builder = builder.no_proxy();
    }

    Ok(builder.build()?)
}

fn build_request_headers(job: &HttpDownloadJob, download_cfg: &DownloadSettings) -> HeaderMap {
    let mut map = HeaderMap::new();
    let ua = job
        .user_agent
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&download_cfg.user_agent);
    if let Ok(val) = HeaderValue::from_str(ua) {
        map.insert(USER_AGENT, val);
    }
    if let Some(referer) = job.referer.as_deref().filter(|s| !s.trim().is_empty())
        && let Ok(val) = HeaderValue::from_str(referer)
    {
        map.insert(REFERER, val);
    }
    if let Some(cookie) = job.cookie.as_deref().filter(|s| !s.trim().is_empty())
        && let Ok(val) = HeaderValue::from_str(cookie)
    {
        map.insert(COOKIE, val);
    }
    for (k, v) in &job.headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            map.insert(name, val);
        }
    }
    map
}

/// Strip credentials when following redirects across hosts or downgrading HTTPS -> HTTP so
/// auth headers never leak to third-party CDN hosts (and S3/GCS don't reject stray auth headers).
fn scope_headers_for_redirect(headers: &HeaderMap, from_url: &str, to_url: &str) -> HeaderMap {
    let mut out = headers.clone();
    let (Ok(from), Ok(to)) = (Url::parse(from_url), Url::parse(to_url)) else {
        return out;
    };
    let same_host = from.host_str() == to.host_str()
        && from.port_or_known_default() == to.port_or_known_default();
    let downgrade = from.scheme() == "https" && to.scheme() != "https";
    if !same_host || downgrade {
        out.remove(COOKIE);
        out.remove(AUTHORIZATION);
        out.remove(PROXY_AUTHORIZATION);
    }
    out
}

pub async fn probe_http(
    client: &Client,
    job: &HttpDownloadJob,
    download_cfg: &DownloadSettings,
) -> CoreResult<HttpProbeResult> {
    let headers = build_request_headers(job, download_cfg);

    let head_resp = client.head(&job.url).headers(headers.clone()).send().await;
    let mut final_url = job.url.clone();
    let mut total_bytes = 0u64;
    let mut accept_ranges = false;
    let mut etag = None;
    let mut last_modified = None;
    let mut content_disp_name = None;

    if let Ok(resp) = head_resp
        && resp.status().is_success()
    {
        final_url = resp.url().to_string();
        if let Some(len) = parse_content_length(resp.headers()) {
            total_bytes = len;
        }
        accept_ranges = header_accepts_bytes(resp.headers());
        etag = header_string(resp.headers(), &ETAG);
        last_modified = header_string(resp.headers(), &LAST_MODIFIED);
        content_disp_name = parse_content_disposition_filename(resp.headers());
    }

    if total_bytes == 0 || !accept_ranges {
        let mut range_headers = headers;
        range_headers.insert(RANGE, HeaderValue::from_static("bytes=0-0"));
        let resp = client
            .get(&final_url)
            .headers(range_headers)
            .send()
            .await
            .map_err(classify_reqwest_error)?;

        let status = resp.status();
        if status == StatusCode::PARTIAL_CONTENT {
            final_url = resp.url().to_string();
            accept_ranges = true;
            if let Some((_, _, Some(total))) = parse_content_range(resp.headers()) {
                total_bytes = total;
            }
            if etag.is_none() {
                etag = header_string(resp.headers(), &ETAG);
            }
            if last_modified.is_none() {
                last_modified = header_string(resp.headers(), &LAST_MODIFIED);
            }
            if content_disp_name.is_none() {
                content_disp_name = parse_content_disposition_filename(resp.headers());
            }
        } else if status.is_success() {
            final_url = resp.url().to_string();
            if total_bytes == 0
                && let Some(len) = parse_content_length(resp.headers())
            {
                total_bytes = len;
            }
            if etag.is_none() {
                etag = header_string(resp.headers(), &ETAG);
            }
            if content_disp_name.is_none() {
                content_disp_name = parse_content_disposition_filename(resp.headers());
            }
        } else {
            return Err(classify_http_status(status));
        }
    }

    let raw_name = job
        .desired_filename
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or(content_disp_name)
        .or_else(|| filename_from_url(&final_url))
        .unwrap_or_else(|| "download".to_string());

    let suggested_filename = sanitize_filename(&raw_name);

    Ok(HttpProbeResult {
        final_url,
        total_bytes,
        accept_ranges,
        etag,
        last_modified,
        suggested_filename,
    })
}

/// Execute a single HTTP download job to completion, pause, or failure.
#[allow(clippy::too_many_arguments)]
pub async fn run_http_download(
    job: HttpDownloadJob,
    download_cfg: DownloadSettings,
    global_proxy: ProxySettings,
    shared_client: Option<Client>,
    host_limits: Arc<HostLimits>,
    global_limiter: Arc<BandwidthLimiter>,
    tracker: Arc<HttpProgressTracker>,
    cancel: CancellationToken,
    on_filename_resolved: impl FnOnce(String, PathBuf, u64) + Send,
) -> CoreResult<HttpDownloadOutcome> {
    let mut on_filename_resolved = Some(on_filename_resolved);
    tokio::fs::create_dir_all(&job.save_dir).await?;
    let has_proxy_override = job
        .proxy_override
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let client = match (shared_client, has_proxy_override) {
        (Some(c), false) => c,
        _ => build_http_client(&download_cfg, &global_proxy, job.proxy_override.as_deref())?,
    };

    let task_limiter = if job.dl_limit > 0 {
        Some(Arc::new(BandwidthLimiter::new(job.dl_limit)))
    } else {
        None
    };

    let origin_headers = build_request_headers(&job, &download_cfg);

    // Fast path: resume directly from valid `.baixar.partstate.json` without an extra probe RTT.
    if let Some(existing_final) = job.existing_final_path.clone() {
        let staging_path = incomplete_path(&existing_final);
        let state_path = part_state_path(&existing_final);
        if let Some(resumed_state) = load_part_state_for_resume(&state_path, &staging_path).await {
            let filename = existing_final
                .file_name()
                .and_then(|s| s.to_str())
                .map(ToOwned::to_owned)
                .or_else(|| job.desired_filename.clone())
                .unwrap_or_else(|| "download".to_string());
            let total_bytes = resumed_state.total_bytes;
            let saved_segs = resumed_state.to_saved_segments();
            let (_, dynamic_min_split) = compute_split_sizes(download_cfg.min_split_size);
            if let Ok(planner) = Planner::resume(total_bytes, dynamic_min_split, &saved_segs) {
                tracker.total_bytes.store(total_bytes, Ordering::Relaxed);
                tracker
                    .downloaded_bytes
                    .store(planner.downloaded(), Ordering::Relaxed);
                if let Some(cb) = on_filename_resolved.take() {
                    cb(filename.clone(), existing_final.clone(), total_bytes);
                }

                let final_host = Url::parse(&resumed_state.url)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned));
                let validators = Validators::from_saved(
                    resumed_state.etag.clone(),
                    resumed_state.etag_host.clone(),
                    resumed_state.last_modified.clone(),
                    final_host.as_deref(),
                );
                let worker_headers =
                    scope_headers_for_redirect(&origin_headers, &job.url, &resumed_state.url);

                match run_segmented_coordinated(
                    &client,
                    &job.url,
                    &origin_headers,
                    resumed_state.url,
                    worker_headers,
                    total_bytes,
                    validators,
                    planner,
                    None,
                    RANGES_YES,
                    PREEMPT_MIN,
                    true,
                    None,
                    &staging_path,
                    &state_path,
                    &existing_final,
                    &filename,
                    &download_cfg,
                    job.split,
                    host_limits.clone(),
                    global_limiter.clone(),
                    task_limiter.clone(),
                    tracker.clone(),
                    cancel.clone(),
                )
                .await
                {
                    Ok(outcome) => return Ok(outcome),
                    Err(SegmentedRunError::FileChanged) => {
                        warn!(
                            url = %job.url,
                            "remote file changed during resume; restarting fresh download"
                        );
                        let _ = tokio::fs::remove_file(&state_path).await;
                        let _ = tokio::fs::remove_file(&staging_path).await;
                    }
                    Err(SegmentedRunError::Core(err)) => return Err(err),
                }
            }
        }
    }

    // Fresh download: single plain GET — connection 0 immediately streams from byte 0!
    let (resp, ttfb) = match open_initial_get(
        &client,
        &job.url,
        &origin_headers,
        &download_cfg,
        &host_limits,
        &tracker,
        &cancel,
    )
    .await
    {
        Ok(pair) => pair,
        Err(WorkerErr::Cancelled) => {
            let fallback_name = job
                .desired_filename
                .clone()
                .or_else(|| filename_from_url(&job.url))
                .unwrap_or_else(|| "download".to_string());
            let final_path = job
                .existing_final_path
                .clone()
                .unwrap_or_else(|| job.save_dir.join(sanitize_filename(&fallback_name)));
            return Ok(HttpDownloadOutcome::Paused {
                filename: fallback_name,
                final_path,
                total_bytes: tracker.total_bytes.load(Ordering::Relaxed),
                downloaded_bytes: tracker.downloaded_bytes.load(Ordering::Relaxed),
            });
        }
        Err(other) => return Err(other.into_core_error()),
    };

    let probe_answered = Instant::now();
    let final_url = resp.url().to_string();
    let status = resp.status();
    let resp_headers = resp.headers().clone();

    let (total_bytes, initial_ranges) = match status {
        StatusCode::OK => {
            let len = parse_content_length(&resp_headers);
            let ranges = if header_rejects_ranges(&resp_headers) {
                RANGES_NO
            } else {
                RANGES_UNKNOWN
            };
            (len, ranges)
        }
        StatusCode::PARTIAL_CONTENT => match parse_content_range(&resp_headers) {
            Some((0, _, total)) => (total, RANGES_YES),
            _ => {
                return Err(CoreError::Download {
                    code: DownloadErrorCode::DlNetworkError,
                    message: "unexpected partial response on initial GET".to_string(),
                });
            }
        },
        other => return Err(classify_http_status(other)),
    };

    let content_disp_name = parse_content_disposition_filename(&resp_headers);
    let raw_name = job
        .desired_filename
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or(content_disp_name)
        .or_else(|| filename_from_url(&final_url))
        .unwrap_or_else(|| "download".to_string());
    let suggested_filename = sanitize_filename(&raw_name);

    let (filename, final_path) = if let Some(existing) = job.existing_final_path.clone() {
        let name = existing
            .file_name()
            .and_then(|s| s.to_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| suggested_filename.clone());
        (name, existing)
    } else {
        let unique = pick_unique_filename(&job.save_dir, &suggested_filename);
        let path = job.save_dir.join(&unique);
        (unique, path)
    };

    let known_total = total_bytes.unwrap_or(0);
    tracker.total_bytes.store(known_total, Ordering::Relaxed);
    if let Some(cb) = on_filename_resolved.take() {
        cb(filename.clone(), final_path.clone(), known_total);
    }

    let staging_path = incomplete_path(&final_path);
    let state_path = part_state_path(&final_path);

    // Handle zero-byte files immediately without spawning workers.
    if total_bytes == Some(0) {
        drop(resp);
        tokio::fs::File::create(&staging_path).await?;
        finalize_atomic_rename(&staging_path, &final_path, &state_path).await?;
        return Ok(HttpDownloadOutcome::Completed {
            final_path,
            filename,
            total_bytes: 0,
        });
    }

    let worker_headers = scope_headers_for_redirect(&origin_headers, &job.url, &final_url);

    // Known length & ranges not explicitly rejected: run dynamic work-stealing coordinator
    // with connection 0 streaming the already-open response body!
    if let Some(size) = total_bytes
        && initial_ranges != RANGES_NO
    {
        let final_host = Url::parse(&final_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned));
        let validators = Validators::from_headers(&resp_headers, final_host.as_deref());
        let (_, dynamic_min_split) = compute_split_sizes(download_cfg.min_split_size);
        let planner = Planner::new(size, dynamic_min_split);
        let preempt_after = (ttfb * PREEMPT_TTFB_MULT).max(PREEMPT_MIN);

        match run_segmented_coordinated(
            &client,
            &job.url,
            &origin_headers,
            final_url,
            worker_headers,
            size,
            validators,
            planner,
            Some(resp),
            initial_ranges,
            preempt_after,
            false,
            Some(probe_answered),
            &staging_path,
            &state_path,
            &final_path,
            &filename,
            &download_cfg,
            job.split,
            host_limits,
            global_limiter,
            task_limiter,
            tracker,
            cancel,
        )
        .await
        {
            Ok(outcome) => return Ok(outcome),
            Err(SegmentedRunError::FileChanged) => {
                return Err(CoreError::Download {
                    code: DownloadErrorCode::DlNetworkError,
                    message: "remote file changed while downloading".to_string(),
                });
            }
            Err(SegmentedRunError::Core(err)) => return Err(err),
        }
    }

    // Unknown Content-Length or server explicitly sent `Accept-Ranges: none`:
    // stream the already-open response directly with overlapped pipelined disk I/O.
    run_single_stream_download(
        &client,
        &final_url,
        Some(resp),
        &staging_path,
        &state_path,
        &final_path,
        &filename,
        &worker_headers,
        &download_cfg,
        global_limiter,
        task_limiter,
        tracker,
        cancel,
    )
    .await
}

enum SegmentedRunError {
    FileChanged,
    Core(CoreError),
}

impl From<CoreError> for SegmentedRunError {
    fn from(err: CoreError) -> Self {
        Self::Core(err)
    }
}

impl From<io::Error> for SegmentedRunError {
    fn from(err: io::Error) -> Self {
        Self::Core(CoreError::Io(err))
    }
}

#[derive(Debug)]
enum WorkerErr {
    Cancelled,
    NoRanges,
    SlowConnection,
    FileChanged,
    Throttled {
        status: StatusCode,
        retry_after: Option<Duration>,
    },
    LinkDead {
        status: StatusCode,
        err: CoreError,
    },
    Fatal(CoreError),
    Transient {
        err: CoreError,
        is_connect: bool,
        is_timeout: bool,
    },
}

impl WorkerErr {
    fn is_fatal(&self) -> bool {
        matches!(self, Self::Cancelled | Self::FileChanged | Self::Fatal(_))
    }

    fn is_refusal(&self) -> bool {
        matches!(
            self,
            Self::Throttled { .. }
                | Self::LinkDead {
                    status: StatusCode::FORBIDDEN,
                    ..
                }
                | Self::Transient {
                    is_connect: true,
                    ..
                }
        )
    }

    fn is_silent(&self) -> bool {
        matches!(
            self,
            Self::Transient {
                is_timeout: true,
                ..
            }
        )
    }

    fn into_core_error(self) -> CoreError {
        match self {
            Self::Cancelled => CoreError::Download {
                code: DownloadErrorCode::DlUnknown,
                message: "cancelled".to_string(),
            },
            Self::NoRanges => CoreError::Download {
                code: DownloadErrorCode::DlNetworkError,
                message: "server does not support ranges".to_string(),
            },
            Self::SlowConnection => CoreError::Download {
                code: DownloadErrorCode::DlTimeout,
                message: "connection stalled".to_string(),
            },
            Self::FileChanged => CoreError::Download {
                code: DownloadErrorCode::DlNetworkError,
                message: "remote file changed while downloading".to_string(),
            },
            Self::Throttled { status, .. } => classify_http_status(status),
            Self::LinkDead { err, .. } | Self::Fatal(err) | Self::Transient { err, .. } => err,
        }
    }
}

struct Target {
    url: String,
    headers: HeaderMap,
    generation: u64,
}

#[derive(Default)]
struct Refreshes {
    failed_at: Option<Instant>,
    switched_at: Option<Instant>,
}

#[derive(Default)]
struct LinkMeter {
    since: Option<(Instant, u64)>,
    best: u64,
}

struct Synced {
    at: Instant,
    bytes: u64,
    took: Duration,
    covered: u64,
}

impl Synced {
    fn new(initial_bytes: u64) -> Self {
        Self {
            at: Instant::now(),
            bytes: initial_bytes,
            took: Duration::ZERO,
            covered: 0,
        }
    }

    fn due(&self, bytes: u64, size: u64, elapsed: Duration, room: u64) -> bool {
        let new = bytes.saturating_sub(self.bytes);
        if new == 0 {
            return false;
        }
        let threshold = (size / 16).clamp(SYNC_BYTES_MIN, SYNC_BYTES_MAX);
        (new >= threshold || elapsed >= SYNC_EVERY) && self.fits(new, elapsed, room)
    }

    fn fits(&self, new: u64, elapsed: Duration, room: u64) -> bool {
        if room == 0 {
            return false;
        }
        let lasts = room as f64 * elapsed.as_secs_f64() / new.max(1) as f64;
        self.expected(new).as_secs_f64() <= lasts * 0.75
    }

    fn expected(&self, new: u64) -> Duration {
        if self.took.is_zero() || self.covered == 0 {
            return self.took + Duration::from_secs_f64(new as f64 / FIRST_SYNC_RATE as f64);
        }
        self.took.mul_f64(new as f64 / self.covered as f64)
    }
}

struct SegmentedCtx {
    client: Client,
    origin_url: String,
    origin_headers: HeaderMap,
    target: Mutex<Target>,
    validators: Mutex<Validators>,
    refresh_lock: tokio::sync::Mutex<Refreshes>,
    total_bytes: u64,
    file: Arc<File>,
    planner: Mutex<Planner>,
    ranges: AtomicU8,
    answer_time_unknown: AtomicBool,
    probe_answered: Option<Instant>,
    max_conns: u32,
    max_tries: u32,
    retry_wait: Duration,
    host_limits: Arc<HostLimits>,
    global_limiter: Arc<BandwidthLimiter>,
    task_limiter: Option<Arc<BandwidthLimiter>>,
    tracker: Arc<HttpProgressTracker>,
    cancel: CancellationToken,
    /// Best sustained single-connection speed (bytes/s).
    best_speed: AtomicU64,
    /// Total bytes received across all workers during this run (for `LinkMeter`).
    received: AtomicU64,
    link: Mutex<LinkMeter>,
    /// Last timestamp a worker stood still waiting on disk for >= `DISK_HELD_THRESHOLD`.
    disk_held: Mutex<Option<Instant>>,
    /// True while a checkpoint `sync_data` is running.
    flushing: AtomicBool,
    /// Bytes claimed and currently buffered in `SegmentWriter`s awaiting disk completion.
    held: AtomicU64,
}

impl SegmentedCtx {
    fn target(&self) -> Target {
        let t = self.target.lock();
        Target {
            url: t.url.clone(),
            headers: t.headers.clone(),
            generation: t.generation,
        }
    }

    fn answered_in(&self, took: Duration) {
        if self.answer_time_unknown.swap(false, Ordering::SeqCst) {
            let wait = (took * PREEMPT_TTFB_MULT).max(PREEMPT_MIN);
            self.planner.lock().set_preempt_after(wait);
        }
    }

    fn sync_tracker_progress(&self) {
        let total = self.planner.lock().downloaded_including_reserved();
        self.tracker
            .downloaded_bytes
            .store(total, Ordering::Relaxed);
    }

    /// Re-query `origin_url` when a redirected signed CDN URL expires mid-download.
    async fn refresh_target(&self, failed_generation: u64) -> bool {
        let current_url = self.target.lock().url.clone();
        if current_url == self.origin_url {
            return false;
        }
        let mut refreshes = self.refresh_lock.lock().await;
        if self.target.lock().generation != failed_generation {
            return true;
        }
        if refreshes
            .failed_at
            .is_some_and(|t| t.elapsed() < REFRESH_COOLDOWN)
        {
            return false;
        }
        if refreshes
            .switched_at
            .is_some_and(|t| t.elapsed() < Duration::from_secs(10))
        {
            return false;
        }

        let mut req_headers = self.origin_headers.clone();
        req_headers.insert(RANGE, HeaderValue::from_static("bytes=0-0"));
        let resp = tokio::select! {
            _ = self.cancel.cancelled() => return false,
            res = self.client.get(&self.origin_url).headers(req_headers).send() => res,
        };

        let Ok(resp) = resp else {
            refreshes.failed_at = Some(Instant::now());
            return false;
        };
        let status = resp.status();
        if !status.is_success() {
            refreshes.failed_at = Some(Instant::now());
            return false;
        }

        let new_url = resp.url().to_string();
        let new_total = if status == StatusCode::PARTIAL_CONTENT {
            parse_content_range(resp.headers()).and_then(|(_, _, t)| t)
        } else {
            parse_content_length(resp.headers())
        };
        if let Some(t) = new_total
            && t != self.total_bytes
        {
            refreshes.failed_at = Some(Instant::now());
            return false;
        }

        let new_host = Url::parse(&new_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned));
        let new_validators = Validators::from_headers(resp.headers(), new_host.as_deref());
        {
            let existing = self.validators.lock();
            if existing.contradicts(&new_validators) {
                refreshes.failed_at = Some(Instant::now());
                return false;
            }
        }

        let new_headers =
            scope_headers_for_redirect(&self.origin_headers, &self.origin_url, &new_url);
        {
            let mut t = self.target.lock();
            t.url = new_url;
            t.headers = new_headers;
            t.generation = t.generation.saturating_add(1);
        }
        refreshes.switched_at = Some(Instant::now());
        debug!(origin = %self.origin_url, "refreshed expired redirected download URL");
        true
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_segmented_coordinated(
    client: &Client,
    origin_url: &str,
    origin_headers: &HeaderMap,
    final_url: String,
    worker_headers: HeaderMap,
    total_bytes: u64,
    validators: Validators,
    mut planner: Planner,
    first_resp: Option<Response>,
    initial_ranges: u8,
    preempt_after: Duration,
    answer_time_unknown: bool,
    probe_answered: Option<Instant>,
    staging_path: &Path,
    state_path: &Path,
    final_path: &Path,
    filename: &str,
    download_cfg: &DownloadSettings,
    requested_split: u32,
    host_limits: Arc<HostLimits>,
    global_limiter: Arc<BandwidthLimiter>,
    task_limiter: Option<Arc<BandwidthLimiter>>,
    tracker: Arc<HttpProgressTracker>,
    cancel: CancellationToken,
) -> Result<HttpDownloadOutcome, SegmentedRunError> {
    let (initial_piece, _) = compute_split_sizes(download_cfg.min_split_size);
    let host = Url::parse(&final_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default();
    let wanted = requested_split.clamp(1, 32);
    let learned = host_limits.cap(&host);
    let by_size = u32::try_from(total_bytes.div_ceil(initial_piece)).unwrap_or(u32::MAX);
    let max_conns = learned
        .map_or(wanted, |c| c.min(wanted))
        .min(by_size.max(1))
        .max(1);

    // Open single shared file handle (read+write) for lockless positional I/O & overlap checks.
    let staging_owned = staging_path.to_path_buf();
    let file = tokio::task::spawn_blocking(move || -> io::Result<File> {
        let f = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&staging_owned)?;
        if f.metadata()?.len() != total_bytes {
            f.set_len(total_bytes)?;
        }
        Ok(f)
    })
    .await
    .map_err(|e| CoreError::Download {
        code: DownloadErrorCode::DlFileWriteError,
        message: format!("disk init task panicked: {e}"),
    })??;
    let file = Arc::new(file);

    planner.set_preempt_after(preempt_after);
    planner.set_stall_after(STALL_AFTER);

    if first_resp.is_some() {
        // Reserve byte 0 onward for connection 0 before spreading remaining shares.
        let _ = planner.assign(0, None);
    }
    planner.spread(max_conns, initial_piece);

    let initial_downloaded = planner.downloaded();
    tracker
        .downloaded_bytes
        .store(initial_downloaded, Ordering::Relaxed);

    // Persist initial part state immediately (no bytes to sync yet if fresh).
    let initial_saved = PartStateFile::from_saved(
        final_url.clone(),
        (final_url != origin_url).then(|| origin_url.to_string()),
        total_bytes,
        &validators,
        &planner.save(),
    );
    write_part_state_async(state_path, &initial_saved).await?;

    let worker_cancel = cancel.child_token();
    let ctx = Arc::new(SegmentedCtx {
        client: client.clone(),
        origin_url: origin_url.to_string(),
        origin_headers: origin_headers.clone(),
        target: Mutex::new(Target {
            url: final_url,
            headers: worker_headers,
            generation: 0,
        }),
        validators: Mutex::new(validators),
        refresh_lock: tokio::sync::Mutex::new(Refreshes::default()),
        total_bytes,
        file: file.clone(),
        planner: Mutex::new(planner),
        ranges: AtomicU8::new(initial_ranges),
        answer_time_unknown: AtomicBool::new(answer_time_unknown),
        probe_answered,
        max_conns,
        max_tries: download_cfg.max_tries.max(1),
        retry_wait: Duration::from_secs(download_cfg.retry_wait_secs.max(1)),
        host_limits,
        global_limiter,
        task_limiter,
        tracker: tracker.clone(),
        cancel: worker_cancel.clone(),
        best_speed: AtomicU64::new(0),
        received: AtomicU64::new(0),
        link: Mutex::new(LinkMeter::default()),
        disk_held: Mutex::new(None),
        flushing: AtomicBool::new(false),
        held: AtomicU64::new(0),
    });

    // Adaptive crash-safe checkpoint task: flushes file data before writing state only when
    // memory headroom covers the expected flush duration (never stalls high-speed downloads).
    let checkpoint_cancel = cancel.child_token();
    let checkpoint_task = {
        let ctx = ctx.clone();
        let state_path = state_path.to_path_buf();
        let token = checkpoint_cancel.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(CHECKPOINT_TICK);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval.tick().await;
            let mut synced = Synced::new(initial_downloaded);
            loop {
                tokio::select! {
                    _ = token.cancelled() => break,
                    _ = interval.tick() => {
                        let _ = maybe_checkpoint_state(&ctx, &state_path, &mut synced, false).await;
                    }
                }
            }
        })
    };

    // Supervise dynamic work-stealing workers.
    let mut join_set = JoinSet::new();
    let mut next_worker_id: WorkerId = 0;

    if let Some(body) = first_resp {
        let ctx_w = ctx.clone();
        join_set.spawn(async move { segment_worker(ctx_w, 0, Some(body)).await });
        next_worker_id = 1;
    }

    while next_worker_id < max_conns {
        let id = next_worker_id;
        next_worker_id += 1;
        let ctx_w = ctx.clone();
        join_set.spawn(async move { segment_worker(ctx_w, id, None).await });
    }

    let mut last_err: Option<WorkerErr> = None;
    let mut fatal_err: Option<WorkerErr> = None;

    while let Some(res) = join_set.join_next().await {
        match res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                if err.is_fatal() {
                    if !matches!(err, WorkerErr::Cancelled) {
                        fatal_err = Some(err);
                    }
                    worker_cancel.cancel();
                    break;
                }
                let (active, complete) = {
                    let p = ctx.planner.lock();
                    (p.active_workers(), p.is_complete())
                };
                if active == 0 && !complete {
                    fatal_err = Some(err);
                    worker_cancel.cancel();
                    break;
                }
                last_err = Some(err);
            }
            Err(join_err) => {
                fatal_err = Some(WorkerErr::Fatal(CoreError::Download {
                    code: DownloadErrorCode::DlUnknown,
                    message: format!("worker panicked: {join_err}"),
                }));
                worker_cancel.cancel();
                break;
            }
        }

        if ctx.planner.lock().is_complete() {
            worker_cancel.cancel();
            break;
        }

        if join_set.is_empty() {
            if let Some(err) = last_err.take() {
                fatal_err = Some(err);
                break;
            }
            // All workers retired while work remains: spawn one worker to finish.
            let id = next_worker_id;
            next_worker_id += 1;
            let ctx_w = ctx.clone();
            join_set.spawn(async move { segment_worker(ctx_w, id, None).await });
        }
    }

    // Drain all workers gracefully so every in-flight blocking disk write finishes cleanly
    // before flushing or renaming (prevents Windows/macOS busy-handle errors).
    worker_cancel.cancel();
    while join_set.join_next().await.is_some() {}

    checkpoint_cancel.cancel();
    let _ = checkpoint_task.await;
    tracker.active_connections.store(0, Ordering::Relaxed);

    let (is_complete, committed_bytes, final_saved_state) = {
        let p = ctx.planner.lock();
        let t = ctx.target.lock();
        let v = ctx.validators.lock();
        let state = PartStateFile::from_saved(
            t.url.clone(),
            (t.url != ctx.origin_url).then(|| ctx.origin_url.clone()),
            total_bytes,
            &v,
            &p.save(),
        );
        (p.is_complete(), p.downloaded(), state)
    };
    tracker
        .downloaded_bytes
        .store(committed_bytes, Ordering::Relaxed);

    if cancel.is_cancelled() {
        let _ = flush_and_write_state(&file, state_path, &final_saved_state).await;
        return Ok(HttpDownloadOutcome::Paused {
            final_path: final_path.to_path_buf(),
            filename: filename.to_string(),
            total_bytes,
            downloaded_bytes: committed_bytes,
        });
    }

    if let Some(err) = fatal_err {
        if matches!(err, WorkerErr::FileChanged) {
            return Err(SegmentedRunError::FileChanged);
        }
        let _ = flush_and_write_state(&file, state_path, &final_saved_state).await;
        return Err(SegmentedRunError::Core(err.into_core_error()));
    }

    if !is_complete {
        let _ = flush_and_write_state(&file, state_path, &final_saved_state).await;
        return Err(SegmentedRunError::Core(
            last_err
                .map(WorkerErr::into_core_error)
                .unwrap_or_else(|| CoreError::Download {
                    code: DownloadErrorCode::DlNetworkError,
                    message: "download ended incomplete".to_string(),
                }),
        ));
    }

    // Flush file data and close every `Arc<File>` handle before atomic rename!
    let sync_file = file.clone();
    drop(ctx);
    drop(file);
    tokio::task::spawn_blocking(move || {
        let res = flush_file_data(&sync_file);
        drop(sync_file);
        res
    })
    .await
    .map_err(|e| CoreError::Download {
        code: DownloadErrorCode::DlFileWriteError,
        message: format!("disk sync task panicked: {e}"),
    })?
    .map_err(classify_io_error)?;

    finalize_atomic_rename(staging_path, final_path, state_path).await?;

    Ok(HttpDownloadOutcome::Completed {
        final_path: final_path.to_path_buf(),
        filename: filename.to_string(),
        total_bytes,
    })
}

/// Open the initial plain `GET` for a fresh download with smart transient retry handling.
async fn open_initial_get(
    client: &Client,
    url: &str,
    headers: &HeaderMap,
    download_cfg: &DownloadSettings,
    host_limits: &HostLimits,
    tracker: &HttpProgressTracker,
    cancel: &CancellationToken,
) -> Result<(Response, Duration), WorkerErr> {
    let server = Url::parse(url).map(|u| server_key(&u)).unwrap_or_default();
    let max_tries = download_cfg.max_tries.max(1);
    let retry_base = Duration::from_secs(download_cfg.retry_wait_secs.max(1));
    let mut failures = 0u32;
    let mut silences = 0u32;
    let mut busy = BusyState::default();

    loop {
        if cancel.is_cancelled() {
            return Err(WorkerErr::Cancelled);
        }

        let started = Instant::now();
        tracker.active_connections.fetch_add(1, Ordering::Relaxed);
        let send_res = tokio::select! {
            _ = cancel.cancelled() => {
                tracker.active_connections.fetch_sub(1, Ordering::Relaxed);
                return Err(WorkerErr::Cancelled);
            }
            r = client.get(url).headers(headers.clone()).send() => r,
        };
        tracker.active_connections.fetch_sub(1, Ordering::Relaxed);
        let ttfb = started.elapsed();

        let err = match send_res {
            Ok(resp) => {
                let status = resp.status();
                if status == StatusCode::OK || status == StatusCode::PARTIAL_CONTENT {
                    return Ok((resp, ttfb));
                }
                classify_status_worker_err(status, resp.headers())
            }
            Err(e) => classify_reqwest_worker_err(e),
        };

        if err.is_fatal() || matches!(err, WorkerErr::LinkDead { .. }) {
            return Err(err);
        }

        if let WorkerErr::Throttled { retry_after, .. } = err {
            let Some(wait) = busy.next(retry_base, host_limits, &server, retry_after) else {
                return Err(err);
            };
            busy_wait(retry_base, cancel, host_limits, &server, wait).await?;
            continue;
        }

        if err.is_silent() {
            silences += 1;
            if silences >= FIRST_SILENCES_LIMIT {
                return Err(err);
            }
        }

        failures += 1;
        if failures >= max_tries {
            return Err(err);
        }
        if let Some(delay) = retry_backoff(retry_base, failures, &err) {
            cancellable_sleep(cancel, delay).await?;
        }
    }
}

struct ActiveConnGuard<'a>(&'a AtomicU32);

impl<'a> ActiveConnGuard<'a> {
    fn new(counter: &'a AtomicU32) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(counter)
    }
}

impl Drop for ActiveConnGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// One dynamic work-stealing HTTP connection worker.
async fn segment_worker(
    ctx: Arc<SegmentedCtx>,
    id: WorkerId,
    mut first: Option<Response>,
) -> Result<(), WorkerErr> {
    let mut after: Option<u64> = None;
    let mut failures = 0u32;
    let mut busy = BusyState::default();
    let mut received_at_last_failure = 0u64;
    let mut worker_received = 0u64;

    loop {
        if ctx.cancel.is_cancelled() {
            return Err(WorkerErr::Cancelled);
        }

        let assignment = if first.is_some() {
            // Connection 0 already has its segment reserved at byte 0.
            let room = ctx.planner.lock().room(id, 0);
            match room {
                Some(len) if len > 0 => crate::planner::Assignment {
                    from: 0,
                    to: len,
                    written: 0,
                    preempted: None,
                },
                _ => {
                    first = None;
                    continue;
                }
            }
        } else {
            let stalls = minds_slowness(&ctx);
            let (assigned, complete) = {
                let mut p = ctx.planner.lock();
                let a = p
                    .assign(id, after.take())
                    .or_else(|| stalls.then(|| p.take_stalled(id)).flatten());
                (a, p.is_complete())
            };
            match (assigned, complete) {
                (Some(a), _) => a,
                (None, true) => return Ok(()),
                (None, false) => {
                    // Stay ready with no socket open so we can take over if a remaining worker
                    // stalls or fails on the final stretch.
                    cancellable_sleep(&ctx.cancel, IDLE_LOOK).await?;
                    continue;
                }
            }
        };

        // If the server ignores Range requests, only connection 0 (streaming plain GET) continues.
        if first.is_none() && ctx.ranges.load(Ordering::SeqCst) == RANGES_NO {
            ctx.planner.lock().release(id);
            return if ctx.planner.lock().holds(0) {
                Ok(())
            } else {
                Err(WorkerErr::NoRanges)
            };
        }

        let whole = first.is_some();
        let target = ctx.target();
        let server = Url::parse(&target.url)
            .map(|u| server_key(&u))
            .unwrap_or_default();
        let host = Url::parse(&target.url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_default();

        let overlap = if whole {
            0
        } else {
            assignment.written.min(VERIFY_OVERLAP_BYTES)
        };

        let _conn_guard = ActiveConnGuard::new(&ctx.tracker.active_connections);

        let result = match first.take() {
            Some(resp) => {
                let _ours = ctx.host_limits.open_connection(&server);
                receive_segment(
                    &ctx,
                    id,
                    resp,
                    assignment.from,
                    assignment.to,
                    0,
                    true,
                    &mut worker_received,
                )
                .await
            }
            None => {
                match request_range(&ctx, &target, assignment.from - overlap, assignment.to).await {
                    Ok(resp) => {
                        let _ours = ctx.host_limits.open_connection(&server);
                        receive_segment(
                            &ctx,
                            id,
                            resp,
                            assignment.from,
                            assignment.to,
                            overlap,
                            false,
                            &mut worker_received,
                        )
                        .await
                    }
                    Err(e) => Err(e),
                }
            }
        };
        drop(_conn_guard);

        match result {
            Ok(Some(end)) => {
                failures = 0;
                busy.reset();
                after = Some(end);
            }
            Ok(None) => {
                // Preempted by a faster neighbor: release and immediately ask for new work.
                busy.reset();
                ctx.planner.lock().release(id);
            }
            Err(WorkerErr::NoRanges) => {
                ctx.planner.lock().release(id);
                let handed_back = {
                    let mut p = ctx.planner.lock();
                    p.make_single(0) || p.holds(0)
                };
                return if handed_back {
                    Ok(())
                } else {
                    Err(WorkerErr::NoRanges)
                };
            }
            Err(err) => {
                ctx.planner.lock().release(id);
                ctx.sync_tracker_progress();

                if err.is_fatal() {
                    return Err(err);
                }

                // Slow or stalled connection shed: reconnect immediately without burning retries.
                if matches!(err, WorkerErr::SlowConnection) {
                    debug!(
                        worker = id,
                        "shed slow/stalled HTTP connection; reconnecting"
                    );
                    continue;
                }

                let (working, receiving) = {
                    let p = ctx.planner.lock();
                    (p.active_workers(), p.receiving_workers())
                };
                let others = working > 0;

                // Adaptive host concurrency cap learning (MDM `hosts.rs`).
                if err.is_refusal() && others && !host.is_empty() {
                    let ours = (receiving as u32).max(ctx.host_limits.own_open(&server));
                    if let Some(cap) = ctx.host_limits.refused(&host, ours)
                        && working as u32 >= cap
                    {
                        debug!(
                            worker = id,
                            host = %host,
                            cap,
                            "retiring extra HTTP worker at learned host concurrency cap"
                        );
                        return Ok(());
                    }
                }

                if matches!(err, WorkerErr::LinkDead { .. }) {
                    // Attempt expired redirected URL refresh once across all workers.
                    if ctx.refresh_target(target.generation).await {
                        continue;
                    }
                    // If other workers are succeeding, a 403/4xx on an extra connection is a
                    // per-client concurrency restriction: retire gracefully without killing them.
                    return if others { Ok(()) } else { Err(err) };
                }

                // Reset retry counter if this worker made forward progress since its last failure.
                if worker_received > received_at_last_failure {
                    failures = 0;
                    busy.reset();
                }
                received_at_last_failure = worker_received;

                if let WorkerErr::Throttled { retry_after, .. } = err {
                    let Some(wait) =
                        busy.next(ctx.retry_wait, &ctx.host_limits, &server, retry_after)
                    else {
                        return if others { Ok(()) } else { Err(err) };
                    };
                    busy_wait(ctx.retry_wait, &ctx.cancel, &ctx.host_limits, &server, wait).await?;
                    continue;
                }

                failures += 1;
                if failures >= ctx.max_tries {
                    return if others { Ok(()) } else { Err(err) };
                }

                if let Some(delay) = retry_backoff(ctx.retry_wait, failures, &err) {
                    debug!(
                        worker = id,
                        attempt = failures,
                        ?delay,
                        "retrying HTTP segment after transient error"
                    );
                    cancellable_sleep(&ctx.cancel, delay).await?;
                }
            }
        }
    }
}

/// Issue a ranged `GET` for `[from, to)` with `If-Range` validation and strict `Content-Range` checks.
async fn request_range(
    ctx: &SegmentedCtx,
    target: &Target,
    from: u64,
    to: u64,
) -> Result<Response, WorkerErr> {
    let mut req_headers = target.headers.clone();
    let range_val = format!("bytes={from}-{}", to.saturating_sub(1));
    req_headers.insert(
        RANGE,
        HeaderValue::from_str(&range_val).expect("valid ASCII range header"),
    );

    let host = Url::parse(&target.url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned));
    let sent_if_range = {
        let v = ctx.validators.lock();
        if let Some(ir) = v.if_range(host.as_deref())
            && let Ok(hv) = HeaderValue::from_str(ir)
        {
            req_headers.insert(IF_RANGE, hv);
            true
        } else {
            false
        }
    };

    let started = Instant::now();
    let resp = tokio::select! {
        _ = ctx.cancel.cancelled() => return Err(WorkerErr::Cancelled),
        r = ctx.client.get(&target.url).headers(req_headers).send() => {
            r.map_err(classify_reqwest_worker_err)?
        }
    };
    let status = resp.status();

    match status {
        StatusCode::PARTIAL_CONTENT => {
            ctx.answered_in(started.elapsed());
            ctx.ranges.store(RANGES_YES, Ordering::SeqCst);

            let Some((got_start, _got_end, got_total)) = parse_content_range(resp.headers()) else {
                return Err(WorkerErr::Transient {
                    err: CoreError::Download {
                        code: DownloadErrorCode::DlNetworkError,
                        message: "missing or invalid Content-Range header on 206".to_string(),
                    },
                    is_connect: false,
                    is_timeout: false,
                });
            };
            if got_start != from {
                return Err(WorkerErr::Transient {
                    err: CoreError::Download {
                        code: DownloadErrorCode::DlNetworkError,
                        message: format!(
                            "unexpected Content-Range start: expected {from}, got {got_start}"
                        ),
                    },
                    is_connect: false,
                    is_timeout: false,
                });
            }
            if let Some(total) = got_total
                && total != ctx.total_bytes
            {
                return Err(WorkerErr::FileChanged);
            }

            let resp_host = resp.url().host_str();
            let resp_validators = Validators::from_headers(resp.headers(), resp_host);
            if ctx.validators.lock().contradicts(&resp_validators) {
                return Err(WorkerErr::FileChanged);
            }

            Ok(resp)
        }
        StatusCode::OK => {
            if ctx.ranges.load(Ordering::SeqCst) == RANGES_UNKNOWN {
                ctx.ranges.store(RANGES_NO, Ordering::SeqCst);
                return Err(WorkerErr::NoRanges);
            }
            // Ranges were already confirmed (e.g. during resume):
            // a 200 OK with `If-Range` usually means the remote file changed.
            let resp_len = parse_content_length(resp.headers());
            let resp_validators = Validators::from_headers(resp.headers(), resp.url().host_str());
            let same_file = resp_len == Some(ctx.total_bytes)
                && !ctx.validators.lock().contradicts(&resp_validators)
                && !sent_if_range;
            if same_file {
                // Transient CDN edge miss that ignored Range for the same file.
                Err(WorkerErr::Transient {
                    err: CoreError::Download {
                        code: DownloadErrorCode::DlNetworkError,
                        message: "server ignored Range temporarily".to_string(),
                    },
                    is_connect: false,
                    is_timeout: false,
                })
            } else {
                Err(WorkerErr::FileChanged)
            }
        }
        other => Err(classify_status_worker_err(other, resp.headers())),
    }
}

/// Stream a segment response body through the overlapped pipelined `SegmentWriter` with
/// overlap verification, bandwidth throttling, dynamic claim/commit, and slow/stall detection.
#[allow(clippy::too_many_arguments)]
async fn receive_segment(
    ctx: &SegmentedCtx,
    id: WorkerId,
    mut resp: Response,
    from: u64,
    to: u64,
    mut verify: u64,
    whole: bool,
    worker_received: &mut u64,
) -> Result<Option<u64>, WorkerErr> {
    let mut out = SegmentWriter::new(ctx, id, from);
    let mut pace = match ctx.probe_answered.filter(|_| whole) {
        Some(answered) => Pace::since(answered),
        None => Pace::new(),
    };
    let mut checked = Instant::now();
    let mut look_up = tokio::time::interval(LOOK_UP_EVERY);
    look_up.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Skip immediate t=0 tick.
    look_up.tick().await;

    let host = resp.url().host_str().unwrap_or("").to_owned();

    loop {
        let next = {
            let mut read = std::pin::pin!(resp.chunk());
            loop {
                tokio::select! {
                    _ = ctx.cancel.cancelled() => break None,
                    item = &mut read => break Some(item),
                    _ = look_up.tick() => {
                        if out.pending() > 0
                            && let Some(end) = out.step(&mut pace).await?
                        {
                            return Ok(Some(end));
                        }
                        if minds_slowness(ctx)
                            && !disk_sets_the_pace(ctx)
                            && ctx.planner.lock().stalled(id)
                        {
                            return match out.finish(&mut pace).await? {
                                Some(end) => Ok(Some(end)),
                                None => Err(WorkerErr::SlowConnection),
                            };
                        }
                    }
                }
            }
        };

        let Some(next) = next else {
            drop(resp);
            let _ = out.finish(&mut pace).await;
            return Err(WorkerErr::Cancelled);
        };

        let (ended, err, complete) = match next {
            Ok(Some(mut chunk)) => {
                // Resume overlap check: compare the re-fetched trailing bytes against disk.
                if verify > 0 {
                    let k = verify.min(chunk.len() as u64);
                    let file = ctx.file.clone();
                    let at = from - verify;
                    let disk_bytes =
                        tokio::task::spawn_blocking(move || read_at(&file, at, k as usize))
                            .await
                            .map_err(|e| {
                                WorkerErr::Fatal(CoreError::Download {
                                    code: DownloadErrorCode::DlFileWriteError,
                                    message: format!("overlap reader panicked: {e}"),
                                })
                            })?
                            .map_err(|e| WorkerErr::Fatal(classify_io_error(e)))?;
                    if disk_bytes[..] != chunk[..k as usize] {
                        let _ = out.finish(&mut pace).await;
                        return Err(WorkerErr::FileChanged);
                    }
                    verify -= k;
                    chunk = chunk.slice(k as usize..);
                    if chunk.is_empty() {
                        continue;
                    }
                }

                let want = chunk.len() as u64;
                if want == 0 {
                    continue;
                }

                // Throttle before claiming so other workers can still split this segment while we wait.
                if !ctx
                    .global_limiter
                    .acquire_cancellable(want as usize, &ctx.cancel)
                    .await
                {
                    drop(resp);
                    let _ = out.finish(&mut pace).await;
                    return Err(WorkerErr::Cancelled);
                }
                if let Some(lim) = &ctx.task_limiter
                    && !lim.acquire_cancellable(want as usize, &ctx.cancel).await
                {
                    ctx.global_limiter.refund(want as usize);
                    drop(resp);
                    let _ = out.finish(&mut pace).await;
                    return Err(WorkerErr::Cancelled);
                }

                let at = out.next();
                let keep_reading = whole && ctx.ranges.load(Ordering::SeqCst) != RANGES_YES;
                let claimed = {
                    let mut p = ctx.planner.lock();
                    match p.claim(id, at, want) {
                        Claim::Lost => None,
                        Claim::Granted(mut n) => {
                            while keep_reading && n < want && p.absorb_next(id) {
                                match p.claim(id, at + n, want - n) {
                                    Claim::Granted(m) => n += m,
                                    Claim::Lost => break,
                                }
                            }
                            let full = p.room(id, at + n) == Some(0)
                                && !(keep_reading && p.absorb_next(id));
                            Some((n, full))
                        }
                    }
                };

                let refund = |excess: u64| {
                    if excess == 0 {
                        return;
                    }
                    ctx.global_limiter.refund(excess as usize);
                    if let Some(lim) = &ctx.task_limiter {
                        lim.refund(excess as usize);
                    }
                };

                let Some((n, full)) = claimed else {
                    refund(want);
                    let _ = out.finish(&mut pace).await;
                    return Ok(None);
                };
                if n < want {
                    refund(want - n);
                }

                if pace.received == 0 && n > 0 && !host.is_empty() {
                    let receiving_now = ctx.planner.lock().receiving_workers() as u32;
                    ctx.host_limits.working(&host, receiving_now);
                }

                out.push(&chunk[..n as usize]);
                pace.received += n;
                *worker_received += n;
                ctx.received.fetch_add(n, Ordering::Relaxed);
                ctx.sync_tracker_progress();

                if checked.elapsed() >= Duration::from_millis(500) {
                    checked = Instant::now();
                    note_best(ctx, &pace);
                    if should_shed(ctx, id, &pace, out.next()) {
                        let _ = out.finish(&mut pace).await?;
                        return Err(WorkerErr::SlowConnection);
                    }
                }

                if full {
                    (false, None, None)
                } else {
                    match out.step(&mut pace).await? {
                        Some(end) => (false, None, Some(end)),
                        None => continue,
                    }
                }
            }
            Err(e) => (true, Some(classify_reqwest_worker_err(e)), None),
            Ok(None) => (true, None, None),
        };

        let complete = match complete {
            Some(end) => Some(end),
            None => out.finish(&mut pace).await?,
        };

        match complete {
            Some(end) => {
                note_best(ctx, &pace);
                // Drain final EOF byte on bounded 206 responses (or full-file probe) so hyper
                // returns the keep-alive socket cleanly to the pool for reuse on the next segment.
                if err.is_none()
                    && (!whole || out.pos >= ctx.total_bytes)
                    && out.pos >= to
                    && !ended
                {
                    let _ = tokio::select! {
                        _ = ctx.cancel.cancelled() => Ok(None),
                        r = resp.chunk() => r,
                    };
                }
                return Ok(Some(end));
            }
            None if ended => {
                return Err(err.unwrap_or_else(|| WorkerErr::Transient {
                    err: CoreError::Download {
                        code: DownloadErrorCode::DlNetworkError,
                        message: "unexpected EOF before segment end".to_string(),
                    },
                    is_connect: false,
                    is_timeout: false,
                }));
            }
            None => {}
        }
    }
}

/// Overlapped pipelined positional disk writer with fixed 256 KiB buffer pooling.
///
/// Network chunks are packed into fixed `BATCH_BYTES` buffers and written in up to
/// `WRITE_MAX_BYTES` coalesced `pwrite`/`seek_write` calls on Tokio's blocking pool while the
/// worker keeps reading from the socket concurrently.
struct SegmentWriter<'a> {
    ctx: &'a SegmentedCtx,
    id: WorkerId,
    pos: u64,
    writing: Option<InFlightWrite>,
    queue: VecDeque<Vec<u8>>,
    queued: u64,
    buf: Vec<u8>,
    spare: Vec<Vec<u8>>,
    closed_at: Instant,
}

type BatchWriteHandle = tokio::task::JoinHandle<io::Result<Vec<Vec<u8>>>>;

struct InFlightWrite {
    task: BatchWriteHandle,
    bytes: u64,
    batches: usize,
}

impl<'a> SegmentWriter<'a> {
    fn new(ctx: &'a SegmentedCtx, id: WorkerId, from: u64) -> Self {
        Self {
            ctx,
            id,
            pos: from,
            writing: None,
            queue: VecDeque::new(),
            queued: 0,
            buf: Vec::new(),
            spare: Vec::new(),
            closed_at: Instant::now(),
        }
    }

    fn pending(&self) -> u64 {
        self.writing.as_ref().map_or(0, |w| w.bytes) + self.queued + self.buf.len() as u64
    }

    fn in_memory(&self) -> u64 {
        let writing_batches = self.writing.as_ref().map_or(0, |w| w.batches);
        ((writing_batches + self.queue.len()) * BATCH_BYTES + self.buf.capacity()) as u64
    }

    fn next(&self) -> u64 {
        self.pos + self.pending()
    }

    fn push(&mut self, mut data: &[u8]) {
        self.ctx
            .held
            .fetch_add(data.len() as u64, Ordering::Relaxed);
        while !data.is_empty() {
            if self.buf.capacity() == 0 {
                self.buf = self
                    .spare
                    .pop()
                    .unwrap_or_else(|| Vec::with_capacity(BATCH_BYTES));
            }
            let take = (BATCH_BYTES - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buf.len() == BATCH_BYTES {
                self.close_buf();
            }
        }
    }

    async fn step(&mut self, pace: &mut Pace) -> Result<Option<u64>, WorkerErr> {
        if self.writing.as_ref().is_some_and(|w| w.task.is_finished())
            && let Some(end) = self.wait().await?
        {
            return Ok(Some(end));
        }
        if self.closed_at.elapsed() >= FLUSH_EVERY {
            self.close_buf();
        }
        if self.writing.is_some() && self.in_memory() >= hold_cap(self.ctx) {
            let began = Instant::now();
            self.set_disk_wait(true);
            let done = self.wait().await;
            self.set_disk_wait(false);
            pace.waited(self.ctx, began.elapsed());
            if let Some(end) = done? {
                return Ok(Some(end));
            }
        }
        if self.writing.is_none() {
            self.dispatch();
        }
        Ok(None)
    }

    async fn finish(&mut self, pace: &mut Pace) -> Result<Option<u64>, WorkerErr> {
        let began = Instant::now();
        self.close_buf();
        self.set_disk_wait(true);
        let mut end = None;
        let res = loop {
            match self.wait().await {
                Ok(e) => end = e.or(end),
                Err(err) => break Err(err),
            }
            if self.queue.is_empty() {
                break Ok(end);
            }
            self.dispatch();
        };
        self.set_disk_wait(false);
        pace.waited(self.ctx, began.elapsed());
        res
    }

    fn set_disk_wait(&self, waiting: bool) {
        self.ctx.planner.lock().disk_wait(self.id, waiting);
    }

    fn close_buf(&mut self) {
        self.closed_at = Instant::now();
        if !self.buf.is_empty() {
            let batch = std::mem::take(&mut self.buf);
            self.queued += batch.len() as u64;
            self.queue.push_back(batch);
        }
    }

    fn dispatch(&mut self) {
        debug_assert!(self.writing.is_none());
        let most = WRITE_MAX_BYTES.min((hold_cap(self.ctx) / 2) as usize);
        let mut batches = Vec::new();
        let mut total = 0usize;
        while let Some(next) = self.queue.front()
            && (batches.is_empty() || total + next.len() <= most)
        {
            total += next.len();
            if let Some(b) = self.queue.pop_front() {
                batches.push(b);
            }
        }
        if batches.is_empty() {
            return;
        }
        let n = total as u64;
        self.queued -= n;
        let count = batches.len();
        let file = self.ctx.file.clone();
        let at = self.pos;
        let task = tokio::task::spawn_blocking(move || {
            write_batches(&file, at, &batches)?;
            Ok(batches)
        });
        self.writing = Some(InFlightWrite {
            task,
            bytes: n,
            batches: count,
        });
    }

    async fn wait(&mut self) -> Result<Option<u64>, WorkerErr> {
        let Some(InFlightWrite { task, bytes: n, .. }) = self.writing.take() else {
            return Ok(None);
        };
        let written = task
            .await
            .map_err(|e| {
                WorkerErr::Fatal(CoreError::Download {
                    code: DownloadErrorCode::DlFileWriteError,
                    message: format!("disk writer panicked: {e}"),
                })
            })?
            .map_err(|e| WorkerErr::Fatal(classify_io_error(e)))?;

        self.ctx.held.fetch_sub(n, Ordering::Relaxed);
        let cap = hold_cap(self.ctx);
        for mut batch in written {
            let kept = self.in_memory() + ((self.spare.len() + 1) * BATCH_BYTES) as u64;
            if self.spare.len() < SPARE_MAX && kept <= cap {
                batch.clear();
                self.spare.push(batch);
            }
        }

        self.pos += n;
        let end = self.ctx.planner.lock().commit(self.id, self.pos);
        Ok(end)
    }
}

impl Drop for SegmentWriter<'_> {
    fn drop(&mut self) {
        let left = self.pending();
        if left > 0 {
            self.ctx.held.fetch_sub(left, Ordering::Relaxed);
        }
    }
}

fn hold_budget(ctx: &SegmentedCtx) -> u64 {
    if ctx.flushing.load(Ordering::Relaxed) {
        HOLD_MAX_BYTES
    } else {
        HOLD_STEADY_BYTES
    }
}

fn hold_cap(ctx: &SegmentedCtx) -> u64 {
    let conns = u64::from(ctx.max_conns.max(1));
    (hold_budget(ctx) / conns).max(2 * BATCH_BYTES as u64)
}

fn flush_room(ctx: &SegmentedCtx) -> u64 {
    let lately = CHECKPOINT_TICK.max(LINK_WINDOW);
    let disk_paced = ctx.disk_held.lock().is_some_and(|t| t.elapsed() < lately);
    if disk_paced {
        return 0;
    }
    HOLD_MAX_BYTES.saturating_sub(ctx.held.load(Ordering::Relaxed))
}

struct Pace {
    started: Instant,
    received: u64,
    on_disk: Duration,
}

impl Pace {
    fn new() -> Self {
        Self::since(Instant::now())
    }

    fn since(started: Instant) -> Self {
        Self {
            started,
            received: 0,
            on_disk: Duration::ZERO,
        }
    }

    fn on_net(&self) -> Duration {
        self.started.elapsed().saturating_sub(self.on_disk)
    }

    fn net_speed(&self) -> u64 {
        calc_rate(self.received, self.on_net())
    }

    fn waited(&mut self, ctx: &SegmentedCtx, d: Duration) {
        self.on_disk += d;
        if d >= DISK_HELD_THRESHOLD {
            *ctx.disk_held.lock() = Some(Instant::now());
        }
    }
}

fn calc_rate(bytes: u64, d: Duration) -> u64 {
    let secs = d.as_secs_f64();
    if secs > 0.0 {
        (bytes as f64 / secs) as u64
    } else {
        u64::MAX
    }
}

fn yardstick(received: u64, elapsed: Duration) -> Option<u64> {
    (received >= BEST_MIN_BYTES && elapsed >= BEST_AFTER).then(|| calc_rate(received, elapsed))
}

fn note_best(ctx: &SegmentedCtx, pace: &Pace) {
    if let Some(speed) = yardstick(pace.received, pace.started.elapsed()) {
        ctx.best_speed.fetch_max(speed, Ordering::Relaxed);
    }
    note_link(ctx);
}

fn note_link(ctx: &SegmentedCtx) {
    let now = Instant::now();
    let total = ctx.received.load(Ordering::Relaxed);
    let held = *ctx.disk_held.lock();
    let mut m = ctx.link.lock();
    let Some((since, then)) = m.since else {
        m.since = Some((now, total));
        return;
    };
    let took = now.saturating_duration_since(since);
    if took < LINK_WINDOW {
        return;
    }
    let disk_affected = held.is_some_and(|t| now.saturating_duration_since(t) < took + LINK_WINDOW);
    if !disk_affected {
        m.best = m.best.max(calc_rate(total.saturating_sub(then), took));
    }
    m.since = Some((now, total));
}

fn shed_bar(one: u64, link: u64, receiving: usize) -> u64 {
    if link == 0 {
        return one;
    }
    one.min(link.max(one) / receiving.max(1) as u64)
}

fn minds_slowness(ctx: &SegmentedCtx) -> bool {
    let limited =
        ctx.global_limiter.limit() > 0 || ctx.task_limiter.as_ref().is_some_and(|l| l.limit() > 0);
    !limited
}

fn disk_sets_the_pace(ctx: &SegmentedCtx) -> bool {
    ctx.disk_held
        .lock()
        .is_some_and(|t| t.elapsed() < SHED_GRACE)
}

fn should_shed(ctx: &SegmentedCtx, id: WorkerId, pace: &Pace, at: u64) -> bool {
    if !minds_slowness(ctx) {
        return false;
    }
    let held = ctx.disk_held.lock().map(|t| t.elapsed());
    let one = ctx.best_speed.load(Ordering::Relaxed);
    let link = ctx.link.lock().best;
    let (left, receiving) = {
        let p = ctx.planner.lock();
        (p.room(id, at).unwrap_or(0), p.receiving_workers())
    };
    too_slow(
        pace.net_speed(),
        pace.on_net(),
        shed_bar(one, link, receiving),
        left,
        held,
    )
}

fn too_slow(speed: u64, on_net: Duration, best: u64, left: u64, held: Option<Duration>) -> bool {
    if on_net < SHED_GRACE || held.is_some_and(|ago| ago < SHED_GRACE) || best == 0 {
        return false;
    }
    speed.saturating_mul(SHED_RATIO) < best
        && (left as f64 / speed.max(1) as f64) > SHED_LEFT.as_secs_f64()
}

/// Adaptive crash-safe checkpoint: only calls `sync_data` when memory headroom covers it.
async fn maybe_checkpoint_state(
    ctx: &SegmentedCtx,
    state_path: &Path,
    synced: &mut Synced,
    force: bool,
) -> CoreResult<()> {
    let (committed, snapshot) = {
        let p = ctx.planner.lock();
        let t = ctx.target.lock();
        let v = ctx.validators.lock();
        let bytes = p.downloaded();
        let state = PartStateFile::from_saved(
            t.url.clone(),
            (t.url != ctx.origin_url).then(|| ctx.origin_url.clone()),
            ctx.total_bytes,
            &v,
            &p.save(),
        );
        (bytes, state)
    };

    let room = flush_room(ctx);
    let due = force || synced.due(committed, ctx.total_bytes, synced.at.elapsed(), room);
    if !due {
        return Ok(());
    }

    let began = Instant::now();
    ctx.flushing.store(true, Ordering::Relaxed);
    struct FlushReset<'a>(&'a AtomicBool);
    impl Drop for FlushReset<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Relaxed);
        }
    }
    let _reset = FlushReset(&ctx.flushing);

    flush_and_write_state(&ctx.file, state_path, &snapshot).await?;

    let covered = committed.saturating_sub(synced.bytes);
    *synced = Synced {
        at: Instant::now(),
        bytes: committed,
        took: began.elapsed(),
        covered,
    };
    Ok(())
}

/// Pipelined single-stream download (used when `Content-Length` is unknown or `Accept-Ranges: none`).
#[allow(clippy::too_many_arguments)]
async fn run_single_stream_download(
    client: &Client,
    url: &str,
    mut initial_resp: Option<Response>,
    staging_path: &Path,
    state_path: &Path,
    final_path: &Path,
    filename: &str,
    headers: &HeaderMap,
    download_cfg: &DownloadSettings,
    global_limiter: Arc<BandwidthLimiter>,
    task_limiter: Option<Arc<BandwidthLimiter>>,
    tracker: Arc<HttpProgressTracker>,
    cancel: CancellationToken,
) -> CoreResult<HttpDownloadOutcome> {
    let max_tries = download_cfg.max_tries.max(1);
    let retry_base = Duration::from_secs(download_cfg.retry_wait_secs.max(1));
    let mut attempt = 0u32;

    loop {
        tracker.downloaded_bytes.store(0, Ordering::Relaxed);
        tracker.active_connections.store(1, Ordering::Relaxed);

        let mut resp = match initial_resp.take() {
            Some(r) => r,
            None => {
                let resp_res = tokio::select! {
                    _ = cancel.cancelled() => {
                        tracker.active_connections.store(0, Ordering::Relaxed);
                        return Ok(HttpDownloadOutcome::Paused {
                            final_path: final_path.to_path_buf(),
                            filename: filename.to_string(),
                            total_bytes: tracker.total_bytes.load(Ordering::Relaxed),
                            downloaded_bytes: 0,
                        });
                    }
                    r = client.get(url).headers(headers.clone()).send() => r,
                };
                match resp_res {
                    Ok(r) if r.status().is_success() => r,
                    Ok(r) => {
                        tracker.active_connections.store(0, Ordering::Relaxed);
                        let werr = classify_status_worker_err(r.status(), r.headers());
                        attempt += 1;
                        if werr.is_fatal()
                            || matches!(werr, WorkerErr::LinkDead { .. })
                            || attempt >= max_tries
                        {
                            return Err(werr.into_core_error());
                        }
                        if let Some(delay) = retry_backoff(retry_base, attempt, &werr)
                            && cancellable_sleep(&cancel, delay).await.is_err()
                        {
                            return Ok(HttpDownloadOutcome::Paused {
                                final_path: final_path.to_path_buf(),
                                filename: filename.to_string(),
                                total_bytes: tracker.total_bytes.load(Ordering::Relaxed),
                                downloaded_bytes: 0,
                            });
                        }
                        continue;
                    }
                    Err(e) => {
                        tracker.active_connections.store(0, Ordering::Relaxed);
                        let werr = classify_reqwest_worker_err(e);
                        attempt += 1;
                        if werr.is_fatal() || attempt >= max_tries {
                            return Err(werr.into_core_error());
                        }
                        if let Some(delay) = retry_backoff(retry_base, attempt, &werr)
                            && cancellable_sleep(&cancel, delay).await.is_err()
                        {
                            return Ok(HttpDownloadOutcome::Paused {
                                final_path: final_path.to_path_buf(),
                                filename: filename.to_string(),
                                total_bytes: tracker.total_bytes.load(Ordering::Relaxed),
                                downloaded_bytes: 0,
                            });
                        }
                        continue;
                    }
                }
            }
        };

        if let Some(len) = parse_content_length(resp.headers()) {
            tracker.total_bytes.store(len, Ordering::Relaxed);
        }

        let staging_owned = staging_path.to_path_buf();
        let file = Arc::new(
            tokio::task::spawn_blocking(move || File::create(&staging_owned))
                .await
                .map_err(|e| CoreError::Download {
                    code: DownloadErrorCode::DlFileWriteError,
                    message: format!("disk create panicked: {e}"),
                })??,
        );

        let mut pos = 0u64;
        let mut downloaded = 0u64;
        let mut buf = Vec::with_capacity(BATCH_BYTES);
        let mut queue: VecDeque<Vec<u8>> = VecDeque::new();
        let mut spare: Vec<Vec<u8>> = Vec::new();
        let mut writing: Option<(BatchWriteHandle, u64)> = None;
        let mut stream_err: Option<WorkerErr> = None;

        loop {
            let next_item = tokio::select! {
                _ = cancel.cancelled() => {
                    drop(resp);
                    if let Some((task, _)) = writing.take() {
                        let _ = task.await;
                    }
                    tracker.active_connections.store(0, Ordering::Relaxed);
                    return Ok(HttpDownloadOutcome::Paused {
                        final_path: final_path.to_path_buf(),
                        filename: filename.to_string(),
                        total_bytes: tracker.total_bytes.load(Ordering::Relaxed),
                        downloaded_bytes: downloaded,
                    });
                }
                item = resp.chunk() => item,
            };

            match next_item {
                Ok(Some(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    if !global_limiter
                        .acquire_cancellable(chunk.len(), &cancel)
                        .await
                    {
                        drop(resp);
                        if let Some((task, _)) = writing.take() {
                            let _ = task.await;
                        }
                        tracker.active_connections.store(0, Ordering::Relaxed);
                        return Ok(HttpDownloadOutcome::Paused {
                            final_path: final_path.to_path_buf(),
                            filename: filename.to_string(),
                            total_bytes: tracker.total_bytes.load(Ordering::Relaxed),
                            downloaded_bytes: downloaded,
                        });
                    }
                    if let Some(lim) = &task_limiter
                        && !lim.acquire_cancellable(chunk.len(), &cancel).await
                    {
                        global_limiter.refund(chunk.len());
                        drop(resp);
                        if let Some((task, _)) = writing.take() {
                            let _ = task.await;
                        }
                        tracker.active_connections.store(0, Ordering::Relaxed);
                        return Ok(HttpDownloadOutcome::Paused {
                            final_path: final_path.to_path_buf(),
                            filename: filename.to_string(),
                            total_bytes: tracker.total_bytes.load(Ordering::Relaxed),
                            downloaded_bytes: downloaded,
                        });
                    }

                    let mut data: &[u8] = &chunk;
                    while !data.is_empty() {
                        if buf.capacity() == 0 {
                            buf = spare
                                .pop()
                                .unwrap_or_else(|| Vec::with_capacity(BATCH_BYTES));
                        }
                        let take = (BATCH_BYTES - buf.len()).min(data.len());
                        buf.extend_from_slice(&data[..take]);
                        data = &data[take..];
                        if buf.len() == BATCH_BYTES {
                            queue.push_back(std::mem::take(&mut buf));
                        }
                    }
                    downloaded += chunk.len() as u64;
                    tracker
                        .downloaded_bytes
                        .store(downloaded, Ordering::Relaxed);

                    // Reap completed write or apply memory backpressure at 16 MiB.
                    let should_wait = writing.as_ref().is_some_and(|(t, _)| {
                        t.is_finished() || queue.len() * BATCH_BYTES >= 16 * 1024 * 1024
                    });
                    if should_wait && let Some((task, written_len)) = writing.take() {
                        let batches = task
                            .await
                            .map_err(|e| CoreError::Download {
                                code: DownloadErrorCode::DlFileWriteError,
                                message: format!("disk writer panicked: {e}"),
                            })?
                            .map_err(classify_io_error)?;
                        pos += written_len;
                        for mut b in batches {
                            if spare.len() < SPARE_MAX {
                                b.clear();
                                spare.push(b);
                            }
                        }
                    }

                    if writing.is_none() && !queue.is_empty() {
                        let mut batches = Vec::new();
                        let mut n = 0usize;
                        while let Some(front) = queue.front()
                            && (batches.is_empty() || n + front.len() <= WRITE_MAX_BYTES)
                        {
                            n += front.len();
                            if let Some(b) = queue.pop_front() {
                                batches.push(b);
                            }
                        }
                        let f = file.clone();
                        let at = pos;
                        let task = tokio::task::spawn_blocking(move || {
                            write_batches(&f, at, &batches)?;
                            Ok(batches)
                        });
                        writing = Some((task, n as u64));
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    stream_err = Some(classify_reqwest_worker_err(e));
                    break;
                }
            }
        }

        // Drain pending writes.
        if let Some((task, written_len)) = writing.take() {
            let _ = task
                .await
                .map_err(|e| CoreError::Download {
                    code: DownloadErrorCode::DlFileWriteError,
                    message: format!("disk writer panicked: {e}"),
                })?
                .map_err(classify_io_error)?;
            pos += written_len;
        }
        if !buf.is_empty() {
            queue.push_back(std::mem::take(&mut buf));
        }
        if !queue.is_empty() && stream_err.is_none() {
            let batches: Vec<Vec<u8>> = queue.drain(..).collect();
            let f = file.clone();
            let at = pos;
            tokio::task::spawn_blocking(move || write_batches(&f, at, &batches))
                .await
                .map_err(|e| CoreError::Download {
                    code: DownloadErrorCode::DlFileWriteError,
                    message: format!("disk writer panicked: {e}"),
                })?
                .map_err(classify_io_error)?;
        }

        tracker.active_connections.store(0, Ordering::Relaxed);

        if let Some(werr) = stream_err {
            drop(file);
            attempt += 1;
            if werr.is_fatal() || attempt >= max_tries {
                return Err(werr.into_core_error());
            }
            if let Some(delay) = retry_backoff(retry_base, attempt, &werr)
                && cancellable_sleep(&cancel, delay).await.is_err()
            {
                return Ok(HttpDownloadOutcome::Paused {
                    final_path: final_path.to_path_buf(),
                    filename: filename.to_string(),
                    total_bytes: tracker.total_bytes.load(Ordering::Relaxed),
                    downloaded_bytes: downloaded,
                });
            }
            continue;
        }

        tokio::task::spawn_blocking(move || {
            let res = flush_file_data(&file);
            drop(file);
            res
        })
        .await
        .map_err(|e| CoreError::Download {
            code: DownloadErrorCode::DlFileWriteError,
            message: format!("disk sync panicked: {e}"),
        })?
        .map_err(classify_io_error)?;

        let final_total = tracker.total_bytes.load(Ordering::Relaxed).max(downloaded);
        tracker.total_bytes.store(final_total, Ordering::Relaxed);
        finalize_atomic_rename(staging_path, final_path, state_path).await?;
        return Ok(HttpDownloadOutcome::Completed {
            final_path: final_path.to_path_buf(),
            filename: filename.to_string(),
            total_bytes: final_total,
        });
    }
}

/// Throttled server backoff state (429 / 503) coordinated with our own active connections.
#[derive(Default)]
struct BusyState {
    tries: u32,
    alone_since: Option<Instant>,
}

struct BusyWait {
    most: Duration,
    wakes_on_own_end: bool,
}

impl BusyState {
    fn reset(&mut self) {
        self.tries = 0;
        self.alone_since = None;
    }

    fn next(
        &mut self,
        retry_base: Duration,
        host_limits: &HostLimits,
        server: &str,
        retry_after: Option<Duration>,
    ) -> Option<BusyWait> {
        let ours = host_limits.own_open(server);
        if ours > 0 {
            self.alone_since = None;
        } else if self.alone_since.get_or_insert_with(Instant::now).elapsed() >= BUSY_GIVE_UP {
            return None;
        }
        self.tries += 1;
        Some(match retry_after {
            Some(after) => BusyWait {
                most: after.min(RETRY_AFTER_MAX).max(retry_base),
                wakes_on_own_end: false,
            },
            None => BusyWait {
                most: busy_step(retry_base, self.tries),
                wakes_on_own_end: ours > 0,
            },
        })
    }
}

fn busy_step(base: Duration, tries: u32) -> Duration {
    match tries {
        0 | 1 => base,
        2 => base * 2,
        3 => base * 4,
        4 => base * 8,
        5 => base * 15,
        _ => {
            let spread = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos() % 1000);
            base * 15 + base * 15 * spread / 1000
        }
    }
}

async fn busy_wait(
    retry_base: Duration,
    cancel: &CancellationToken,
    host_limits: &HostLimits,
    server: &str,
    wait: BusyWait,
) -> Result<(), WorkerErr> {
    if !wait.wakes_on_own_end {
        return cancellable_sleep(cancel, wait.most).await;
    }
    let woke = tokio::select! {
        _ = cancel.cancelled() => return Err(WorkerErr::Cancelled),
        ended = host_limits.wait_connection_end(server, wait.most) => ended,
    };
    if woke {
        cancellable_sleep(cancel, retry_base / OWN_END_GRACE_DIV).await?;
    }
    Ok(())
}

/// Immediate first retry (`failures == 1`), then exponential backoff `base * 2^(failures-2)`
/// capped at 30s (or server's `Retry-After` up to 60s).
fn retry_backoff(base: Duration, failures: u32, err: &WorkerErr) -> Option<Duration> {
    match err {
        WorkerErr::Throttled {
            retry_after: Some(after),
            ..
        } => Some((*after).min(RETRY_AFTER_MAX)),
        _ if failures > 1 => {
            let mult = 1u32.checked_shl((failures - 2).min(10)).unwrap_or(1024);
            Some(base.saturating_mul(mult).min(Duration::from_secs(30)))
        }
        _ => None,
    }
}

async fn cancellable_sleep(cancel: &CancellationToken, d: Duration) -> Result<(), WorkerErr> {
    if d.is_zero() {
        return Ok(());
    }
    tokio::select! {
        _ = cancel.cancelled() => Err(WorkerErr::Cancelled),
        _ = tokio::time::sleep(d) => Ok(()),
    }
}

/// Compute `(initial_piece, dynamic_min_split)` from `DownloadSettings::min_split_size`.
fn compute_split_sizes(min_split_size: u64) -> (u64, u64) {
    let initial_piece = min_split_size.clamp(64 * 1024, 512 * 1024);
    let dynamic_min = (initial_piece / 4).clamp(16 * 1024, 128 * 1024);
    (initial_piece, dynamic_min)
}

async fn load_part_state_for_resume(
    state_path: &Path,
    staging_path: &Path,
) -> Option<PartStateFile> {
    let raw = tokio::fs::read_to_string(state_path).await.ok()?;
    let meta = tokio::fs::metadata(staging_path).await.ok()?;
    let state: PartStateFile = serde_json::from_str(&raw).ok()?;
    if state.total_bytes == 0 || state.segments.is_empty() || meta.len() != state.total_bytes {
        return None;
    }
    Some(state)
}

async fn write_part_state_async(state_path: &Path, state: &PartStateFile) -> CoreResult<()> {
    let json = serde_json::to_vec(state)?;
    let tmp = state_path.with_extension("json.tmp");
    tokio::fs::write(&tmp, json).await?;
    tokio::fs::rename(&tmp, state_path).await?;
    Ok(())
}

async fn flush_and_write_state(
    file: &Arc<File>,
    state_path: &Path,
    state: &PartStateFile,
) -> CoreResult<()> {
    let f = file.clone();
    tokio::task::spawn_blocking(move || flush_file_data(&f))
        .await
        .map_err(|e| CoreError::Download {
            code: DownloadErrorCode::DlFileWriteError,
            message: format!("disk sync task panicked: {e}"),
        })?
        .map_err(classify_io_error)?;
    write_part_state_async(state_path, state).await
}

async fn finalize_atomic_rename(
    staging_path: &Path,
    final_path: &Path,
    state_path: &Path,
) -> CoreResult<()> {
    if final_path.exists() {
        let _ = tokio::fs::remove_file(final_path).await;
    }
    tokio::fs::rename(staging_path, final_path).await?;
    let _ = tokio::fs::remove_file(state_path).await;
    Ok(())
}

fn flush_file_data(file: &File) -> io::Result<()> {
    match file.sync_data() {
        Ok(()) => Ok(()),
        // Network shares (e.g. SMB on macOS) may report ENOTSUP/ENOTTY for F_FULLFSYNC.
        Err(e) if e.kind() == io::ErrorKind::Unsupported => Ok(()),
        #[cfg(unix)]
        Err(e) if matches!(e.raw_os_error(), Some(25 | 45 | 95)) => Ok(()),
        Err(e) => Err(e),
    }
}

fn read_at(file: &File, mut at: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; len];
    let mut got = 0usize;
    while got < len {
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(file, &mut buf[got..], at)?;
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(file, &mut buf[got..], at)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        got += n;
        at += n as u64;
    }
    Ok(buf)
}

fn write_batches(file: &File, mut at: u64, batches: &[Vec<u8>]) -> io::Result<()> {
    for batch in batches {
        write_all_at(file, at, batch)?;
        at += batch.len() as u64;
    }
    Ok(())
}

fn write_all_at(file: &File, mut at: u64, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::write_at(file, data, at)?;
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_write(file, data, at)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        at += n as u64;
        data = &data[n..];
    }
    Ok(())
}

fn parse_content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

/// Parse `Content-Range: bytes start-end/total` into `(start, end, Option<total>)`.
fn parse_content_range(headers: &HeaderMap) -> Option<(u64, u64, Option<u64>)> {
    let val = headers.get(CONTENT_RANGE)?.to_str().ok()?.trim();
    let rest = val
        .strip_prefix("bytes ")
        .or_else(|| val.strip_prefix("BYTES "))?;
    let (range_part, total_part) = rest.split_once('/')?;
    let (start_s, end_s) = range_part.trim().split_once('-')?;
    let start: u64 = start_s.trim().parse().ok()?;
    let end: u64 = end_s.trim().parse().ok()?;
    let total = match total_part.trim() {
        "*" => None,
        t => Some(t.parse::<u64>().ok()?),
    };
    Some((start, end, total))
}

fn header_accepts_bytes(headers: &HeaderMap) -> bool {
    headers
        .get(ACCEPT_RANGES)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case("bytes")))
}

fn header_rejects_ranges(headers: &HeaderMap) -> bool {
    headers
        .get(ACCEPT_RANGES)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("none"))
}

fn header_string(headers: &HeaderMap, name: &HeaderName) -> Option<String> {
    let raw = headers.get(name)?.as_bytes();
    let text = match std::str::from_utf8(raw) {
        Ok(s) => s.trim().to_string(),
        Err(_) => raw
            .iter()
            .map(|&b| char::from(b))
            .collect::<String>()
            .trim()
            .to_string(),
    };
    if text.is_empty() { None } else { Some(text) }
}

fn is_strong_etag(etag: &str) -> bool {
    etag.len() >= 2
        && etag.starts_with('"')
        && etag.ends_with('"')
        && !etag[1..etag.len() - 1].contains('"')
}

fn parse_http_date(raw: &str) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    DateTime::parse_from_rfc2822(trimmed)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

/// RFC 9110 §8.8.2.2: `Last-Modified` is strong only when `Date` is at least 1 second later.
fn is_strong_date(last_modified: &str, date: Option<&str>) -> bool {
    let (Some(lm), Some(dt)) = (
        parse_http_date(last_modified),
        date.and_then(parse_http_date),
    ) else {
        return false;
    };
    dt >= lm + chrono::Duration::seconds(1)
}

fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let dt = parse_http_date(raw)?;
    let diff = dt.signed_duration_since(Utc::now());
    Some(diff.to_std().unwrap_or(Duration::ZERO))
}

fn parse_content_disposition_filename(headers: &HeaderMap) -> Option<String> {
    let raw = header_string(headers, &CONTENT_DISPOSITION)?;
    for part in raw.split(';').map(str::trim) {
        let lower = part.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("filename*=") {
            let original_rest = &part[part.len() - rest.len()..];
            let encoded = original_rest
                .split("''")
                .nth(1)
                .unwrap_or(original_rest)
                .trim_matches('"');
            let decoded = percent_decode(encoded);
            if !decoded.trim().is_empty() {
                return Some(decoded);
            }
        }
    }
    for part in raw.split(';').map(str::trim) {
        let lower = part.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("filename=") {
            let original_rest = &part[part.len() - rest.len()..];
            let name = original_rest.trim_matches('"').trim_matches('\'');
            if !name.trim().is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

pub fn filename_from_url(url_str: &str) -> Option<String> {
    let parsed = Url::parse(url_str).ok()?;
    let seg = parsed.path_segments()?.rfind(|s| !s.is_empty())?;
    let decoded = percent_decode(seg);
    if decoded.trim().is_empty() {
        None
    } else {
        Some(decoded)
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn classify_http_status(status: StatusCode) -> CoreError {
    let code = match status.as_u16() {
        401 | 403 => DownloadErrorCode::DlUnauthorized,
        404 | 410 => DownloadErrorCode::DlNotFound,
        408 | 504 => DownloadErrorCode::DlTimeout,
        500..=599 => DownloadErrorCode::DlServerError,
        _ => DownloadErrorCode::DlNetworkError,
    };
    CoreError::Download {
        code,
        message: format!("HTTP {status}"),
    }
}

fn classify_status_worker_err(status: StatusCode, headers: &HeaderMap) -> WorkerErr {
    match status.as_u16() {
        429 | 503 => WorkerErr::Throttled {
            status,
            retry_after: parse_retry_after(headers),
        },
        401 | 403 | 404 | 410 | 416 => WorkerErr::LinkDead {
            status,
            err: classify_http_status(status),
        },
        408 | 500..=599 => WorkerErr::Transient {
            err: classify_http_status(status),
            is_connect: false,
            is_timeout: matches!(status.as_u16(), 408 | 504),
        },
        _ => WorkerErr::Fatal(classify_http_status(status)),
    }
}

fn classify_reqwest_error(err: reqwest::Error) -> CoreError {
    let code = if err.is_timeout() {
        DownloadErrorCode::DlTimeout
    } else if err.is_redirect() {
        DownloadErrorCode::DlTooManyRedirects
    } else if let Some(status) = err.status() {
        return classify_http_status(status);
    } else {
        DownloadErrorCode::DlNetworkError
    };
    CoreError::Download {
        code,
        message: err.to_string(),
    }
}

fn classify_reqwest_worker_err(err: reqwest::Error) -> WorkerErr {
    if err.is_redirect() {
        return WorkerErr::Fatal(classify_reqwest_error(err));
    }
    let is_connect = err.is_connect();
    let is_timeout = err.is_timeout();
    WorkerErr::Transient {
        err: classify_reqwest_error(err),
        is_connect,
        is_timeout,
    }
}

fn classify_io_error(err: io::Error) -> CoreError {
    let msg = err.to_string();
    let code = if err.kind() == io::ErrorKind::StorageFull
        || err.raw_os_error() == Some(28)
        || msg.to_lowercase().contains("no space")
    {
        DownloadErrorCode::DlDiskFull
    } else {
        DownloadErrorCode::DlFileWriteError
    };
    CoreError::Download { code, message: msg }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn parses_rfc5987_and_quoted_content_disposition() {
        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_DISPOSITION,
            HeaderValue::from_static(
                "attachment; filename=\"fallback.bin\"; filename*=UTF-8''%E6%B5%8B%E8%AF%95.zip",
            ),
        );
        assert_eq!(
            parse_content_disposition_filename(&headers).as_deref(),
            Some("测试.zip")
        );
    }

    #[test]
    fn validates_strong_etags_and_http_dates() {
        assert!(is_strong_etag("\"abc123\""));
        assert!(!is_strong_etag("W/\"abc123\""));
        assert!(!is_strong_etag("unquoted"));

        let lm = "Wed, 21 Oct 2015 07:28:00 GMT";
        let same = "Wed, 21 Oct 2015 07:28:00 GMT";
        let later = "Wed, 21 Oct 2015 07:28:01 GMT";
        assert!(!is_strong_date(lm, Some(same)));
        assert!(is_strong_date(lm, Some(later)));
    }

    #[test]
    fn shed_bar_respects_shared_link_capacity() {
        // First connection alone saw 100 MB/s; aggregate link is 100 MB/s across 8 connections
        // -> fair share is 12.5 MB/s, so connections running at 12 MB/s are NOT shed!
        let bar = shed_bar(100_000_000, 100_000_000, 8);
        assert_eq!(bar, 12_500_000);
        assert!(!too_slow(
            12_000_000,
            Duration::from_secs(3),
            bar,
            50_000_000,
            None
        ));
        // A crawling connection at 2 MB/s (< 12.5 / 4 = 3.125 MB/s) with > 2s left IS shed!
        assert!(too_slow(
            2_000_000,
            Duration::from_secs(3),
            bar,
            50_000_000,
            None
        ));
        // While disk recently set the pace, never shed.
        assert!(!too_slow(
            2_000_000,
            Duration::from_secs(3),
            bar,
            50_000_000,
            Some(Duration::from_millis(500))
        ));
    }

    #[test]
    fn scopes_credentials_on_cross_host_and_downgrade_redirects() {
        let mut h = HeaderMap::new();
        h.insert(COOKIE, HeaderValue::from_static("sid=secret"));
        h.insert(AUTHORIZATION, HeaderValue::from_static("Bearer tok"));
        h.insert(USER_AGENT, HeaderValue::from_static("Baixar"));

        let same = scope_headers_for_redirect(&h, "https://a.example/1", "https://a.example/2");
        assert!(same.contains_key(COOKIE));
        assert!(same.contains_key(AUTHORIZATION));

        let cross = scope_headers_for_redirect(&h, "https://a.example/1", "https://cdn.other/2");
        assert!(!cross.contains_key(COOKIE));
        assert!(!cross.contains_key(AUTHORIZATION));
        assert!(cross.contains_key(USER_AGENT));

        let downgrade = scope_headers_for_redirect(&h, "https://a.example/1", "http://a.example/2");
        assert!(!downgrade.contains_key(COOKIE));
        assert!(!downgrade.contains_key(AUTHORIZATION));
    }

    #[test]
    fn part_state_preserves_legacy_inclusive_end_compatibility() {
        let legacy_json = r#"{
            "url": "https://example.com/a.bin",
            "total_bytes": 1000,
            "etag": "\"v1\"",
            "segments": [
                {"start": 0, "end": 499, "downloaded": 200},
                {"start": 500, "end": 999, "downloaded": 100}
            ]
        }"#;
        let parsed: PartStateFile = serde_json::from_str(legacy_json).unwrap();
        let saved = parsed.to_saved_segments();
        let planner = Planner::resume(1000, 64, &saved).unwrap();
        assert_eq!(planner.downloaded(), 300);
        assert_eq!(planner.segments()[0].cursor, 200);
        assert_eq!(planner.segments()[0].end, 500);
        assert_eq!(planner.segments()[1].cursor, 600);
        assert_eq!(planner.segments()[1].end, 1000);
    }

    #[tokio::test]
    async fn downloads_multi_segment_file_from_local_http_server() {
        let payload: Vec<u8> = (0..(1024 * 600)).map(|i| (i % 251) as u8).collect();
        let payload_arc = Arc::new(payload.clone());
        let head_hits = Arc::new(AtomicUsize::new(0));
        let head_hits_srv = head_hits.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let data = payload_arc.clone();
                let heads = head_hits_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let is_head = first_line.starts_with("HEAD ");
                    if is_head {
                        heads.fetch_add(1, Ordering::Relaxed);
                    }
                    let range_hdr = req
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                        .and_then(|l| l.split_once(':'))
                        .map(|(_, v)| v.trim().to_string());

                    if let Some(rh) = range_hdr
                        && let Some(spec) = rh.strip_prefix("bytes=")
                        && let Some((s, e)) = spec.split_once('-')
                        && let (Ok(start), Ok(end)) = (s.parse::<usize>(), e.parse::<usize>())
                    {
                        let end = end.min(data.len() - 1);
                        let slice = &data[start..=end];
                        let header = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nAccept-Ranges: bytes\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n",
                            slice.len(),
                            start,
                            end,
                            data.len()
                        );
                        let _ = stream.write_all(header.as_bytes()).await;
                        if !is_head {
                            let _ = stream.write_all(slice).await;
                        }
                        return;
                    }

                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nETag: \"v1\"\r\nContent-Disposition: attachment; filename=\"sample.bin\"\r\nConnection: close\r\n\r\n",
                        data.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    if !is_head {
                        let _ = stream.write_all(&data).await;
                    }
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let cfg = DownloadSettings {
            min_split_size: 128 * 1024,
            split: 4,
            ..Default::default()
        };

        let job = HttpDownloadJob {
            url: format!("http://{addr}/sample.bin"),
            save_dir: dir.path().to_path_buf(),
            desired_filename: None,
            existing_final_path: None,
            headers: HashMap::new(),
            user_agent: None,
            referer: None,
            cookie: None,
            proxy_override: None,
            split: 4,
            dl_limit: 0,
        };

        let limiter = Arc::new(BandwidthLimiter::new(0));
        let host_limits = Arc::new(HostLimits::new());
        let tracker = Arc::new(HttpProgressTracker::new(0, 0));
        let cancel = CancellationToken::new();

        let outcome = run_http_download(
            job,
            cfg,
            ProxySettings::default(),
            None,
            host_limits,
            limiter,
            tracker,
            cancel,
            |_, _, _| {},
        )
        .await
        .unwrap();

        server.abort();

        // Zero wasted HEAD requests: connection 0 streamed directly from the initial GET!
        assert_eq!(head_hits.load(Ordering::Relaxed), 0);

        match outcome {
            HttpDownloadOutcome::Completed {
                final_path,
                filename,
                total_bytes,
            } => {
                assert_eq!(filename, "sample.bin");
                assert_eq!(total_bytes as usize, payload.len());
                let written = std::fs::read(&final_path).unwrap();
                assert_eq!(written, payload);
            }
            HttpDownloadOutcome::Paused { .. } => panic!("expected completed download"),
        }
    }

    #[tokio::test]
    async fn server_ignoring_ranges_completes_seamlessly_on_probe_stream() {
        let payload: Vec<u8> = (0..(1024 * 512)).map(|i| ((i * 7) % 251) as u8).collect();
        let payload_arc = Arc::new(payload.clone());
        let request_count = Arc::new(AtomicUsize::new(0));
        let req_count_srv = request_count.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let data = payload_arc.clone();
                let count = req_count_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    if stream.read(&mut buf).await.is_err() {
                        return;
                    }
                    count.fetch_add(1, Ordering::Relaxed);
                    // Always respond 200 OK ignoring Range!
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        data.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    let _ = stream.write_all(&data).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let cfg = DownloadSettings {
            min_split_size: 64 * 1024,
            split: 4,
            ..Default::default()
        };
        let job = HttpDownloadJob {
            url: format!("http://{addr}/noranges.bin"),
            save_dir: dir.path().to_path_buf(),
            desired_filename: None,
            existing_final_path: None,
            headers: HashMap::new(),
            user_agent: None,
            referer: None,
            cookie: None,
            proxy_override: None,
            split: 4,
            dl_limit: 0,
        };

        let outcome = run_http_download(
            job,
            cfg,
            ProxySettings::default(),
            None,
            Arc::new(HostLimits::new()),
            Arc::new(BandwidthLimiter::new(0)),
            Arc::new(HttpProgressTracker::new(0, 0)),
            CancellationToken::new(),
            |_, _, _| {},
        )
        .await
        .unwrap();

        server.abort();

        match outcome {
            HttpDownloadOutcome::Completed {
                final_path,
                total_bytes,
                ..
            } => {
                assert_eq!(total_bytes as usize, payload.len());
                assert_eq!(std::fs::read(&final_path).unwrap(), payload);
            }
            HttpDownloadOutcome::Paused { .. } => panic!("expected completed download"),
        }
    }

    #[tokio::test]
    async fn learns_host_concurrency_cap_and_finishes_when_extra_connections_refused() {
        let payload: Vec<u8> = (0..(1024 * 1024)).map(|i| ((i * 13) % 251) as u8).collect();
        let payload_arc = Arc::new(payload.clone());
        let active = Arc::new(AtomicUsize::new(0));
        let active_srv = active.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let data = payload_arc.clone();
                let active = active_srv.clone();
                tokio::spawn(async move {
                    let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                    struct DropGuard(Arc<AtomicUsize>);
                    impl Drop for DropGuard {
                        fn drop(&mut self) {
                            self.0.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                    let _g = DropGuard(active);

                    let mut buf = vec![0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    // Allow at most 2 concurrent connections; refuse extras with 503.
                    if cur > 2 {
                        let _ = stream
                            .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        return;
                    }

                    let req = String::from_utf8_lossy(&buf[..n]);
                    let range_hdr = req
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                        .and_then(|l| l.split_once(':'))
                        .map(|(_, v)| v.trim().to_string());

                    if let Some(rh) = range_hdr
                        && let Some(spec) = rh.strip_prefix("bytes=")
                        && let Some((s, e)) = spec.split_once('-')
                        && let (Ok(start), Ok(end)) = (s.parse::<usize>(), e.parse::<usize>())
                    {
                        let end = end.min(data.len() - 1);
                        let slice = &data[start..=end];
                        let header = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                            slice.len(),
                            start,
                            end,
                            data.len()
                        );
                        let _ = stream.write_all(header.as_bytes()).await;
                        // Stream slowly enough that extra connections overlap and trigger 503.
                        for chunk in slice.chunks(32 * 1024) {
                            let _ = stream.write_all(chunk).await;
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                        return;
                    }

                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                        data.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    for chunk in data.chunks(32 * 1024) {
                        if stream.write_all(chunk).await.is_err() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let cfg = DownloadSettings {
            min_split_size: 64 * 1024,
            split: 6,
            retry_wait_secs: 1,
            ..Default::default()
        };
        let host_limits = Arc::new(HostLimits::new());
        let job = HttpDownloadJob {
            url: format!("http://{addr}/limited.bin"),
            save_dir: dir.path().to_path_buf(),
            desired_filename: None,
            existing_final_path: None,
            headers: HashMap::new(),
            user_agent: None,
            referer: None,
            cookie: None,
            proxy_override: None,
            split: 6,
            dl_limit: 0,
        };

        let outcome = run_http_download(
            job,
            cfg,
            ProxySettings::default(),
            None,
            host_limits.clone(),
            Arc::new(BandwidthLimiter::new(0)),
            Arc::new(HttpProgressTracker::new(0, 0)),
            CancellationToken::new(),
            |_, _, _| {},
        )
        .await
        .unwrap();

        server.abort();

        match outcome {
            HttpDownloadOutcome::Completed {
                final_path,
                total_bytes,
                ..
            } => {
                assert_eq!(total_bytes as usize, payload.len());
                assert_eq!(std::fs::read(&final_path).unwrap(), payload);
            }
            HttpDownloadOutcome::Paused { .. } => panic!("expected completed download"),
        }
    }

    #[tokio::test]
    async fn pauses_resumes_and_restarts_cleanly_when_remote_file_changes() {
        let payload_v1: Vec<u8> = (0..(1024 * 512)).map(|i| (i % 251) as u8).collect();
        let payload_v2: Vec<u8> = (0..(1024 * 512)).map(|i| ((i + 77) % 251) as u8).collect();
        let current = Arc::new(Mutex::new(payload_v1.clone()));
        let current_srv = current.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let state = current_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let data = state.lock().clone();
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let range_hdr = req
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                        .and_then(|l| l.split_once(':'))
                        .map(|(_, v)| v.trim().to_string());

                    // Intentionally omit ETag/Last-Modified so overlap verification must catch the change!
                    if let Some(rh) = range_hdr
                        && let Some(spec) = rh.strip_prefix("bytes=")
                        && let Some((s, e)) = spec.split_once('-')
                        && let (Ok(start), Ok(end)) = (s.parse::<usize>(), e.parse::<usize>())
                    {
                        let end = end.min(data.len() - 1);
                        let slice = &data[start..=end];
                        let header = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                            slice.len(),
                            start,
                            end,
                            data.len()
                        );
                        let _ = stream.write_all(header.as_bytes()).await;
                        for chunk in slice.chunks(32 * 1024) {
                            if stream.write_all(chunk).await.is_err() {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(4)).await;
                        }
                        return;
                    }

                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                        data.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    for chunk in data.chunks(32 * 1024) {
                        if stream.write_all(chunk).await.is_err() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(4)).await;
                    }
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let cfg = DownloadSettings {
            min_split_size: 64 * 1024,
            split: 4,
            ..Default::default()
        };
        let url = format!("http://{addr}/mutable.bin");

        // 1. Start and pause mid-download.
        let cancel1 = CancellationToken::new();
        let tracker1 = Arc::new(HttpProgressTracker::new(0, 0));
        let t1_watch = tracker1.clone();
        let c1_watch = cancel1.clone();
        tokio::spawn(async move {
            while t1_watch.downloaded_bytes.load(Ordering::Relaxed) < 64 * 1024 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            c1_watch.cancel();
        });

        let job1 = HttpDownloadJob {
            url: url.clone(),
            save_dir: dir.path().to_path_buf(),
            desired_filename: Some("mutable.bin".to_string()),
            existing_final_path: None,
            headers: HashMap::new(),
            user_agent: None,
            referer: None,
            cookie: None,
            proxy_override: None,
            split: 4,
            dl_limit: 0,
        };
        let paused = run_http_download(
            job1,
            cfg.clone(),
            ProxySettings::default(),
            None,
            Arc::new(HostLimits::new()),
            Arc::new(BandwidthLimiter::new(0)),
            tracker1,
            cancel1,
            |_, _, _| {},
        )
        .await
        .unwrap();

        let final_path = match paused {
            HttpDownloadOutcome::Paused {
                final_path,
                downloaded_bytes,
                ..
            } => {
                assert!(downloaded_bytes > 0);
                final_path
            }
            HttpDownloadOutcome::Completed { .. } => {
                // If download finished before cancel fired, test still verified completion.
                server.abort();
                return;
            }
        };

        // 2. Mutate file on server with same length & no ETag -> overlap check must detect & restart!
        *current.lock() = payload_v2.clone();

        let job2 = HttpDownloadJob {
            url,
            save_dir: dir.path().to_path_buf(),
            desired_filename: Some("mutable.bin".to_string()),
            existing_final_path: Some(final_path),
            headers: HashMap::new(),
            user_agent: None,
            referer: None,
            cookie: None,
            proxy_override: None,
            split: 4,
            dl_limit: 0,
        };
        let completed = run_http_download(
            job2,
            cfg,
            ProxySettings::default(),
            None,
            Arc::new(HostLimits::new()),
            Arc::new(BandwidthLimiter::new(0)),
            Arc::new(HttpProgressTracker::new(0, 0)),
            CancellationToken::new(),
            |_, _, _| {},
        )
        .await
        .unwrap();

        server.abort();

        match completed {
            HttpDownloadOutcome::Completed { final_path, .. } => {
                assert_eq!(std::fs::read(&final_path).unwrap(), payload_v2);
            }
            HttpDownloadOutcome::Paused { .. } => panic!("expected completed download"),
        }
    }

    #[tokio::test]
    async fn dynamic_work_stealing_rescues_slow_worker() {
        // 2 MiB file across 4 workers; the first range request starting in Q2 is severely throttled
        // (would take ~4s alone). Fast workers dynamically steal its remaining tail so the whole
        // download completes well under 1.5s!
        let payload: Vec<u8> = (0..(2 * 1024 * 1024))
            .map(|i| ((i * 31) % 251) as u8)
            .collect();
        let payload_arc = Arc::new(payload.clone());
        let slowed_once = Arc::new(AtomicBool::new(false));
        let slowed_srv = slowed_once.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let data = payload_arc.clone();
                let slowed = slowed_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let range_hdr = req
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                        .and_then(|l| l.split_once(':'))
                        .map(|(_, v)| v.trim().to_string());

                    if let Some(rh) = range_hdr
                        && let Some(spec) = rh.strip_prefix("bytes=")
                        && let Some((s, e)) = spec.split_once('-')
                        && let (Ok(start), Ok(end)) = (s.parse::<usize>(), e.parse::<usize>())
                    {
                        let end = end.min(data.len() - 1);
                        let slice = &data[start..=end];
                        let header = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                            slice.len(),
                            start,
                            end,
                            data.len()
                        );
                        let _ = stream.write_all(header.as_bytes()).await;

                        // Throttle exactly one large range request heavily.
                        let should_slow = start >= 256 * 1024
                            && slice.len() >= 256 * 1024
                            && !slowed.swap(true, Ordering::SeqCst);
                        if should_slow {
                            for chunk in slice.chunks(8 * 1024) {
                                if stream.write_all(chunk).await.is_err() {
                                    break;
                                }
                                tokio::time::sleep(Duration::from_millis(80)).await;
                            }
                        } else {
                            let _ = stream.write_all(slice).await;
                        }
                        return;
                    }

                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                        data.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    let _ = stream.write_all(&data).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let cfg = DownloadSettings {
            min_split_size: 64 * 1024,
            split: 4,
            ..Default::default()
        };
        let job = HttpDownloadJob {
            url: format!("http://{addr}/steal.bin"),
            save_dir: dir.path().to_path_buf(),
            desired_filename: None,
            existing_final_path: None,
            headers: HashMap::new(),
            user_agent: None,
            referer: None,
            cookie: None,
            proxy_override: None,
            split: 4,
            dl_limit: 0,
        };

        let started = Instant::now();
        let outcome = run_http_download(
            job,
            cfg,
            ProxySettings::default(),
            None,
            Arc::new(HostLimits::new()),
            Arc::new(BandwidthLimiter::new(0)),
            Arc::new(HttpProgressTracker::new(0, 0)),
            CancellationToken::new(),
            |_, _, _| {},
        )
        .await
        .unwrap();
        let elapsed = started.elapsed();

        server.abort();

        assert!(
            elapsed < Duration::from_millis(2000),
            "dynamic work stealing should rescue slow segment quickly; took {elapsed:?}"
        );
        match outcome {
            HttpDownloadOutcome::Completed {
                final_path,
                total_bytes,
                ..
            } => {
                assert_eq!(total_bytes as usize, payload.len());
                assert_eq!(std::fs::read(&final_path).unwrap(), payload);
            }
            HttpDownloadOutcome::Paused { .. } => panic!("expected completed download"),
        }
    }

    #[tokio::test]
    async fn refreshes_expired_redirected_url_mid_download() {
        let payload: Vec<u8> = (0..(1024 * 512)).map(|i| ((i * 17) % 251) as u8).collect();
        let payload_arc = Arc::new(payload.clone());
        let v1_hits = Arc::new(AtomicUsize::new(0));
        let v1_hits_srv = v1_hits.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let data = payload_arc.clone();
                let v1 = v1_hits_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");

                    if path == "/download" {
                        let target = if v1.load(Ordering::SeqCst) >= 1 {
                            "/cdn/v2/file.bin"
                        } else {
                            "/cdn/v1/file.bin"
                        };
                        let resp = format!(
                            "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        return;
                    }

                    if path == "/cdn/v1/file.bin" {
                        let hit = v1.fetch_add(1, Ordering::SeqCst);
                        if hit >= 1 {
                            // Signed v1 link expired!
                            let _ = stream
                                .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                                .await;
                            return;
                        }
                    }

                    let range_hdr = req
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                        .and_then(|l| l.split_once(':'))
                        .map(|(_, v)| v.trim().to_string());

                    if let Some(rh) = range_hdr
                        && let Some(spec) = rh.strip_prefix("bytes=")
                        && let Some((s, e)) = spec.split_once('-')
                        && let (Ok(start), Ok(end)) = (s.parse::<usize>(), e.parse::<usize>())
                    {
                        let end = end.min(data.len() - 1);
                        let slice = &data[start..=end];
                        let header = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nAccept-Ranges: bytes\r\nETag: \"same\"\r\nConnection: close\r\n\r\n",
                            slice.len(),
                            start,
                            end,
                            data.len()
                        );
                        let _ = stream.write_all(header.as_bytes()).await;
                        let _ = stream.write_all(slice).await;
                        return;
                    }

                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nETag: \"same\"\r\nConnection: close\r\n\r\n",
                        data.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    // Stream first segment slowly so v1 range hits trigger 403 and refresh to v2.
                    for chunk in data.chunks(16 * 1024) {
                        if stream.write_all(chunk).await.is_err() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let cfg = DownloadSettings {
            min_split_size: 64 * 1024,
            split: 4,
            ..Default::default()
        };
        let job = HttpDownloadJob {
            url: format!("http://{addr}/download"),
            save_dir: dir.path().to_path_buf(),
            desired_filename: Some("refreshed.bin".to_string()),
            existing_final_path: None,
            headers: HashMap::new(),
            user_agent: None,
            referer: None,
            cookie: None,
            proxy_override: None,
            split: 4,
            dl_limit: 0,
        };

        let outcome = run_http_download(
            job,
            cfg,
            ProxySettings::default(),
            None,
            Arc::new(HostLimits::new()),
            Arc::new(BandwidthLimiter::new(0)),
            Arc::new(HttpProgressTracker::new(0, 0)),
            CancellationToken::new(),
            |_, _, _| {},
        )
        .await
        .unwrap();

        server.abort();

        match outcome {
            HttpDownloadOutcome::Completed {
                final_path,
                total_bytes,
                ..
            } => {
                assert_eq!(total_bytes as usize, payload.len());
                assert_eq!(std::fs::read(&final_path).unwrap(), payload);
            }
            HttpDownloadOutcome::Paused { .. } => panic!("expected completed download"),
        }
    }

    #[tokio::test]
    async fn streams_unknown_content_length_in_single_request() {
        let payload: Vec<u8> = (0..(1024 * 300)).map(|i| ((i * 5) % 251) as u8).collect();
        let payload_arc = Arc::new(payload.clone());
        let requests = Arc::new(AtomicUsize::new(0));
        let req_srv = requests.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let data = payload_arc.clone();
                let count = req_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    if stream.read(&mut buf).await.is_err() {
                        return;
                    }
                    count.fetch_add(1, Ordering::SeqCst);
                    // No Content-Length: close-delimited single stream.
                    let header = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(header.as_bytes()).await;
                    let _ = stream.write_all(&data).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let job = HttpDownloadJob {
            url: format!("http://{addr}/stream.bin"),
            save_dir: dir.path().to_path_buf(),
            desired_filename: None,
            existing_final_path: None,
            headers: HashMap::new(),
            user_agent: None,
            referer: None,
            cookie: None,
            proxy_override: None,
            split: 8,
            dl_limit: 0,
        };

        let outcome = run_http_download(
            job,
            DownloadSettings::default(),
            ProxySettings::default(),
            None,
            Arc::new(HostLimits::new()),
            Arc::new(BandwidthLimiter::new(0)),
            Arc::new(HttpProgressTracker::new(0, 0)),
            CancellationToken::new(),
            |_, _, _| {},
        )
        .await
        .unwrap();

        server.abort();

        assert_eq!(
            requests.load(Ordering::SeqCst),
            1,
            "unknown-length download must reuse the initial GET with zero extra requests"
        );
        match outcome {
            HttpDownloadOutcome::Completed {
                final_path,
                total_bytes,
                ..
            } => {
                assert_eq!(total_bytes as usize, payload.len());
                assert_eq!(std::fs::read(&final_path).unwrap(), payload);
            }
            HttpDownloadOutcome::Paused { .. } => panic!("expected completed download"),
        }
    }

    #[tokio::test]
    async fn high_throughput_multi_segment_integrity_16mib() {
        let payload: Vec<u8> = (0usize..(16 * 1024 * 1024))
            .map(|i| ((i.wrapping_mul(131) ^ (i >> 8)) & 0xff) as u8)
            .collect();
        let payload_arc = Arc::new(payload.clone());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let data = payload_arc.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let range_hdr = req
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                        .and_then(|l| l.split_once(':'))
                        .map(|(_, v)| v.trim().to_string());

                    if let Some(rh) = range_hdr
                        && let Some(spec) = rh.strip_prefix("bytes=")
                        && let Some((s, e)) = spec.split_once('-')
                        && let (Ok(start), Ok(end)) = (s.parse::<usize>(), e.parse::<usize>())
                    {
                        let end = end.min(data.len() - 1);
                        let slice = &data[start..=end];
                        let header = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                            slice.len(),
                            start,
                            end,
                            data.len()
                        );
                        let _ = stream.write_all(header.as_bytes()).await;
                        let _ = stream.write_all(slice).await;
                        return;
                    }

                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                        data.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    let _ = stream.write_all(&data).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let job = HttpDownloadJob {
            url: format!("http://{addr}/big16m.bin"),
            save_dir: dir.path().to_path_buf(),
            desired_filename: None,
            existing_final_path: None,
            headers: HashMap::new(),
            user_agent: None,
            referer: None,
            cookie: None,
            proxy_override: None,
            split: 8,
            dl_limit: 0,
        };

        let outcome = run_http_download(
            job,
            DownloadSettings::default(),
            ProxySettings::default(),
            None,
            Arc::new(HostLimits::new()),
            Arc::new(BandwidthLimiter::new(0)),
            Arc::new(HttpProgressTracker::new(0, 0)),
            CancellationToken::new(),
            |_, _, _| {},
        )
        .await
        .unwrap();

        server.abort();

        match outcome {
            HttpDownloadOutcome::Completed {
                final_path,
                total_bytes,
                ..
            } => {
                assert_eq!(total_bytes as usize, payload.len());
                assert_eq!(std::fs::read(&final_path).unwrap(), payload);
            }
            HttpDownloadOutcome::Paused { .. } => panic!("expected completed download"),
        }
    }
}
