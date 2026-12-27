//! Localhost HTTP/1.1 JSON RPC & Server-Sent Events (SSE) bridge (`127.0.0.1:<port>`)
//! for browser extension download handoff and real-time progress synchronization.
//!
//! Security model against web-page CSRF / drive-by download attacks:
//! 1. Binds strictly to loopback (`127.0.0.1`).
//! 2. Rejects any request carrying a web `Origin` (`http://`, `https://`, `file://`, `null`);
//!    only extension origins (`chrome-extension://`, `moz-extension://`, `safari-web-extension://`)
//!    or originless local clients are permitted.
//! 3. Requires a non-simple `X-Baixar-Client` header on API calls so browsers always enforce a
//!    CORS `OPTIONS` preflight before any cross-origin request can reach the socket.
//! 4. Supports an optional user-configured shared secret (`X-Baixar-Token`) compared in constant time.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::manager::SnapshotReader;
use crate::model::{CoreSnapshot, CreateHttpTaskRequest, CreateMagnetTaskRequest};

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const REQUEST_IO_TIMEOUT: Duration = Duration::from_secs(5);
const SSE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub enum BrowserTaskSpec {
    Http(CreateHttpTaskRequest),
    Magnet(CreateMagnetTaskRequest),
}

#[derive(Debug, Clone)]
pub enum BrowserRpcAction {
    AddTasks(Vec<BrowserTaskSpec>),
    ClearStopped,
}

#[derive(Debug, Clone)]
pub enum BrowserRpcReply {
    Added(Vec<String>),
    Cleared(usize),
}

pub type BrowserDispatchFn =
    Arc<dyn Fn(BrowserRpcAction) -> oneshot::Receiver<Result<BrowserRpcReply, String>> + Send + Sync>;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RpcDownloadItem {
    pub url: String,
    pub filename: Option<String>,
    pub referer: Option<String>,
    pub cookie: Option<String>,
    pub user_agent: Option<String>,
    pub headers: HashMap<String, String>,
    pub save_dir: Option<String>,
    pub split: Option<u32>,
    pub dl_limit: u64,
    pub start_paused: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct RpcAddPayload {
    pub items: Vec<RpcDownloadItem>,
    pub url: String,
    pub filename: Option<String>,
    pub referer: Option<String>,
    pub cookie: Option<String>,
    pub user_agent: Option<String>,
    pub headers: HashMap<String, String>,
    pub save_dir: Option<String>,
    pub split: Option<u32>,
    pub dl_limit: u64,
    pub start_paused: bool,
}

#[derive(Debug, Serialize)]
struct RpcTaskBrief {
    id: String,
    name: String,
    status: &'static str,
    progress: f64,
    total_bytes: u64,
    downloaded_bytes: u64,
    download_speed: u64,
}

#[derive(Debug, Serialize)]
struct RpcStatusResponse {
    ok: bool,
    app: &'static str,
    version: &'static str,
    revision: u64,
    auth_required: bool,
    active_downloads: usize,
    waiting_downloads: usize,
    stopped_downloads: usize,
    download_speed: u64,
    upload_speed: u64,
    default_save_dir: String,
    recent_tasks: Vec<RpcTaskBrief>,
}

pub struct BrowserRpcServer {
    cancel: CancellationToken,
    local_addr: SocketAddr,
    handle: tokio::task::JoinHandle<()>,
}

impl BrowserRpcServer {
    pub async fn start(
        port: u16,
        token: String,
        snapshot_reader: SnapshotReader,
        dispatch: BrowserDispatchFn,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port)).await?;
        let local_addr = listener.local_addr()?;
        let cancel = CancellationToken::new();
        let loop_cancel = cancel.clone();
        let expected_token = Arc::new(token.trim().to_string());

        info!(%local_addr, "browser extension RPC bridge listening");

        let handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    () = loop_cancel.cancelled() => break,
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _peer)) => {
                                let token = expected_token.clone();
                                let reader = snapshot_reader.clone();
                                let dispatch = dispatch.clone();
                                let conn_cancel = loop_cancel.clone();
                                tokio::spawn(async move {
                                    let _ = serve_connection(
                                        stream,
                                        &token,
                                        &reader,
                                        &dispatch,
                                        conn_cancel,
                                    )
                                    .await;
                                });
                            }
                            Err(err) => {
                                debug!("browser RPC accept error: {err}");
                                tokio::time::sleep(Duration::from_millis(50)).await;
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            cancel,
            local_addr,
            handle,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub async fn stop(self) {
        self.cancel.cancel();
        let _ = tokio::time::timeout(Duration::from_millis(500), self.handle).await;
    }
}

