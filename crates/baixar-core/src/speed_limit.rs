//! Speed limit scheduling policy and async token-bucket bandwidth limiter.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use chrono::{Datelike, Local, Timelike};
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

use crate::model::SpeedLimitState;
use crate::settings::{SpeedLimitProfile, SpeedLimitReason, SpeedLimitSchedule, SpeedLimitSettings, TurtleMode};

/// Smallest non-zero cap (0 means unlimited).
pub fn min_cap(values: &[u64]) -> u64 {
    let mut min = 0u64;
    for &v in values {
        if v == 0 {
            continue;
        }
        if min == 0 || v < min {
            min = v;
        }
    }
    min
}

fn parse_hhmm(hhmm: &str) -> Option<u32> {
    let (h, m) = hhmm.split_once(':')?;
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    if h < 24 && m < 60 {
        Some(h * 60 + m)
    } else {
        None
    }
}

pub fn within_schedule_window(
    weekday_sun0: u8,
    minutes_since_midnight: u32,
    schedule: &SpeedLimitSchedule,
) -> bool {
    if !schedule.days.is_empty() && !schedule.days.contains(&weekday_sun0) {
        return false;
    }
    let Some(from) = parse_hhmm(&schedule.from) else {
        return false;
    };
    let Some(to) = parse_hhmm(&schedule.to) else {
        return false;
    };
    if from == to {
        return false;
    }
    if from < to {
        minutes_since_midnight >= from && minutes_since_midnight < to
    } else {
        minutes_since_midnight >= from || minutes_since_midnight < to
    }
}

pub fn compute_effective_limits_at(
    settings: &SpeedLimitSettings,
    weekday_sun0: u8,
    minutes_since_midnight: u32,
) -> SpeedLimitState {
    let low_speed = SpeedLimitProfile {
        download: if settings.alt.download > 0 {
            settings.alt.download
        } else {
            settings.base.download
        },
        upload: if settings.alt.upload > 0 {
            settings.alt.upload
        } else {
            settings.base.upload
        },
    };

    match settings.turtle {
        TurtleMode::Off => {
            let reason = if settings.base.download > 0 || settings.base.upload > 0 {
                SpeedLimitReason::Base
            } else {
                SpeedLimitReason::None
            };
            SpeedLimitState {
                mode: TurtleMode::Off,
                effective_download: settings.base.download,
                effective_upload: settings.base.upload,
                reason,
            }
        }
        TurtleMode::On => SpeedLimitState {
            mode: TurtleMode::On,
            effective_download: low_speed.download,
            effective_upload: low_speed.upload,
            reason: if low_speed.download > 0 || low_speed.upload > 0 {
                SpeedLimitReason::Turtle
            } else {
                SpeedLimitReason::None
            },
        },
        TurtleMode::Auto => {
            let schedule_hit = settings.schedule.enabled
                && within_schedule_window(weekday_sun0, minutes_since_midnight, &settings.schedule);
            let selected = if schedule_hit {
                low_speed
            } else {
                settings.base
            };

            let mut downs = [selected.download, 0];
            let mut ups = [selected.upload, 0];
            let mut adaptive_applied = false;
            if settings.adaptive.enabled {
                let pct = u64::from(settings.adaptive.headroom_percent.clamp(1, 100));
                let cap_down = (settings.adaptive.link_down.saturating_mul(pct)) / 100;
                let cap_up = (settings.adaptive.link_up.saturating_mul(pct)) / 100;
                if cap_down > 0 || cap_up > 0 {
                    adaptive_applied = true;
                }
                downs[1] = cap_down;
                ups[1] = cap_up;
            }

            let effective_download = min_cap(&downs);
            let effective_upload = min_cap(&ups);
            let reason = if schedule_hit {
                SpeedLimitReason::Schedule
            } else if adaptive_applied && (effective_download > 0 || effective_upload > 0) {
                SpeedLimitReason::Adaptive
            } else if effective_download > 0 || effective_upload > 0 {
                SpeedLimitReason::Base
            } else {
                SpeedLimitReason::None
            };

            SpeedLimitState {
                mode: TurtleMode::Auto,
                effective_download,
                effective_upload,
                reason,
            }
        }
    }
}

pub fn compute_effective_limits_now(settings: &SpeedLimitSettings) -> SpeedLimitState {
    let now = Local::now();
    let weekday = now.weekday().num_days_from_sunday() as u8;
    let minutes = now.hour() * 60 + now.minute();
    compute_effective_limits_at(settings, weekday, minutes)
}

struct TokenBucketState {
    available: f64,
    last_refill: Instant,
}

/// Dynamic async token-bucket rate limiter (bytes/sec, 0 = unlimited).
pub struct BandwidthLimiter {
    limit_bps: AtomicU64,
    bucket: Mutex<TokenBucketState>,
}

