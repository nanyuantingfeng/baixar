//! Pure Rust multi-segment resumable HTTP/HTTPS download engine (`reqwest` + `tokio`).

use std::collections::HashMap;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{
    CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, COOKIE, ETAG, HeaderMap, HeaderName,
    HeaderValue, LAST_MODIFIED, RANGE, REFERER, USER_AGENT,
};
use reqwest::{Client, Proxy, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncSeekExt, AsyncWriteExt, BufWriter};
use tokio_util::sync::CancellationToken;

/// Buffered disk write size per HTTP segment worker (minimizes Tokio blocking-pool dispatches).
const SEGMENT_WRITE_BUF_BYTES: usize = 256 * 1024;
/// Buffered disk write size for single-stream HTTP downloads.
const SINGLE_STREAM_WRITE_BUF_BYTES: usize = 512 * 1024;
use tracing::{debug, warn};
use url::Url;

use crate::error::{CoreError, CoreResult, DownloadErrorCode};
use crate::sanitize::{incomplete_path, part_state_path, pick_unique_filename, sanitize_filename};
use crate::settings::{DownloadSettings, ProxySettings};
use crate::speed_limit::BandwidthLimiter;

#[derive(Debug, Clone)]
pub struct HttpProbeResult {
    pub final_url: String,
    pub total_bytes: u64,
    pub accept_ranges: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub suggested_filename: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SegmentCheckpoint {
    start: u64,
    end: u64,
    downloaded: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PartStateFile {
    url: String,
    total_bytes: u64,
    etag: Option<String>,
    segments: Vec<SegmentCheckpoint>,
}

#[derive(Serialize)]
struct PartStateRef<'a> {
    url: &'a str,
    total_bytes: u64,
    etag: Option<&'a str>,
    segments: &'a [SegmentCheckpoint],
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

pub fn build_http_client(
    download_cfg: &DownloadSettings,
    global_proxy: &ProxySettings,
    proxy_override: Option<&str>,
) -> CoreResult<Client> {
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(download_cfg.connect_timeout_secs))
        .read_timeout(Duration::from_secs(download_cfg.socket_timeout_secs))
        .tcp_nodelay(true)
        .pool_max_idle_per_host(32)
        .pool_idle_timeout(Duration::from_secs(90))
        .redirect(reqwest::redirect::Policy::limited(10))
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

fn build_request_headers(
    job: &HttpDownloadJob,
    download_cfg: &DownloadSettings,
) -> HeaderMap {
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
        accept_ranges = resp
            .headers()
            .get(reqwest::header::ACCEPT_RANGES)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.eq_ignore_ascii_case("bytes"))
            .unwrap_or(false);
        etag = header_string(resp.headers(), &ETAG);
        last_modified = header_string(resp.headers(), &LAST_MODIFIED);
        content_disp_name = parse_content_disposition_filename(resp.headers());
    }