struct ParsedHttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn build_status_json(snap: &CoreSnapshot, auth_required: bool) -> String {
    let stopped_downloads = snap
        .tasks
        .iter()
        .filter(|t| t.status.is_stopped_group())
        .count();

    // Prioritize running/queued tasks if there are many completed items so active transfers
    // are never pushed out of the popup feed, while keeping chronological order within groups.
    let mut recent_tasks = Vec::with_capacity(12);
    for t in snap.tasks.iter() {
        if !t.status.is_stopped_group() && recent_tasks.len() < 12 {
            recent_tasks.push(RpcTaskBrief {
                id: t.id.clone(),
                name: t.name.clone(),
                status: t.status.as_str(),
                progress: t.progress,
                total_bytes: t.total_bytes,
                downloaded_bytes: t.downloaded_bytes,
                download_speed: t.download_speed,
            });
        }
    }
    for t in snap.tasks.iter() {
        if recent_tasks.len() >= 12 {
            break;
        }
        if t.status.is_stopped_group() {
            recent_tasks.push(RpcTaskBrief {
                id: t.id.clone(),
                name: t.name.clone(),
                status: t.status.as_str(),
                progress: t.progress,
                total_bytes: t.total_bytes,
                downloaded_bytes: t.downloaded_bytes,
                download_speed: t.download_speed,
            });
        }
    }

