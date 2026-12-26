//! Speed limit scheduling policy and async token-bucket bandwidth limiter.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::{Datelike, Local, Timelike};
use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio::time::Instant;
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

/// Up to one second of burst allowance accumulates while no worker is reading so short
/// request-turnaround gaps do not drag average throughput below the configured limit.
const BURST_SECS: f64 = 1.0;

struct TokenBucketState {
    /// Tokens currently available (may go negative to represent queued debt).
    tokens: f64,
    last_refill: Instant,
    /// Cumulative bytes earned since creation; waiters finish when `earned` reaches their mark.
    earned: f64,
    /// Incremented whenever the limit is lifted so prior debt and pending waits end immediately.
    era: u64,
}

impl TokenBucketState {
    fn refill(&mut self, rate: u64, now: Instant) {
        let elapsed = now.saturating_duration_since(self.last_refill).as_secs_f64();
        self.last_refill = now;
        if rate > 0 {
            let earned = elapsed * rate as f64;
            self.earned += earned;
            let cap = (rate as f64 * BURST_SECS).max(65_536.0);
            self.tokens = (self.tokens + earned).min(cap);
        }
    }
}

struct WaitMark {
    at: f64,
    era: u64,
}

/// Dynamic async token-bucket rate limiter (bytes/sec, 0 = unlimited).
///
/// Inspired by Mister Download Manager's `Limiter`:
/// - Changing or lifting the limit immediately wakes all waiting workers via `Notify`,
///   recalculating remaining wait time under the new rate.
/// - Supports `refund()` when a claimed segment shrinks after a dynamic split.
pub struct BandwidthLimiter {
    limit_bps: AtomicU64,
    bucket: Mutex<TokenBucketState>,
    changed: Notify,
}

impl BandwidthLimiter {
    pub fn new(limit_bps: u64) -> Self {
        Self {
            limit_bps: AtomicU64::new(limit_bps),
            bucket: Mutex::new(TokenBucketState {
                tokens: limit_bps.min(65_536) as f64,
                last_refill: Instant::now(),
                earned: 0.0,
                era: 0,
            }),
            changed: Notify::new(),
        }
    }

    pub fn set_limit(&self, limit_bps: u64) {
        {
            let mut state = self.bucket.lock();
            let old = self.limit_bps.load(Ordering::Relaxed);
            if old == limit_bps {
                return;
            }
            state.refill(old, Instant::now());
            if limit_bps == 0 {
                state.tokens = 0.0;
                state.era = state.era.wrapping_add(1);
            }
            self.limit_bps.store(limit_bps, Ordering::Relaxed);
        }
        self.changed.notify_waiters();
    }

    pub fn limit(&self) -> u64 {
        self.limit_bps.load(Ordering::Relaxed)
    }

    /// Return unused tokens (e.g. when a chunk exceeded a dynamically shrunk segment boundary).
    pub fn refund(&self, bytes: usize) {
        if bytes == 0 || self.limit_bps.load(Ordering::Relaxed) == 0 {
            return;
        }
        let mut state = self.bucket.lock();
        let rate = self.limit_bps.load(Ordering::Relaxed);
        if rate == 0 {
            return;
        }
        let cap = (rate as f64 * BURST_SECS).max(65_536.0);
        state.tokens = (state.tokens + bytes as f64).min(cap);
    }

    fn take(&self, bytes: usize) -> Option<WaitMark> {
        if bytes == 0 || self.limit_bps.load(Ordering::Relaxed) == 0 {
            return None;
        }
        let mut state = self.bucket.lock();
        let rate = self.limit_bps.load(Ordering::Relaxed);
        if rate == 0 {
            return None;
        }
        state.refill(rate, Instant::now());
        state.tokens -= bytes as f64;
        (state.tokens < 0.0).then(|| WaitMark {
            at: state.earned - state.tokens,
            era: state.era,
        })
    }

    fn remaining_wait(&self, mark: &WaitMark) -> Option<Duration> {
        let mut state = self.bucket.lock();
        let rate = self.limit_bps.load(Ordering::Relaxed);
        if rate == 0 || state.era != mark.era {
            return None;
        }
        state.refill(rate, Instant::now());
        let owed = mark.at - state.earned;
        (owed >= 1.0).then(|| Duration::from_secs_f64(owed / rate as f64))
    }

    fn cancel_refund(&self, mark: &WaitMark) {
        let mut state = self.bucket.lock();
        let rate = self.limit_bps.load(Ordering::Relaxed);
        if rate == 0 || state.era != mark.era {
            return;
        }
        state.refill(rate, Instant::now());
        let unpaid = (mark.at - state.earned).max(0.0);
        if unpaid > 0.0 {
            let cap = (rate as f64 * BURST_SECS).max(65_536.0);
            state.tokens = (state.tokens + unpaid).min(cap);
        }
    }

    /// Wait until `bytes` can be transferred under the active rate limit.
    pub async fn acquire(&self, bytes: usize) {
        let _ = self.acquire_inner(bytes, None).await;
    }

    /// Wait until `bytes` can be transferred, returning `false` immediately if `cancel` triggers.
    pub async fn acquire_cancellable(&self, bytes: usize, cancel: &CancellationToken) -> bool {
        self.acquire_inner(bytes, Some(cancel)).await
    }

    async fn acquire_inner(&self, bytes: usize, cancel: Option<&CancellationToken>) -> bool {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return false;
        }
        let Some(mark) = self.take(bytes) else {
            return true;
        };

        loop {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                self.cancel_refund(&mark);
                return false;
            }
            let mut changed = std::pin::pin!(self.changed.notified());
            changed.as_mut().enable();
            let Some(sleep_for) = self.remaining_wait(&mark) else {
                return true;
            };
            if let Some(token) = cancel {
                tokio::select! {
                    biased;
                    _ = token.cancelled() => {
                        self.cancel_refund(&mark);
                        return false;
                    }
                    _ = tokio::time::sleep(sleep_for) => {}
                    _ = changed => {}
                }
            } else {
                tokio::select! {
                    _ = tokio::time::sleep(sleep_for) => {}
                    _ = changed => {}
                }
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

    #[tokio::test]
    async fn lifting_limit_immediately_wakes_in_flight_wait() {
        let limiter = std::sync::Arc::new(BandwidthLimiter::new(1024));
        limiter.acquire(1024).await;
        let l2 = limiter.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            l2.set_limit(0);
        });
        let start = Instant::now();
        // Without instant wakeup this 64 KiB wait would take 64 seconds.
        tokio::time::timeout(Duration::from_millis(400), limiter.acquire(64 * 1024))
            .await
            .expect("lifting limit must wake waiter immediately");
        assert!(start.elapsed() < Duration::from_millis(300));
    }

    #[tokio::test]
    async fn refund_restores_unused_tokens() {
        let limiter = BandwidthLimiter::new(200_000);
        limiter.acquire(65_536).await;
        limiter.refund(65_536);
        let start = Instant::now();
        limiter.acquire(65_536).await;
        assert!(start.elapsed() < Duration::from_millis(50));
    }
}