    // Fallback probe via GET Range: bytes=0-0 when HEAD was rejected or incomplete.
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
            if let Some(total) = parse_content_range_total(resp.headers()) {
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
    global_limiter: Arc<BandwidthLimiter>,
    tracker: Arc<HttpProgressTracker>,
    cancel: CancellationToken,
    on_filename_resolved: impl FnOnce(String, PathBuf, u64) + Send,
) -> CoreResult<HttpDownloadOutcome> {
    tokio::fs::create_dir_all(&job.save_dir).await?;
    let has_proxy_override = job
        .proxy_override
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let client = match (shared_client, has_proxy_override) {
        (Some(c), false) => c,
        _ => build_http_client(&download_cfg, &global_proxy, job.proxy_override.as_deref())?,
    };

    let probe = tokio::select! {
        _ = cancel.cancelled() => {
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
        res = probe_http(&client, &job, &download_cfg) => res?,
    };

    let (filename, final_path) = if let Some(existing) = job.existing_final_path.clone() {
        let name = existing
            .file_name()
            .and_then(|s| s.to_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| probe.suggested_filename.clone());
        (name, existing)
    } else {
        let unique = pick_unique_filename(&job.save_dir, &probe.suggested_filename);
        let path = job.save_dir.join(&unique);
        (unique, path)
    };

    tracker.total_bytes.store(probe.total_bytes, Ordering::Relaxed);
    on_filename_resolved(filename.clone(), final_path.clone(), probe.total_bytes);

    let staging_path = incomplete_path(&final_path);
    let state_path = part_state_path(&final_path);

    let task_limiter = if job.dl_limit > 0 {
        Some(Arc::new(BandwidthLimiter::new(job.dl_limit)))
    } else {
        None
    };

    let headers = build_request_headers(&job, &download_cfg);

    let use_segmented = probe.accept_ranges && probe.total_bytes > 0;
    if use_segmented {
        let outcome = run_segmented_download(
            &client,
            &probe,
            &staging_path,
            &state_path,
            &final_path,
            &filename,
            &headers,
            &download_cfg,
            job.split,
            global_limiter,
            task_limiter,
            tracker,
            cancel,
        )
        .await?;
        Ok(outcome)
    } else {
        let outcome = run_single_stream_download(
            &client,
            &probe,
            &staging_path,
            &final_path,
            &filename,
            &headers,
            &download_cfg,
            global_limiter,
            task_limiter,
            tracker,
            cancel,
        )
        .await?;
        Ok(outcome)
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_segmented_download(
    client: &Client,
    probe: &HttpProbeResult,
    staging_path: &Path,
    state_path: &Path,
    final_path: &Path,
    filename: &str,
    headers: &HeaderMap,
    download_cfg: &DownloadSettings,
    requested_split: u32,
    global_limiter: Arc<BandwidthLimiter>,
    task_limiter: Option<Arc<BandwidthLimiter>>,
    tracker: Arc<HttpProgressTracker>,
    cancel: CancellationToken,
) -> CoreResult<HttpDownloadOutcome> {
    let mut part_state = load_resumable_state_async(state_path, staging_path, probe)
        .await
        .unwrap_or_else(|| {
            let split_count = compute_split_count(
                probe.total_bytes,
                requested_split.max(1),
                download_cfg.min_split_size,
            );
            PartStateFile {
                url: probe.final_url.clone(),
                total_bytes: probe.total_bytes,
                etag: probe.etag.clone(),
                segments: make_segments(probe.total_bytes, split_count),
            }
        });

    // Ensure staging file exists and has the target length.
    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(staging_path)
        .await?;
    let current_len = file.metadata().await?.len();
    if current_len != probe.total_bytes {
        file.set_len(probe.total_bytes).await?;
    }
    drop(file);

    let initial_downloaded: u64 = part_state.segments.iter().map(|s| s.downloaded).sum();
    tracker
        .downloaded_bytes
        .store(initial_downloaded, Ordering::Relaxed);
    save_part_state_async(state_path, &part_state).await?;

    let segment_progress: Vec<Arc<AtomicU64>> = part_state
        .segments
        .iter()
        .map(|s| Arc::new(AtomicU64::new(s.downloaded)))
        .collect();

    // Periodic async checkpoint task so hard crashes still resume cleanly without blocking Tokio workers.
    let checkpoint_cancel = cancel.child_token();
    let checkpoint_task = {
        let state_path = state_path.to_path_buf();
        let url = probe.final_url.clone();
        let etag = probe.etag.clone();
        let total_bytes = probe.total_bytes;
        let ranges: Vec<(u64, u64)> = part_state.segments.iter().map(|s| (s.start, s.end)).collect();
        let progress_arcs = segment_progress.clone();
        let token = checkpoint_cancel.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(2));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // Skip immediate t=0 tick since initial part state was just persisted above.
            interval.tick().await;
            let mut last_saved_total = initial_downloaded;
            let mut segments_buf: Vec<SegmentCheckpoint> = ranges
                .iter()
                .map(|&(start, end)| SegmentCheckpoint {
                    start,
                    end,
                    downloaded: 0,
                })
                .collect();
            loop {
                tokio::select! {
                    _ = token.cancelled() => break,
                    _ = interval.tick() => {
                        let mut cur_total = 0u64;
                        for (seg, done) in segments_buf.iter_mut().zip(progress_arcs.iter()) {
                            let d = done.load(Ordering::Relaxed);
                            seg.downloaded = d;
                            cur_total = cur_total.saturating_add(d);
                        }
                        if cur_total == last_saved_total {
                            continue;
                        }
                        last_saved_total = cur_total;
                        let snapshot = PartStateRef {
                            url: &url,
                            total_bytes,
                            etag: etag.as_deref(),
                            segments: &segments_buf,
                        };
                        let _ = save_part_state_ref_async(&state_path, &snapshot).await;
                    }
                }
            }
        })
    };

    let worker_cancel = cancel.child_token();
    let mut join_set = tokio::task::JoinSet::new();
    for (idx, seg) in part_state.segments.iter().enumerate() {
        let seg_len = seg.end - seg.start + 1;
        if seg.downloaded >= seg_len {
            continue;
        }
        let client = client.clone();
        let url = probe.final_url.clone();
        let staging = staging_path.to_path_buf();
        let headers = headers.clone();
        let global_limiter = global_limiter.clone();
        let task_limiter = task_limiter.clone();
        let tracker = tracker.clone();
        let seg_done = segment_progress[idx].clone();
        let token = worker_cancel.clone();
        let start = seg.start;
        let end = seg.end;
        let max_tries = download_cfg.max_tries;
        let retry_wait_secs = download_cfg.retry_wait_secs;

        join_set.spawn(async move {
            download_segment_with_retry(
                client,
                url,
                staging,
                headers,
                start,
                end,
                seg_done,
                tracker,
                global_limiter,
                task_limiter,
                token,
                max_tries,
                retry_wait_secs,
            )
            .await
        });
    }

    let mut first_error: Option<CoreError> = None;
    while let Some(res) = join_set.join_next().await {
        match res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                if first_error.is_none() {
                    first_error = Some(err);
                    worker_cancel.cancel();
                }
            }
            Err(join_err) => {
                if first_error.is_none() {
                    first_error = Some(CoreError::Download {
                        code: DownloadErrorCode::DlUnknown,
                        message: format!("worker panicked: {join_err}"),
                    });
                    worker_cancel.cancel();
                }
            }
        }
    }

    checkpoint_cancel.cancel();
    let _ = checkpoint_task.await;
    tracker.active_connections.store(0, Ordering::Relaxed);

    // Sync latest segment checkpoints to disk.
    for (seg, arc) in part_state.segments.iter_mut().zip(segment_progress.iter()) {
        seg.downloaded = arc.load(Ordering::Relaxed);
    }
    let total_downloaded: u64 = part_state.segments.iter().map(|s| s.downloaded).sum();
    tracker
        .downloaded_bytes
        .store(total_downloaded, Ordering::Relaxed);

    if cancel.is_cancelled() {
        let _ = save_part_state_async(state_path, &part_state).await;
        return Ok(HttpDownloadOutcome::Paused {
            final_path: final_path.to_path_buf(),
            filename: filename.to_string(),
            total_bytes: probe.total_bytes,
            downloaded_bytes: total_downloaded,
        });
    }

    if let Some(err) = first_error {
        let _ = save_part_state_async(state_path, &part_state).await;
        return Err(err);
    }

    // Finalize: atomically promote `.baixar` -> final path and remove part state.
    if final_path.exists() {
        let _ = tokio::fs::remove_file(final_path).await;
    }
    tokio::fs::rename(staging_path, final_path).await?;
    let _ = tokio::fs::remove_file(state_path).await;

    Ok(HttpDownloadOutcome::Completed {
        final_path: final_path.to_path_buf(),
        filename: filename.to_string(),
        total_bytes: probe.total_bytes,
    })
}