    let payload = RpcStatusResponse {
        ok: true,
        app: "Baixar",
        version: env!("CARGO_PKG_VERSION"),
        revision: snap.revision,
        auth_required,
        active_downloads: snap.stats.active_tasks,
        waiting_downloads: snap.stats.waiting_tasks,
        stopped_downloads,
        download_speed: snap.stats.total_download_speed,
        upload_speed: snap.stats.total_upload_speed,
        default_save_dir: snap.settings.general.default_save_dir.clone(),
        recent_tasks,
    };
    serde_json::to_string(&payload).unwrap_or_else(|_| r#"{"ok":true}"#.into())
}

async fn serve_connection(
    mut stream: TcpStream,
    expected_token: &str,
    snapshot_reader: &SnapshotReader,
    dispatch: &BrowserDispatchFn,
    cancel: CancellationToken,
) -> io::Result<()> {
    let _ = stream.set_nodelay(true);
    let req_opt = tokio::time::timeout(REQUEST_IO_TIMEOUT, read_http_request(&mut stream))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "request read timed out"))??;
    let Some(req) = req_opt else {
        return Ok(());
    };

    let origin = req.headers.get("origin").map(String::as_str);
    let allowed_ext_origin = match validate_origin(origin) {
        Ok(ext_origin) => ext_origin,
        Err(reason) => {
            warn!(?origin, "rejected browser RPC request from disallowed origin: {reason}");
            return write_json_response(
                &mut stream,
                403,
                "Forbidden",
                None,
                r#"{"ok":false,"error":"forbidden_origin"}"#,
            )
            .await;
        }
    };

    if req.method == "OPTIONS" {
        return write_preflight_response(&mut stream, allowed_ext_origin).await;
    }

    if req.method == "GET" && req.path == "/health" {
        let body = format!(
            r#"{{"ok":true,"app":"Baixar","version":"{}","auth_required":{}}}"#,
            env!("CARGO_PKG_VERSION"),
            !expected_token.is_empty()
        );
        return write_json_response(&mut stream, 200, "OK", allowed_ext_origin, &body).await;
    }

    // Require custom extension header on all API endpoints to prevent simple cross-origin probes.
    let has_client_header = req
        .headers
        .get("x-baixar-client")
        .is_some_and(|v| !v.trim().is_empty());
    if !has_client_header {
        return write_json_response(
            &mut stream,
            403,
            "Forbidden",
            allowed_ext_origin,
            r#"{"ok":false,"error":"missing_client_header"}"#,
        )
        .await;
    }

    if !expected_token.is_empty() {
        let supplied = req
            .headers
            .get("x-baixar-token")
            .map(|s| s.trim())
            .unwrap_or("");
        if !constant_time_eq(supplied.as_bytes(), expected_token.as_bytes()) {
            let body = format!(
                r#"{{"ok":false,"error":"unauthorized","auth_required":true,"version":"{}"}}"#,
                env!("CARGO_PKG_VERSION")
            );
            return write_json_response(
                &mut stream,
                401,
                "Unauthorized",
                allowed_ext_origin,
                &body,
            )
            .await;
        }
    }

    let auth_required = !expected_token.is_empty();

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/v1/status") => {
            let snap = snapshot_reader.snapshot();
            let body = build_status_json(&snap, auth_required);
            write_json_response(&mut stream, 200, "OK", allowed_ext_origin, &body).await
        }
        ("GET", "/api/v1/events") => {
            serve_sse_stream(
                &mut stream,
                allowed_ext_origin,
                auth_required,
                snapshot_reader,
                cancel,
            )
            .await
        }
        ("POST", "/api/v1/clear-stopped") => {
            let rx = dispatch(BrowserRpcAction::ClearStopped);
            match tokio::time::timeout(REQUEST_IO_TIMEOUT, rx).await {
                Ok(Ok(Ok(BrowserRpcReply::Cleared(cleared)))) => {
                    let body = serde_json::json!({
                        "ok": true,
                        "cleared": cleared
                    })
                    .to_string();
                    write_json_response(&mut stream, 200, "OK", allowed_ext_origin, &body).await
                }
                Ok(Ok(Ok(_))) => {
                    write_json_response(
                        &mut stream,
                        200,
                        "OK",
                        allowed_ext_origin,
                        r#"{"ok":true,"cleared":0}"#,
                    )
                    .await
                }
                Ok(Ok(Err(err))) => {
                    let body = serde_json::json!({ "ok": false, "error": err }).to_string();
                    write_json_response(
                        &mut stream,
                        503,
                        "Service Unavailable",
                        allowed_ext_origin,
                        &body,
                    )
                    .await
                }
                _ => {
                    write_json_response(
                        &mut stream,
                        503,
                        "Service Unavailable",
                        allowed_ext_origin,
                        r#"{"ok":false,"error":"core_shutting_down"}"#,
                    )
                    .await
                }
            }
        }
        ("POST", "/api/v1/downloads") => {
            let parsed: RpcAddPayload = match serde_json::from_slice(&req.body) {
                Ok(p) => p,
                Err(err) => {
                    let body = serde_json::json!({
                        "ok": false,
                        "error": format!("invalid_json: {err}")
                    })
                    .to_string();
                    return write_json_response(
                        &mut stream,
                        400,
                        "Bad Request",
                        allowed_ext_origin,
                        &body,
                    )
                    .await;
                }
            };

            let raw_items = if !parsed.items.is_empty() {
                parsed.items
            } else {
                vec![RpcDownloadItem {
                    url: parsed.url,
                    filename: parsed.filename,
                    referer: parsed.referer,
                    cookie: parsed.cookie,
                    user_agent: parsed.user_agent,
                    headers: parsed.headers,
                    save_dir: parsed.save_dir,
                    split: parsed.split,
                    dl_limit: parsed.dl_limit,
                    start_paused: parsed.start_paused,
                }]
            };

            let mut specs = Vec::with_capacity(raw_items.len());
            for item in raw_items {
                match item_to_spec(item) {
                    Ok(spec) => specs.push(spec),
                    Err(msg) => {
                        let body = serde_json::json!({
                            "ok": false,
                            "error": msg
                        })
                        .to_string();
                        return write_json_response(
                            &mut stream,
                            400,
                            "Bad Request",
                            allowed_ext_origin,
                            &body,
                        )
                        .await;
                    }
                }
            }

            if specs.is_empty() {
                return write_json_response(
                    &mut stream,
                    400,
                    "Bad Request",
                    allowed_ext_origin,
                    r#"{"ok":false,"error":"empty_items"}"#,
                )
                .await;
            }

            let rx = dispatch(BrowserRpcAction::AddTasks(specs));
            match tokio::time::timeout(REQUEST_IO_TIMEOUT, rx).await {
                Ok(Ok(Ok(BrowserRpcReply::Added(task_ids)))) => {
                    let body = serde_json::json!({
                        "ok": true,
                        "accepted": task_ids.len(),
                        "task_ids": task_ids
                    })
                    .to_string();
                    write_json_response(&mut stream, 200, "OK", allowed_ext_origin, &body).await
                }
                Ok(Ok(Ok(_))) => {
                    write_json_response(
                        &mut stream,
                        200,
                        "OK",
                        allowed_ext_origin,
                        r#"{"ok":true,"accepted":0,"task_ids":[]}"#,
                    )
                    .await
                }
                Ok(Ok(Err(err))) => {
                    let body = serde_json::json!({
                        "ok": false,
                        "error": err
                    })
                    .to_string();
                    write_json_response(
                        &mut stream,
                        503,
                        "Service Unavailable",
                        allowed_ext_origin,
                        &body,
                    )
                    .await
                }
                _ => {
                    write_json_response(
                        &mut stream,
                        503,
                        "Service Unavailable",
                        allowed_ext_origin,
                        r#"{"ok":false,"error":"core_shutting_down"}"#,
                    )
                    .await
                }
            }
        }
        _ => {
            write_json_response(
                &mut stream,
                404,
                "Not Found",
                allowed_ext_origin,
                r#"{"ok":false,"error":"not_found"}"#,
            )
            .await
        }
    }
}

