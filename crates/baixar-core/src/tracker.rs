//! BitTorrent tracker list synchronization and curation.

use std::collections::HashSet;
use std::time::Duration;

use futures_util::future::join_all;
use reqwest::{Client, Proxy};
use tracing::warn;
use url::Url;

use crate::error::{CoreError, CoreResult};
use crate::model::TrackerEntry;
use crate::settings::{ProxySettings, TrackerSettings};

pub async fn sync_tracker_lists(
    settings: &TrackerSettings,
    proxy_settings: &ProxySettings,
) -> CoreResult<Vec<TrackerEntry>> {
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .user_agent("Baixar/0.1 (Rust)");

    if proxy_settings.apply_to_trackers
        && let Some(proxy_url) = proxy_settings.to_url()
    {
        let proxy = Proxy::all(&proxy_url)
            .map_err(|e| CoreError::InvalidInput(format!("invalid tracker proxy: {e}")))?;
        builder = builder.proxy(proxy);
    }

    let client = builder.build()?;
    let mut seen = HashSet::new();
    let mut entries = Vec::new();

    // Always include user custom trackers first.
    for raw in &settings.custom_trackers {
        if let Some(clean) = normalize_tracker_url(raw)
            && seen.insert(clean.clone())
        {
            entries.push(TrackerEntry {
                url: clean,
                source: "custom".to_string(),
                enabled: true,
            });
        }
    }

    let enabled_sources: Vec<_> = settings.sources.iter().filter(|s| s.enabled).collect();
    let fetches = enabled_sources.into_iter().map(|source| {
        let client = client.clone();
        let url = source.url.clone();
        let label = source.label.clone();
        async move {
            match client.get(&url).send().await {
                Ok(resp) if resp.status().is_success() => match resp.text().await {
                    Ok(body) => Some((label, body)),
                    Err(err) => {
                        warn!(source = %label, error = %err, "failed to read tracker response");
                        None
                    }
                },
                Ok(resp) => {
                    warn!(
                        source = %label,
                        status = %resp.status(),
                        "tracker source returned non-success status"
                    );
                    None
                }
                Err(err) => {
                    warn!(
                        source = %label,
                        error = %err,
                        "failed to fetch tracker source"
                    );
                    None
                }
            }
        }
    });

    for result in join_all(fetches).await.into_iter().flatten() {
        let (label, body) = result;
        if entries.len() >= settings.max_tracker_count {
            break;
        }
        for line in body.lines() {
            if entries.len() >= settings.max_tracker_count {
                break;
            }
            if let Some(clean) = normalize_tracker_url(line)
                && seen.insert(clean.clone())
            {
                entries.push(TrackerEntry {
                    url: clean,
                    source: label.clone(),
                    enabled: true,
                });
            }
        }
    }

    Ok(entries)
}

fn normalize_tracker_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    match parsed.scheme() {
        "http" | "https" | "udp" | "ws" | "wss" => Some(parsed.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_valid_tracker_urls() {
        assert_eq!(
            normalize_tracker_url("  udp://tracker.opentrackr.org:1337/announce  ").as_deref(),
            Some("udp://tracker.opentrackr.org:1337/announce")
        );
        assert_eq!(normalize_tracker_url("# comment"), None);
        assert_eq!(normalize_tracker_url("ftp://bad.example/announce"), None);
    }
}