#[allow(clippy::too_many_arguments)]
async fn download_segment_with_retry(
    client: Client,
    url: String,
    staging_path: PathBuf,
    headers: HeaderMap,
    start: u64,
    end: u64,
    seg_done: Arc<AtomicU64>,
    tracker: Arc<HttpProgressTracker>,
    global_limiter: Arc<BandwidthLimiter>,
    task_limiter: Option<Arc<BandwidthLimiter>>,
    cancel: CancellationToken,
    max_tries: u32,
    retry_wait_secs: u64,
) -> CoreResult<()> {
    let seg_len = end - start + 1;
    let mut attempt = 0u32;

    loop {
        let already = seg_done.load(Ordering::Relaxed);
        if already >= seg_len {
            return Ok(());
        }
        if cancel.is_cancelled() {
            return Ok(());
        }

        let current_offset = start + already;
        let res = download_segment_once(
            &client,
            &url,
            &staging_path,
            &headers,
            current_offset,
            end,
            &seg_done,
            &tracker,
            &global_limiter,
            task_limiter.as_deref(),
            &cancel,
        )
        .await;

        match res {
            Ok(()) => return Ok(()),
            Err(err) => {
                if cancel.is_cancelled() {
                    return Ok(());
                }
                attempt += 1;
                let retryable = is_retryable_error(&err);
                if !retryable || attempt >= max_tries {
                    return Err(err);
                }
                let backoff = Duration::from_secs((retry_wait_secs * u64::from(attempt)).min(30));
                debug!(
                    url = %url,
                    attempt,
                    ?backoff,
                    "retrying HTTP segment after error: {err}"
                );
                tokio::select! {
                    _ = cancel.cancelled() => return Ok(()),
                    _ = tokio::time::sleep(backoff) => {}
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn download_segment_once(
    client: &Client,
    url: &str,
    staging_path: &Path,
    headers: &HeaderMap,
    offset: u64,
    end: u64,
    seg_done: &AtomicU64,
    tracker: &HttpProgressTracker,
    global_limiter: &BandwidthLimiter,
    task_limiter: Option<&BandwidthLimiter>,
    cancel: &CancellationToken,
) -> CoreResult<()> {
    let mut req_headers = headers.clone();
    let range_val = format!("bytes={offset}-{end}");
    req_headers.insert(
        RANGE,
        HeaderValue::from_str(&range_val).expect("valid range header"),
    );

    tracker.active_connections.fetch_add(1, Ordering::Relaxed);
    struct ConnGuard<'a>(&'a AtomicU32);
    impl Drop for ConnGuard<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::Relaxed);
        }
    }
    let _guard = ConnGuard(&tracker.active_connections);

    let resp = tokio::select! {
        _ = cancel.cancelled() => return Ok(()),
        r = client.get(url).headers(req_headers).send() => r.map_err(classify_reqwest_error)?,
    };

    let status = resp.status();
    if status != StatusCode::PARTIAL_CONTENT && !(offset == 0 && status == StatusCode::OK) {
        return Err(classify_http_status(status));
    }

    let mut raw_file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(staging_path)
        .await?;
    raw_file.seek(SeekFrom::Start(offset)).await?;
    let mut file = BufWriter::with_capacity(SEGMENT_WRITE_BUF_BYTES, raw_file);

    let mut remaining = end - offset + 1;
    let mut stream = resp.bytes_stream();

    while remaining > 0 {
        let next_chunk = tokio::select! {
            _ = cancel.cancelled() => {
                file.flush().await?;
                return Ok(());
            }
            item = stream.next() => item,
        };

        let Some(chunk_res) = next_chunk else {
            let _ = file.flush().await;
            return Err(CoreError::Download {
                code: DownloadErrorCode::DlNetworkError,
                message: "unexpected EOF before segment end".to_string(),
            });
        };
        let chunk = match chunk_res {
            Ok(c) => c,
            Err(e) => {
                let _ = file.flush().await;
                return Err(classify_reqwest_error(e));
            }
        };
        let take = (chunk.len() as u64).min(remaining) as usize;
        if take == 0 {
            continue;
        }

        if !global_limiter.acquire_cancellable(take, cancel).await {
            file.flush().await?;
            return Ok(());
        }
        if let Some(lim) = task_limiter
            && !lim.acquire_cancellable(take, cancel).await
        {
            file.flush().await?;
            return Ok(());
        }

        file.write_all(&chunk[..take]).await.map_err(classify_io_error)?;
        remaining -= take as u64;
        seg_done.fetch_add(take as u64, Ordering::Relaxed);
        tracker
            .downloaded_bytes
            .fetch_add(take as u64, Ordering::Relaxed);
    }

    file.flush().await.map_err(classify_io_error)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_single_stream_download(
    client: &Client,
    probe: &HttpProbeResult,
    staging_path: &Path,
    final_path: &Path,
    filename: &str,
    headers: &HeaderMap,
    download_cfg: &DownloadSettings,
    global_limiter: Arc<BandwidthLimiter>,
    task_limiter: Option<Arc<BandwidthLimiter>>,
    tracker: Arc<HttpProgressTracker>,
    cancel: CancellationToken,
) -> CoreResult<HttpDownloadOutcome> {
    let mut attempt = 0u32;
    loop {
        tracker.downloaded_bytes.store(0, Ordering::Relaxed);
        tracker.active_connections.store(1, Ordering::Relaxed);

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
            r = client.get(&probe.final_url).headers(headers.clone()).send() => r,
        };

        let resp = match resp_res {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                tracker.active_connections.store(0, Ordering::Relaxed);
                let err = classify_http_status(r.status());
                attempt += 1;
                if !is_retryable_error(&err) || attempt >= download_cfg.max_tries {
                    return Err(err);
                }
                tokio::select! {
                    _ = cancel.cancelled() => {
                        return Ok(HttpDownloadOutcome::Paused {
                            final_path: final_path.to_path_buf(),
                            filename: filename.to_string(),
                            total_bytes: tracker.total_bytes.load(Ordering::Relaxed),
                            downloaded_bytes: 0,
                        });
                    }
                    _ = tokio::time::sleep(Duration::from_secs(download_cfg.retry_wait_secs)) => {}
                }
                continue;
            }
            Err(e) => {
                tracker.active_connections.store(0, Ordering::Relaxed);
                let err = classify_reqwest_error(e);
                attempt += 1;
                if !is_retryable_error(&err) || attempt >= download_cfg.max_tries {
                    return Err(err);
                }
                tokio::select! {
                    _ = cancel.cancelled() => {
                        return Ok(HttpDownloadOutcome::Paused {
                            final_path: final_path.to_path_buf(),
                            filename: filename.to_string(),
                            total_bytes: tracker.total_bytes.load(Ordering::Relaxed),
                            downloaded_bytes: 0,
                        });
                    }
                    _ = tokio::time::sleep(Duration::from_secs(download_cfg.retry_wait_secs)) => {}
                }
                continue;
            }
        };

        if let Some(len) = parse_content_length(resp.headers()) {
            tracker.total_bytes.store(len, Ordering::Relaxed);
        }

        let raw_file = tokio::fs::File::create(staging_path).await?;
        let mut file = BufWriter::with_capacity(SINGLE_STREAM_WRITE_BUF_BYTES, raw_file);
        let mut stream = resp.bytes_stream();
        let mut downloaded = 0u64;
        let mut stream_err: Option<CoreError> = None;

        loop {
            let next_item = tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = file.flush().await;
                    tracker.active_connections.store(0, Ordering::Relaxed);
                    return Ok(HttpDownloadOutcome::Paused {
                        final_path: final_path.to_path_buf(),
                        filename: filename.to_string(),
                        total_bytes: tracker.total_bytes.load(Ordering::Relaxed),
                        downloaded_bytes: downloaded,
                    });
                }
                item = stream.next() => item,
            };

            match next_item {
                Some(Ok(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    if !global_limiter.acquire_cancellable(chunk.len(), &cancel).await {
                        let _ = file.flush().await;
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
                        let _ = file.flush().await;
                        tracker.active_connections.store(0, Ordering::Relaxed);
                        return Ok(HttpDownloadOutcome::Paused {
                            final_path: final_path.to_path_buf(),
                            filename: filename.to_string(),
                            total_bytes: tracker.total_bytes.load(Ordering::Relaxed),
                            downloaded_bytes: downloaded,
                        });
                    }
                    file.write_all(&chunk).await.map_err(classify_io_error)?;
                    downloaded += chunk.len() as u64;
                    tracker
                        .downloaded_bytes
                        .store(downloaded, Ordering::Relaxed);
                }
                Some(Err(e)) => {
                    stream_err = Some(classify_reqwest_error(e));
                    break;
                }
                None => break,
            }
        }

        tracker.active_connections.store(0, Ordering::Relaxed);

        if let Some(err) = stream_err {
            attempt += 1;
            if !is_retryable_error(&err) || attempt >= download_cfg.max_tries {
                return Err(err);
            }
            tokio::select! {
                _ = cancel.cancelled() => {
                    return Ok(HttpDownloadOutcome::Paused {
                        final_path: final_path.to_path_buf(),
                        filename: filename.to_string(),
                        total_bytes: tracker.total_bytes.load(Ordering::Relaxed),
                        downloaded_bytes: downloaded,
                    });
                }
                _ = tokio::time::sleep(Duration::from_secs(download_cfg.retry_wait_secs)) => {}
            }
            continue;
        }

        file.flush().await?;
        drop(file);

        let final_total = tracker.total_bytes.load(Ordering::Relaxed).max(downloaded);
        tracker.total_bytes.store(final_total, Ordering::Relaxed);

        if final_path.exists() {
            let _ = tokio::fs::remove_file(final_path).await;
        }
        tokio::fs::rename(staging_path, final_path).await?;
        return Ok(HttpDownloadOutcome::Completed {
            final_path: final_path.to_path_buf(),
            filename: filename.to_string(),
            total_bytes: final_total,
        });
    }
}