async fn serve_sse_stream(
    stream: &mut TcpStream,
    allowed_origin: Option<&str>,
    auth_required: bool,
    snapshot_reader: &SnapshotReader,
    cancel: CancellationToken,
) -> io::Result<()> {
    let cors = cors_headers(allowed_origin);
    let headers = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: text/event-stream; charset=utf-8\r\n\
         Cache-Control: no-cache, no-store\r\n\
         X-Accel-Buffering: no\r\n\
         {cors}\
         Connection: close\r\n\r\n"
    );
    tokio::time::timeout(REQUEST_IO_TIMEOUT, stream.write_all(headers.as_bytes()))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "sse header write timeout"))??;

    let mut rev_rx = snapshot_reader.subscribe_revisions();
    // Mark current value as seen and push initial snapshot immediately.
    let _ = *rev_rx.borrow_and_update();
    {
        let initial_snap = snapshot_reader.snapshot();
        let json = build_status_json(&initial_snap, auth_required);
        write_sse_frame(stream, &json).await?;
    }

    let mut heartbeat = tokio::time::interval(SSE_HEARTBEAT_INTERVAL);
    heartbeat.tick().await; // consume immediate first tick
    let mut peer_probe = [0u8; 16];

    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => break,
            // Detect peer TCP FIN immediately when the browser popup closes!
            read_res = stream.read(&mut peer_probe) => {
                match read_res {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            changed = rev_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                let snap = snapshot_reader.snapshot();
                let json = build_status_json(&snap, auth_required);
                write_sse_frame(stream, &json).await?;
            }
            _ = heartbeat.tick() => {
                tokio::time::timeout(REQUEST_IO_TIMEOUT, async {
                    stream.write_all(b": ping\n\n").await?;
                    stream.flush().await
                })
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "sse heartbeat timeout"))??;
            }
        }
    }
    Ok(())
}

async fn write_sse_frame(stream: &mut TcpStream, json: &str) -> io::Result<()> {
    let frame = format!("data: {json}\n\n");
    tokio::time::timeout(REQUEST_IO_TIMEOUT, async {
        stream.write_all(frame.as_bytes()).await?;
        stream.flush().await
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "sse frame write timeout"))?
}