impl BandwidthLimiter {
    pub fn new(limit_bps: u64) -> Self {
        Self {
            limit_bps: AtomicU64::new(limit_bps),
            bucket: Mutex::new(TokenBucketState {
                available: limit_bps as f64,
                last_refill: Instant::now(),
            }),
        }
    }

    pub fn set_limit(&self, limit_bps: u64) {
        self.limit_bps.store(limit_bps, Ordering::Relaxed);
    }

    pub fn limit(&self) -> u64 {
        self.limit_bps.load(Ordering::Relaxed)
    }

    /// Wait until `bytes` can be transferred under the active rate limit.
    pub async fn acquire(&self, bytes: usize) {
        self.acquire_inner(bytes, None).await;
    }

    /// Wait until `bytes` can be transferred, returning `false` immediately if `cancel` triggers.
    pub async fn acquire_cancellable(&self, bytes: usize, cancel: &CancellationToken) -> bool {
        self.acquire_inner(bytes, Some(cancel)).await
    }

    async fn acquire_inner(&self, bytes: usize, cancel: Option<&CancellationToken>) -> bool {
        let rate = self.limit_bps.load(Ordering::Relaxed);
        if rate == 0 || bytes == 0 {
            return true;
        }

        let mut remaining = bytes as f64;
        loop {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return false;
            }
            let sleep_for = {
                let mut state = self.bucket.lock();
                let now = Instant::now();
                let elapsed = now.saturating_duration_since(state.last_refill).as_secs_f64();
                let current_rate = self.limit_bps.load(Ordering::Relaxed);
                if current_rate == 0 {
                    return true;
                }
                let rate_f = current_rate as f64;
                // Allow a short burst (up to 0.25s or 64 KiB) so small chunks stay smooth.
                let capacity = (rate_f * 0.25).max(65_536.0);
                state.available = (state.available + elapsed * rate_f).min(capacity);
                state.last_refill = now;

                if state.available >= remaining {
                    state.available -= remaining;
                    return true;
                }
                // Consume available tokens toward `remaining` so large chunks under low rates
                // make monotonic progress instead of resetting and livelocking.
                remaining -= state.available;
                state.available = 0.0;
                Duration::from_secs_f64((remaining / rate_f).clamp(0.005, 0.25))
            };
            if let Some(token) = cancel {
                tokio::select! {
                    _ = token.cancelled() => return false,
                    _ = tokio::time::sleep(sleep_for) => {}
                }
            } else {
                tokio::time::sleep(sleep_for).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_schedule_including_midnight_wrap() {
        let mut settings = SpeedLimitSettings {
            turtle: TurtleMode::Auto,
            ..Default::default()
        };
        settings.schedule.enabled = true;
        settings.schedule.from = "23:00".to_string();
        settings.schedule.to = "07:00".to_string();

        let night = compute_effective_limits_at(&settings, 1, 23 * 60 + 30);
        assert_eq!(night.effective_download, 512 * 1024);
        assert_eq!(night.reason, SpeedLimitReason::Schedule);

        let early_morning = compute_effective_limits_at(&settings, 2, 3 * 60);
        assert_eq!(early_morning.effective_download, 512 * 1024);

        let daytime = compute_effective_limits_at(&settings, 2, 12 * 60);
        assert_eq!(daytime.effective_download, 0);
        assert_eq!(daytime.reason, SpeedLimitReason::None);
    }

    #[test]
    fn adaptive_caps_take_minimum_non_zero() {
        let mut settings = SpeedLimitSettings {
            turtle: TurtleMode::Auto,
            ..Default::default()
        };
        settings.base.download = 10_000_000;
        settings.adaptive.enabled = true;
        settings.adaptive.link_down = 5_000_000;
        settings.adaptive.headroom_percent = 80;

        let state = compute_effective_limits_at(&settings, 1, 12 * 60);
        assert_eq!(state.effective_download, 4_000_000);
        assert_eq!(state.reason, SpeedLimitReason::Adaptive);
    }

    #[tokio::test]
    async fn bandwidth_limiter_handles_chunks_larger_than_burst_without_livelock() {
        // 500 KB/s => 0.25s burst is 125 KB; request 200 KB in one chunk so multiple refills are required.
        let limiter = BandwidthLimiter::new(500_000);
        // Drain initial tokens first.
        limiter.acquire(200_000).await;
        let start = Instant::now();
        tokio::time::timeout(Duration::from_secs(2), limiter.acquire(150_000))
            .await
            .expect("limiter must not livelock on chunks larger than burst window");
        assert!(start.elapsed() >= Duration::from_millis(200));
    }

    #[tokio::test]
    async fn bandwidth_limiter_cancels_promptly() {
        let limiter = BandwidthLimiter::new(1024);
        // Drain initial bucket.
        limiter.acquire(1024).await;
        let cancel = CancellationToken::new();
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            c.cancel();
        });
        let start = Instant::now();
        let acquired = limiter.acquire_cancellable(100_000, &cancel).await;
        assert!(!acquired);
        assert!(start.elapsed() < Duration::from_millis(250));
    }
}