fn compute_split_count(total_bytes: u64, requested_split: u32, min_split_size: u64) -> u32 {
    if total_bytes == 0 || requested_split <= 1 {
        return 1;
    }
    let min_chunk = min_split_size.max(256 * 1024);
    let max_by_size = (total_bytes / min_chunk).max(1) as u32;
    requested_split.min(max_by_size).clamp(1, 32)
}

fn make_segments(total_bytes: u64, split: u32) -> Vec<SegmentCheckpoint> {
    let count = u64::from(split.max(1));
    let chunk = total_bytes / count;
    let mut segments = Vec::with_capacity(split as usize);
    let mut start = 0u64;
    for i in 0..count {
        let end = if i + 1 == count {
            total_bytes - 1
        } else {
            start + chunk - 1
        };
        if start <= end {
            segments.push(SegmentCheckpoint {
                start,
                end,
                downloaded: 0,
            });
            start = end + 1;
        }
    }
    segments
}

async fn load_resumable_state_async(
    state_path: &Path,
    staging_path: &Path,
    probe: &HttpProbeResult,
) -> Option<PartStateFile> {
    let raw = tokio::fs::read_to_string(state_path).await.ok()?;
    if tokio::fs::metadata(staging_path).await.is_err() {
        return None;
    }
    let state: PartStateFile = serde_json::from_str(&raw).ok()?;
    if state.total_bytes != probe.total_bytes || state.segments.is_empty() {
        return None;
    }
    if let (Some(a), Some(b)) = (&state.etag, &probe.etag)
        && a != b
    {
        warn!("remote ETag changed; restarting download from scratch");
        return None;
    }
    Some(state)
}