fn item_to_spec(item: RpcDownloadItem) -> Result<BrowserTaskSpec, &'static str> {
    let url = item.url.trim();
    if url.is_empty() {
        return Err("empty_url");
    }
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("magnet:?") {
        return Ok(BrowserTaskSpec::Magnet(CreateMagnetTaskRequest {
            magnet_uri: url.to_string(),
            save_dir: clean_opt(item.save_dir),
            start_paused: item.start_paused,
        }));
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let filename = item
            .filename
            .and_then(|f| extract_basename(&f))
            .filter(|f| !f.is_empty());
        return Ok(BrowserTaskSpec::Http(CreateHttpTaskRequest {
            url: url.to_string(),
            save_dir: clean_opt(item.save_dir),
            filename,
            headers: item.headers,
            user_agent: clean_opt(item.user_agent),
            referer: clean_opt(item.referer),
            cookie: clean_opt(item.cookie),
            proxy: None,
            split: item.split,
            dl_limit: item.dl_limit,
            start_paused: item.start_paused,
        }));
    }
    Err("unsupported_url_scheme")
}

fn clean_opt(opt: Option<String>) -> Option<String> {
    opt.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn extract_basename(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let last = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed).trim();
    if last.is_empty() || last == "." || last == ".." {
        None
    } else {
        Some(last.to_string())
    }
}

fn validate_origin(origin: Option<&str>) -> Result<Option<&str>, &'static str> {
    let Some(raw) = origin else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("chrome-extension://")
        || lower.starts_with("moz-extension://")
        || lower.starts_with("safari-web-extension://")
    {
        Ok(Some(trimmed))
    } else {
        Err("non-extension origin is not permitted")
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn read_http_request(stream: &mut TcpStream) -> io::Result<Option<ParsedHttpRequest>> {
    let mut buf = Vec::with_capacity(4096);
    let mut scratch = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find_header_terminator(&buf) {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP header too large",
            ));
        }
        let n = stream.read(&mut scratch).await?;
        if n == 0 {
            if buf.is_empty() {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete HTTP headers",
            ));
        }
        buf.extend_from_slice(&scratch[..n]);
    };

    let header_text = std::str::from_utf8(&buf[..header_end])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF8 HTTP headers"))?;
    let mut lines = header_text.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing request line"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing HTTP method"))?
        .to_ascii_uppercase();
    let raw_target = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing request target"))?;
    let path = raw_target.split('?').next().unwrap_or(raw_target).to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    if headers
        .get("expect")
        .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
    {
        stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await?;
    }

    let content_length = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    if content_length > MAX_BODY_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "HTTP payload exceeds limit",
        ));
    }

    let body_start = header_end + 4;
    let already = buf.len().saturating_sub(body_start);
    let mut body = Vec::with_capacity(content_length);
    if already > 0 {
        let take = already.min(content_length);
        body.extend_from_slice(&buf[body_start..body_start + take]);
    }
    while body.len() < content_length {
        let remaining = content_length - body.len();
        let to_read = remaining.min(scratch.len());
        let n = stream.read(&mut scratch[..to_read]).await?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated HTTP body",
            ));
        }
        body.extend_from_slice(&scratch[..n]);
    }

    Ok(Some(ParsedHttpRequest {
        method,
        path,
        headers,
        body,
    }))
}

fn find_header_terminator(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn cors_headers(allowed_origin: Option<&str>) -> String {
    match allowed_origin {
        Some(origin) => format!(
            "Access-Control-Allow-Origin: {origin}\r\n\
             Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
             Access-Control-Allow-Headers: Content-Type, X-Baixar-Client, X-Baixar-Token\r\n\
             Access-Control-Max-Age: 86400\r\n\
             Vary: Origin\r\n"
        ),
        None => String::new(),
    }
}

async fn write_preflight_response(
    stream: &mut TcpStream,
    allowed_origin: Option<&str>,
) -> io::Result<()> {
    let cors = cors_headers(allowed_origin);
    let resp = format!(
        "HTTP/1.1 204 No Content\r\n\
         {cors}\
         Content-Length: 0\r\n\
         Connection: close\r\n\r\n"
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await
}

async fn write_json_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    allowed_origin: Option<&str>,
    body: &str,
) -> io::Result<()> {
    let cors = cors_headers(allowed_origin);
    let bytes = body.as_bytes();
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: application/json; charset=utf-8\r\n\
         Cache-Control: no-store\r\n\
         {cors}\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        bytes.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(bytes).await?;
    stream.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manager::start_core;
    use crate::model::{CoreCommand, CreateHttpTaskRequest};
    use futures_util::StreamExt;
    use parking_lot::Mutex;

    fn make_mock_dispatch(
        recorded: Arc<Mutex<Vec<BrowserTaskSpec>>>,
    ) -> BrowserDispatchFn {
        Arc::new(move |action| {
            let (tx, rx) = oneshot::channel();
            match action {
                BrowserRpcAction::AddTasks(specs) => {
                    let ids: Vec<String> = (0..specs.len())
                        .map(|idx| format!("task-{}", idx + 1))
                        .collect();
                    recorded.lock().extend(specs);
                    let _ = tx.send(Ok(BrowserRpcReply::Added(ids)));
                }
                BrowserRpcAction::ClearStopped => {
                    let _ = tx.send(Ok(BrowserRpcReply::Cleared(2)));
                }
            }
            rx
        })
    }

    #[test]
    fn origin_validation_blocks_web_pages_and_allows_extensions() {
        assert_eq!(validate_origin(None), Ok(None));
        assert_eq!(
            validate_origin(Some("chrome-extension://abcdefghijklmnopabcdefghijklmnop")),
            Ok(Some("chrome-extension://abcdefghijklmnopabcdefghijklmnop"))
        );
        assert_eq!(
            validate_origin(Some("moz-extension://1234-5678")),
            Ok(Some("moz-extension://1234-5678"))
        );
        assert!(validate_origin(Some("https://evil.example.com")).is_err());
        assert!(validate_origin(Some("http://localhost:3000")).is_err());
        assert!(validate_origin(Some("null")).is_err());
        assert!(validate_origin(Some("file:///tmp/exploit.html")).is_err());
    }

    #[test]
    fn item_to_spec_normalizes_basename_and_detects_magnets() {
        let http = item_to_spec(RpcDownloadItem {
            url: "https://example.com/files/archive.tar.gz".into(),
            filename: Some("/Users/demo/Downloads/custom-archive.tar.gz".into()),
            referer: Some("https://example.com/releases".into()),
            cookie: Some("sid=abc123".into()),
            ..Default::default()
        })
        .unwrap();
        match http {
            BrowserTaskSpec::Http(req) => {
                assert_eq!(req.filename.as_deref(), Some("custom-archive.tar.gz"));
                assert_eq!(req.referer.as_deref(), Some("https://example.com/releases"));
                assert_eq!(req.cookie.as_deref(), Some("sid=abc123"));
            }
            BrowserTaskSpec::Magnet(_) => panic!("expected HTTP spec"),
        }

        let magnet = item_to_spec(RpcDownloadItem {
            url: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Ubuntu".into(),
            ..Default::default()
        })
        .unwrap();
        assert!(matches!(magnet, BrowserTaskSpec::Magnet(_)));

        assert!(
            item_to_spec(RpcDownloadItem {
                url: "blob:https://example.com/1234".into(),
                ..Default::default()
            })
            .is_err()
        );
    }

    #[tokio::test]
    async fn rpc_bridge_accepts_extension_handoff_streams_sse_and_enforces_guards() {
        let dir = tempfile::tempdir().unwrap();
        let core = start_core(Some(dir.path().to_path_buf())).unwrap();
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let server = BrowserRpcServer::start(
            0,
            "s3cr3t-token".into(),
            core.snapshot_reader(),
            make_mock_dispatch(recorded.clone()),
        )
        .await
        .unwrap();
        let base = format!("http://{}", server.local_addr());
        let client = reqwest::Client::new();

        // 1. Web page Origin must be rejected with 403 Forbidden (CSRF defense).
        let csrf_res = client
            .post(format!("{base}/api/v1/downloads"))
            .header("Origin", "https://malicious.site")
            .header("Content-Type", "application/json")
            .header("X-Baixar-Client", "chrome-extension")
            .header("X-Baixar-Token", "s3cr3t-token")
            .body(r#"{"url":"https://example.com/a.zip"}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(csrf_res.status(), 403);

        // 2. Missing X-Baixar-Client must be rejected with 403 Forbidden.
        let no_hdr = client
            .get(format!("{base}/api/v1/status"))
            .header("X-Baixar-Token", "s3cr3t-token")
            .send()
            .await
            .unwrap();
        assert_eq!(no_hdr.status(), 403);

        // 3. Wrong token must be rejected with 401 Unauthorized + auth_required: true.
        let bad_tok = client
            .get(format!("{base}/api/v1/status"))
            .header("Origin", "chrome-extension://ext123")
            .header("X-Baixar-Client", "chrome-extension")
            .header("X-Baixar-Token", "wrong")
            .send()
            .await
            .unwrap();
        assert_eq!(bad_tok.status(), 401);
        let bad_json: serde_json::Value =
            serde_json::from_slice(&bad_tok.bytes().await.unwrap()).unwrap();
        assert_eq!(bad_json["auth_required"], true);

        // 4. Valid Chrome extension status query, clear-stopped, and download handoff succeed.
        let status_res = client
            .get(format!("{base}/api/v1/status"))
            .header("Origin", "chrome-extension://ext123")
            .header("X-Baixar-Client", "chrome-extension")
            .header("X-Baixar-Token", "s3cr3t-token")
            .send()
            .await
            .unwrap();
        assert_eq!(status_res.status(), 200);
        assert_eq!(
            status_res
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("chrome-extension://ext123")
        );

        let clear_res = client
            .post(format!("{base}/api/v1/clear-stopped"))
            .header("Origin", "chrome-extension://ext123")
            .header("X-Baixar-Client", "chrome-extension")
            .header("X-Baixar-Token", "s3cr3t-token")
            .send()
            .await
            .unwrap();
        assert_eq!(clear_res.status(), 200);

        let post_res = client
            .post(format!("{base}/api/v1/downloads"))
            .header("Origin", "chrome-extension://ext123")
            .header("Content-Type", "application/json")
            .header("X-Baixar-Client", "chrome-extension")
            .header("X-Baixar-Token", "s3cr3t-token")
            .body(
                serde_json::to_vec(&serde_json::json!({
                    "url": "https://cdn.example.com/release.dmg",
                    "filename": "release.dmg",
                    "referer": "https://example.com/download",
                    "cookie": "auth=ok",
                    "user_agent": "Mozilla/5.0 Chrome/136.0"
                }))
                .unwrap(),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(post_res.status(), 200);
        let post_json: serde_json::Value =
            serde_json::from_slice(&post_res.bytes().await.unwrap()).unwrap();
        assert_eq!(post_json["ok"], true);
        assert_eq!(post_json["accepted"], 1);
        assert_eq!(recorded.lock().len(), 1);

        // 5. Real-time SSE stream immediately pushes initial snapshot and subsequent updates!
        let sse_res = client
            .get(format!("{base}/api/v1/events"))
            .header("Origin", "chrome-extension://ext123")
            .header("X-Baixar-Client", "chrome-extension")
            .header("X-Baixar-Token", "s3cr3t-token")
            .send()
            .await
            .unwrap();
        assert_eq!(sse_res.status(), 200);
        let mut body_stream = sse_res.bytes_stream();

        let first_chunk = tokio::time::timeout(Duration::from_secs(2), body_stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let first_text = std::str::from_utf8(&first_chunk).unwrap();
        assert!(first_text.starts_with("data: {"));

        // Trigger a snapshot change in CoreRunner and verify SSE pushes it immediately.
        core.send(CoreCommand::AddHttp(CreateHttpTaskRequest {
            url: "https://example.com/paused-demo.bin".into(),
            filename: Some("paused-demo.bin".into()),
            start_paused: true,
            ..Default::default()
        }));

        let second_chunk = tokio::time::timeout(Duration::from_secs(2), body_stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let second_text = std::str::from_utf8(&second_chunk).unwrap();
        assert!(second_text.contains("paused-demo.bin"));

        drop(body_stream);
        server.stop().await;
        core.shutdown_and_wait(Duration::from_secs(2));
    }
}