async fn save_part_state_async(state_path: &Path, state: &PartStateFile) -> CoreResult<()> {
    let state_ref = PartStateRef {
        url: &state.url,
        total_bytes: state.total_bytes,
        etag: state.etag.as_deref(),
        segments: &state.segments,
    };
    save_part_state_ref_async(state_path, &state_ref).await
}

async fn save_part_state_ref_async(state_path: &Path, state: &PartStateRef<'_>) -> CoreResult<()> {
    let json = serde_json::to_vec(state)?;
    let tmp = state_path.with_extension("json.tmp");
    tokio::fs::write(&tmp, json).await?;
    tokio::fs::rename(&tmp, state_path).await?;
    Ok(())
}

fn parse_content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

fn parse_content_range_total(headers: &HeaderMap) -> Option<u64> {
    let val = headers.get(CONTENT_RANGE)?.to_str().ok()?;
    let total = val.split('/').nth(1)?.trim();
    if total == "*" {
        return None;
    }
    total.parse::<u64>().ok()
}

fn header_string(headers: &HeaderMap, name: &HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn parse_content_disposition_filename(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(CONTENT_DISPOSITION)?.to_str().ok()?;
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
        message: format!("HTTP {}", status),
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

fn classify_io_error(err: std::io::Error) -> CoreError {
    let msg = err.to_string();
    let code = if err.raw_os_error() == Some(28) || msg.to_lowercase().contains("no space") {
        DownloadErrorCode::DlDiskFull
    } else {
        DownloadErrorCode::DlFileWriteError
    };
    CoreError::Download { code, message: msg }
}

fn is_retryable_error(err: &CoreError) -> bool {
    matches!(
        err,
        CoreError::Download {
            code: DownloadErrorCode::DlNetworkError
                | DownloadErrorCode::DlTimeout
                | DownloadErrorCode::DlServerError,
            ..
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn parses_rfc5987_and_quoted_content_disposition() {
        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment; filename=\"fallback.bin\"; filename*=UTF-8''%E6%B5%8B%E8%AF%95.zip"),
        );
        assert_eq!(
            parse_content_disposition_filename(&headers).as_deref(),
            Some("测试.zip")
        );
    }

    #[test]
    fn computes_segments_covering_exact_byte_range() {
        let segs = make_segments(1000, 3);
        assert_eq!(segs.len(), 3);
        assert_eq!(segs[0].start, 0);
        assert_eq!(segs[2].end, 999);
        let covered: u64 = segs.iter().map(|s| s.end - s.start + 1).sum();
        assert_eq!(covered, 1000);
    }

    #[tokio::test]
    async fn downloads_multi_segment_file_from_local_http_server() {
        let payload: Vec<u8> = (0..(1024 * 600)).map(|i| (i % 251) as u8).collect();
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
                    let first_line = req.lines().next().unwrap_or("");
                    let is_head = first_line.starts_with("HEAD ");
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
                        if !is_head {
                            let _ = stream.write_all(slice).await;
                        }
                        return;
                    }

                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nContent-Disposition: attachment; filename=\"sample.bin\"\r\nConnection: close\r\n\r\n",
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
        let tracker = Arc::new(HttpProgressTracker::new(0, 0));
        let cancel = CancellationToken::new();

        let outcome = run_http_download(
            job,
            cfg,
            ProxySettings::default(),
            None,
            limiter,
            tracker,
            cancel,
            |_, _, _| {},
        )
        .await
        .unwrap();

        server.abort();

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
}
