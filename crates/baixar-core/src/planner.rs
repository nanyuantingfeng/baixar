//! Dynamic work-stealing segmentation planner (pure logic, no I/O).
//!
//! Inspired by Mister Download Manager / IDM dynamic segmentation:
//! - Starts by spreading `[0, size)` into balanced 4 KiB-aligned segments so each worker's
//!   initial `Range` request asks only for its own share.
//! - When any worker finishes its segment, instead of exiting idle, it:
//!   1. takes an unassigned unfinished segment (preferring the adjacent continuation);
//!   2. else preempts the adjacent segment if its worker has not started receiving yet and has
//!      waited at least `preempt_after`;
//!   3. else splits the segment with the longest estimated remaining time proportionally to the
//!      two workers' speeds so both finish together, guarded by `worth_splitting` to prevent
//!      wasteful micro-range requests at the tail.
//! - Workers must [`claim`](Planner::claim) bytes before buffering/writing and
//!   [`commit`](Planner::commit) after disk write completes, so dynamic splits never cut into
//!   in-flight bytes and crash checkpoints never claim unwritten bytes.
//! - Tracks per-worker silence (excluding disk-wait pauses via [`disk_wait`](Planner::disk_wait))
//!   for stalled-connection reconnection and tail takeover ([`stalled`](Planner::stalled),
//!   [`take_stalled`](Planner::take_stalled)).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub type WorkerId = u32;

/// Split points are rounded down to 4 KiB boundaries when possible.
const ALIGN: u64 = 4096;

/// An assignment reveals its connection's speed once it has received at least this much over
/// at least `SHOWN_IN`.
const SHOWN_BYTES: u64 = 64 * 1024;
const SHOWN_IN: Duration = Duration::from_millis(250);

/// A connection is considered stalled once it has been silent for this multiple of its longest
/// observed inter-chunk pause (and at least `stall_after` and `2 * preempt_after`).
const STALL_GAPS: u32 = 4;

/// One contiguous half-open byte range `[start, end)` of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub start: u64,
    /// `[start, cursor)` has been written and committed to disk.
    pub cursor: u64,
    /// `[cursor, reserved)` is claimed by the owning worker and being buffered/written.
    pub reserved: u64,
    /// Exclusive upper bound; moves down when another worker dynamically splits this segment.
    pub end: u64,
    pub worker: Option<WorkerId>,
    /// True once the owning worker has received at least one byte (cannot be preempted).
    pub receiving: bool,
    pub given_at: Option<Instant>,
    pub heard_at: Option<Instant>,
    /// Start of current socket wait; `None` while blocked waiting on disk I/O.
    pub listening_since: Option<Instant>,
    /// Longest observed silence between claims on this assignment (excluding disk waits).
    pub longest_gap: Duration,
    /// Timestamp of first claimed bytes on this assignment.
    pub since: Option<Instant>,
    /// Total bytes claimed during this assignment.
    pub got: u64,
}

impl Segment {
    #[inline]
    pub fn unclaimed(&self) -> u64 {
        self.end.saturating_sub(self.reserved)
    }
}

/// Persisted segment state covering half-open `[start, end)` with `[start, cursor)` on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSegment {
    pub start: u64,
    pub cursor: u64,
    pub end: u64,
}

/// Work assignment `[from, to)` handed to a worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Assignment {
    pub from: u64,
    pub to: u64,
    /// Bytes immediately before `from` already on disk (used for resume overlap verification).
    pub written: u64,
    /// Worker whose non-receiving segment was preempted, if any.
    pub preempted: Option<WorkerId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    /// Worker may write up to this many bytes (may be fewer than requested if segment was split).
    Granted(u64),
    /// Worker no longer owns the segment at this offset.
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidState;

#[derive(Clone, Debug)]
pub struct Planner {
    size: u64,
    min_split: u64,
    preempt_after: Duration,
    stall_after: Duration,
    last_claim: Option<Instant>,
    reconnected_at: Option<Instant>,
    /// EMA of finished per-assignment speed (bytes/sec) used as baseline for new segments.
    pace: Option<f64>,
    /// Most recent finished assignment speed per worker (bytes/sec).
    speeds: HashMap<WorkerId, f64>,
    /// Sorted by `start`, contiguous, covering `[0, size)`.
    segs: Vec<Segment>,
}

impl Planner {
    pub fn new(size: u64, min_split: u64) -> Self {
        let segs = if size == 0 {
            Vec::new()
        } else {
            vec![fresh(0, size, None)]
        };
        Self {
            size,
            min_split: min_split.max(1),
            preempt_after: Duration::ZERO,
            stall_after: Duration::MAX,
            last_claim: None,
            reconnected_at: None,
            pace: None,
            speeds: HashMap::new(),
            segs,
        }
    }

    pub fn resume(size: u64, min_split: u64, saved: &[SavedSegment]) -> Result<Self, InvalidState> {
        let mut expect = 0u64;
        for s in saved {
            if s.start != expect || s.cursor < s.start || s.cursor > s.end || s.end <= s.start {
                return Err(InvalidState);
            }
            expect = s.end;
        }
        if expect != size {
            return Err(InvalidState);
        }
        let segs = saved
            .iter()
            .map(|s| Segment {
                start: s.start,
                cursor: s.cursor,
                reserved: s.cursor,
                end: s.end,
                worker: None,
                receiving: false,
                given_at: None,
                heard_at: None,
                listening_since: None,
                longest_gap: Duration::ZERO,
                since: None,
                got: 0,
            })
            .collect();
        Ok(Self {
            size,
            min_split: min_split.max(1),
            preempt_after: Duration::ZERO,
            stall_after: Duration::MAX,
            last_claim: None,
            reconnected_at: None,
            pace: None,
            speeds: HashMap::new(),
            segs,
        })
    }

    pub fn set_preempt_after(&mut self, d: Duration) {
        self.preempt_after = d;
    }

    pub fn set_stall_after(&mut self, d: Duration) {
        self.stall_after = d;
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segs
    }

    pub fn save(&self) -> Vec<SavedSegment> {
        self.segs
            .iter()
            .map(|s| SavedSegment {
                start: s.start,
                cursor: s.cursor,
                end: s.end,
            })
            .collect()
    }

    /// Bytes committed to disk across all segments.
    pub fn downloaded(&self) -> u64 {
        self.segs.iter().map(|s| s.cursor - s.start).sum()
    }

    /// Bytes committed to disk plus claimed in-flight bytes.
    pub fn downloaded_including_reserved(&self) -> u64 {
        self.segs.iter().map(|s| s.reserved - s.start).sum()
    }

    pub fn is_complete(&self) -> bool {
        self.segs.iter().all(|s| s.cursor == s.end)
    }

    pub fn active_workers(&self) -> usize {
        self.segs.iter().filter(|s| s.worker.is_some()).count()
    }

    pub fn receiving_workers(&self) -> usize {
        self.segs
            .iter()
            .filter(|s| s.worker.is_some() && s.receiving)
            .count()
    }

    pub fn holds(&self, w: WorkerId) -> bool {
        self.segs.iter().any(|s| s.worker == Some(w))
    }

    pub fn room(&self, w: WorkerId, at: u64) -> Option<u64> {
        let s = self.segs.iter().find(|s| s.worker == Some(w))?;
        Some(s.end.saturating_sub(at))
    }

    /// Spread unclaimed work across up to `n` balanced segments (each at least
    /// `min_initial_piece.max(self.min_split)` bytes) before extra workers connect.
    ///
    /// Preserves any single active worker (such as the streaming probe on connection 0) and
    /// its already-claimed prefix.
    pub fn spread(&mut self, n: u32, min_initial_piece: u64) {
        if self.segs.iter().filter(|s| s.worker.is_some()).count() > 1 {
            return;
        }
        let min_piece = min_initial_piece.max(self.min_split);
        let mut pieces: Vec<u64> = self
            .segs
            .iter()
            .map(|s| u64::from(s.unclaimed() > 0))
            .collect();
        let mut given: u64 = pieces.iter().sum();
        if given >= u64::from(n) {
            return;
        }
        while given < u64::from(n) {
            let next = self
                .segs
                .iter()
                .zip(&pieces)
                .enumerate()
                .filter(|(_, (_, k))| **k > 0)
                .map(|(i, (s, k))| (i, s.unclaimed() / (k + 1)))
                .max_by_key(|&(i, piece)| (piece, std::cmp::Reverse(i)));
            match next {
                Some((i, piece)) if piece >= min_piece => pieces[i] += 1,
                _ => break,
            }
            given += 1;
        }

        let mut segs = Vec::with_capacity(given as usize);
        for (s, &k) in self.segs.iter().zip(&pieces) {
            let cut_points = compute_cuts(s.reserved, s.end, k);
            let Some(&first_end) = cut_points.first() else {
                segs.push(*s);
                continue;
            };
            segs.push(Segment {
                end: first_end,
                ..*s
            });
            for (j, &start) in cut_points.iter().enumerate() {
                let end = cut_points.get(j + 1).copied().unwrap_or(s.end);
                segs.push(fresh(start, end, None));
            }
        }
        self.segs = segs;
    }

    /// Obtain the next assignment for free worker `w`.
    pub fn assign(&mut self, w: WorkerId, after: Option<u64>) -> Option<Assignment> {
        self.release(w);

        // 1. Unassigned, unfinished segment (prefer continuation directly after `after`).
        let open = |s: &Segment| s.worker.is_none() && s.unclaimed() > 0;
        let pick = self
            .segs
            .iter()
            .position(|s| open(s) && Some(s.start) == after)
            .or_else(|| self.segs.iter().position(open));
        if let Some(i) = pick {
            return Some(self.give(i, w, None));
        }

        // 2. Preempt adjacent segment whose worker has not received any byte after `preempt_after`.
        if let Some(a) = after
            && let Some(i) = self.segs.iter().position(|s| {
                s.start == a
                    && s.worker.is_some()
                    && !s.receiving
                    && s.unclaimed() > 0
                    && s.given_at.is_none_or(|t| t.elapsed() >= self.preempt_after)
            })
        {
            let preempted = self.segs[i].worker;
            return Some(self.give(i, w, preempted));
        }

        // 3. Speed-weighted dynamic split of the segment expected to finish last.
        let now = Instant::now();
        let usual = self.pace.or_else(|| {
            let shown: Vec<f64> = self
                .segs
                .iter()
                .filter_map(|s| shown_speed(s, now))
                .collect();
            (!shown.is_empty()).then(|| shown.iter().sum::<f64>() / shown.len() as f64)
        });
        let speed_of = |s: &Segment| shown_speed(s, now).or(usual).filter(|v| *v > 0.0);
        let time_left = |s: &Segment| s.unclaimed() as f64 / speed_of(s).unwrap_or(1.0);

        let (i, seg) = self
            .segs
            .iter()
            .enumerate()
            .filter(|(_, s)| s.unclaimed() / 2 >= self.min_split && self.worth_splitting(s, now))
            .max_by(|(i, a), (j, b)| time_left(a).total_cmp(&time_left(b)).then(j.cmp(i)))?;

        let left = seg.unclaimed();
        let mine = self.speeds.get(&w).copied().or(self.pace);
        let keep = match (speed_of(seg), mine) {
            (Some(theirs), Some(mine)) => (left as f64 * theirs / (theirs + mine)) as u64,
            _ => left / 2,
        };
        let keep = keep.clamp(self.min_split, left - self.min_split);
        let mut mid = seg.reserved + keep;
        let aligned = mid - (mid % ALIGN);
        if aligned >= seg.reserved + self.min_split {
            mid = aligned;
        }
        Some(self.split_at(i, mid, w))
    }

    fn split_at(&mut self, i: usize, mid: u64, w: WorkerId) -> Assignment {
        let end = self.segs[i].end;
        self.segs[i].end = mid;
        self.segs.insert(i + 1, fresh(mid, end, Some(w)));
        Assignment {
            from: mid,
            to: end,
            written: 0,
            preempted: None,
        }
    }

    fn worth_splitting(&self, s: &Segment, now: Instant) -> bool {
        let Some(speed) = shown_speed(s, now).or(self.pace).filter(|v| *v > 0.0) else {
            return true;
        };
        let left = Duration::from_secs_f64(s.unclaimed() as f64 / speed);
        left >= self.preempt_after * 2
    }

    /// Claim `len` bytes starting at `pos` before buffering/writing them.
    pub fn claim(&mut self, w: WorkerId, pos: u64, len: u64) -> Claim {
        let Some(s) = self.segs.iter_mut().find(|s| s.worker == Some(w)) else {
            return Claim::Lost;
        };
        if pos != s.reserved {
            return Claim::Lost;
        }
        let n = len.min(s.unclaimed());
        s.reserved += n;
        if n > 0 {
            let now = Instant::now();
            if s.receiving
                && let Some(listening) = s.listening_since
            {
                s.longest_gap = s.longest_gap.max(now.saturating_duration_since(listening));
            }
            s.since.get_or_insert(now);
            s.got += n;
            s.heard_at = Some(now);
            s.listening_since = Some(now);
            s.receiving = true;
            self.last_claim = Some(now);
        }
        Claim::Granted(n)
    }

    /// Commit written bytes up to `upto`. Returns `Some(end)` if the segment is now finished.
    pub fn commit(&mut self, w: WorkerId, upto: u64) -> Option<u64> {
        let s = self.segs.iter_mut().find(|s| s.worker == Some(w))?;
        s.cursor = upto.clamp(s.cursor, s.reserved);
        if s.cursor < s.end {
            return None;
        }
        let speed = s
            .since
            .zip(s.heard_at)
            .map(|(first, last)| last.saturating_duration_since(first))
            .filter(|took| s.got >= SHOWN_BYTES && *took >= Duration::from_millis(50))
            .map(|took| s.got as f64 / took.as_secs_f64());
        s.worker = None;
        s.receiving = false;
        let end = s.end;
        if let Some(v) = speed {
            self.pace = Some(self.pace.map_or(v, |p| p * 0.7 + v * 0.3));
            self.speeds.insert(w, v);
        }
        Some(end)
    }

    /// Release worker `w`'s segment and roll back any uncommitted reservations.
    pub fn release(&mut self, w: WorkerId) {
        if let Some(s) = self.segs.iter_mut().find(|s| s.worker == Some(w)) {
            s.worker = None;
            s.reserved = s.cursor;
            s.receiving = false;
            s.listening_since = None;
        }
    }

    /// Pause/resume silence tracking while worker `w` is blocked waiting on disk I/O.
    pub fn disk_wait(&mut self, w: WorkerId, waiting: bool) {
        if let Some(s) = self.segs.iter_mut().find(|s| s.worker == Some(w)) {
            s.listening_since = (!waiting).then(Instant::now);
        }
    }

    /// Whether worker `w` has stalled while other connections remain active (rate-limited to one
    /// reconnect per `limit / 2` to prevent thundering herds behind a traffic shaper).
    pub fn stalled(&mut self, w: WorkerId) -> bool {
        let now = Instant::now();
        let Some((heard, limit)) = self
            .segs
            .iter()
            .position(|s| s.worker == Some(w))
            .and_then(|i| self.quiet(i, now))
        else {
            return false;
        };
        let later = heard.checked_add(limit / 4);
        let others_received = self
            .last_claim
            .zip(later)
            .is_some_and(|(t, later)| t >= later);
        let turn = self
            .reconnected_at
            .is_none_or(|t| now.saturating_duration_since(t) >= limit / 2);
        if others_received && turn {
            self.reconnected_at = Some(now);
        }
        others_received && turn
    }

    /// Free worker `w` takes over unclaimed tail (or preempts non-receiving segment) of a quiet
    /// connection so the end of a download never waits for a 30s read timeout.
    pub fn take_stalled(&mut self, w: WorkerId) -> Option<Assignment> {
        self.release(w);
        let now = Instant::now();
        let i = (0..self.segs.len())
            .filter(|&i| self.segs[i].unclaimed() > 0 && self.quiet(i, now).is_some())
            .max_by_key(|&i| self.segs[i].unclaimed())?;
        let s = self.segs[i];
        if !s.receiving {
            return Some(self.give(i, w, s.worker));
        }
        self.segs[i].end = s.reserved;
        self.segs.insert(i + 1, fresh(s.reserved, s.end, Some(w)));
        Some(Assignment {
            from: s.reserved,
            to: s.end,
            written: 0,
            preempted: None,
        })
    }

    fn quiet(&self, i: usize, now: Instant) -> Option<(Instant, Duration)> {
        let s = &self.segs[i];
        let heard = s
            .listening_since
            .filter(|_| s.worker.is_some() && s.cursor < s.end)?;
        let normal = (s.longest_gap * STALL_GAPS).max(self.preempt_after * 2);
        let limit = self.stall_after.max(normal);
        (now.saturating_duration_since(heard) >= limit).then_some((heard, limit))
    }

    /// Absorb the immediately following segment into `w`'s segment if nothing has been received
    /// for it yet (lets the streaming probe keep reading while Range support is still unconfirmed).
    pub fn absorb_next(&mut self, w: WorkerId) -> bool {
        let Some(i) = self.segs.iter().position(|s| s.worker == Some(w)) else {
            return false;
        };
        let Some(next) = self.segs.get(i + 1).copied() else {
            return false;
        };
        if next.start != self.segs[i].end || next.reserved > next.start {
            return false;
        }
        self.segs[i].end = next.end;
        self.segs.remove(i + 1);
        true
    }

    /// Collapse all segments back to worker `w` (connection 0) when the server does not support
    /// HTTP Range requests. Fails if `w` does not own segment 0 or another segment already wrote
    /// bytes.
    pub fn make_single(&mut self, w: WorkerId) -> bool {
        let Some(first) = self.segs.first().copied() else {
            return false;
        };
        if first.worker != Some(w) || self.segs[1..].iter().any(|s| s.cursor > s.start) {
            return false;
        }
        self.segs = vec![Segment {
            end: self.size,
            ..first
        }];
        self.min_split = u64::MAX;
        true
    }

    fn give(&mut self, i: usize, w: WorkerId, preempted: Option<WorkerId>) -> Assignment {
        let s = &mut self.segs[i];
        let now = Instant::now();
        s.worker = Some(w);
        s.receiving = false;
        s.given_at = Some(now);
        s.heard_at = Some(now);
        s.listening_since = Some(now);
        s.longest_gap = Duration::ZERO;
        s.since = None;
        s.got = 0;
        s.reserved = s.cursor;
        Assignment {
            from: s.cursor,
            to: s.end,
            written: s.cursor - s.start,
            preempted,
        }
    }
}

fn shown_speed(s: &Segment, now: Instant) -> Option<f64> {
    let since = s
        .since
        .filter(|_| s.worker.is_some() && s.got >= SHOWN_BYTES)?;
    let took = now.saturating_duration_since(since);
    (took >= SHOWN_IN).then_some(s.got as f64 / took.as_secs_f64())
}

fn compute_cuts(from: u64, end: u64, k: u64) -> Vec<u64> {
    if k < 2 {
        return Vec::new();
    }
    let piece = (end - from) / k;
    let mut cuts: Vec<u64> = (1..k)
        .map(|i| {
            let at = from + i * piece;
            let aligned = at - (at % ALIGN);
            if aligned > from + (i - 1) * piece {
                aligned
            } else {
                at
            }
        })
        .collect();
    cuts.dedup();
    cuts
}

fn fresh(start: u64, end: u64, worker: Option<WorkerId>) -> Segment {
    let given_at = worker.map(|_| Instant::now());
    Segment {
        start,
        cursor: start,
        reserved: start,
        end,
        worker,
        receiving: false,
        given_at,
        heard_at: given_at,
        listening_since: given_at,
        longest_gap: Duration::ZERO,
        since: None,
        got: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spread_tiles_file_evenly_on_4k_boundaries() {
        let mut p = Planner::new(10 * 1024 * 1024, 64 * 1024);
        assert!(p.assign(0, None).is_some());
        p.spread(8, 256 * 1024);
        assert_eq!(p.segments().len(), 8);
        assert_eq!(p.segments()[0].worker, Some(0));
        assert_eq!(p.segments()[0].start, 0);
        assert_eq!(p.segments().last().unwrap().end, 10 * 1024 * 1024);
        for w in p.segments().windows(2) {
            assert_eq!(w[0].end, w[1].start);
            assert_eq!(w[1].start % ALIGN, 0);
        }
    }

    #[test]
    fn dynamic_work_stealing_splits_slow_segment_and_completes_exact_range() {
        let mut p = Planner::new(2 * 1024 * 1024, 64 * 1024);
        let a0 = p.assign(0, None).unwrap();
        assert_eq!((a0.from, a0.to), (0, 2 * 1024 * 1024));
        // Worker 0 claims first 256 KiB.
        assert_eq!(p.claim(0, 0, 256 * 1024), Claim::Granted(256 * 1024));
        assert_eq!(p.commit(0, 256 * 1024), None);

        // Worker 1 arrives and steals the upper half of worker 0's remaining segment.
        let a1 = p.assign(1, None).unwrap();
        assert!(a1.from > 256 * 1024);
        assert_eq!(a1.to, 2 * 1024 * 1024);
        assert_eq!(a1.from % ALIGN, 0);

        // Worker 0 only gets bytes up to the new split boundary.
        let rem0 = p.room(0, 256 * 1024).unwrap();
        assert_eq!(256 * 1024 + rem0, a1.from);
        assert_eq!(p.claim(0, 256 * 1024, rem0 + 1024), Claim::Granted(rem0));
        assert_eq!(p.commit(0, a1.from), Some(a1.from));

        // Worker 1 finishes its segment.
        let len1 = a1.to - a1.from;
        assert_eq!(p.claim(1, a1.from, len1), Claim::Granted(len1));
        assert_eq!(p.commit(1, a1.to), Some(a1.to));

        assert!(p.is_complete());
        assert_eq!(p.downloaded(), 2 * 1024 * 1024);
    }

    #[test]
    fn preempts_adjacent_non_receiving_worker_after_grace() {
        let mut p = Planner::new(1024 * 1024, 64 * 1024);
        p.set_preempt_after(Duration::ZERO);
        p.spread(2, 64 * 1024);
        let a0 = p.assign(0, None).unwrap();
        let a1 = p.assign(1, None).unwrap();
        assert_eq!(a0.to, a1.from);

        // Worker 0 finishes its segment quickly while worker 1 still hasn't received anything.
        let len0 = a0.to - a0.from;
        assert_eq!(p.claim(0, 0, len0), Claim::Granted(len0));
        let end0 = p.commit(0, len0).unwrap();

        let stolen = p.assign(0, Some(end0)).unwrap();
        assert_eq!(stolen.from, a1.from);
        assert_eq!(stolen.to, a1.to);
        assert_eq!(stolen.preempted, Some(1));
        assert_eq!(p.claim(1, a1.from, 1024), Claim::Lost);
    }

    #[test]
    fn make_single_and_absorb_next_hand_file_back_to_probe() {
        let mut p = Planner::new(1024 * 1024, 64 * 1024);
        p.assign(0, None).unwrap();
        p.spread(4, 64 * 1024);
        assert_eq!(p.segments().len(), 4);
        assert!(p.absorb_next(0));
        assert_eq!(p.segments().len(), 3);
        assert!(p.make_single(0));
        assert_eq!(p.segments().len(), 1);
        assert_eq!(p.segments()[0].end, 1024 * 1024);
    }

    #[test]
    fn resume_roundtrip_and_invalid_state_rejection() {
        let mut p = Planner::new(1024 * 1024, 64 * 1024);
        p.spread(2, 64 * 1024);
        let a0 = p.assign(0, None).unwrap();
        assert_eq!(p.claim(0, a0.from, 8192), Claim::Granted(8192));
        assert_eq!(p.commit(0, 8192), None);
        let saved = p.save();

        let restored = Planner::resume(1024 * 1024, 64 * 1024, &saved).unwrap();
        assert_eq!(restored.downloaded(), 8192);
        assert_eq!(restored.segments().len(), 2);

        // Gap in tiling is rejected.
        let bad = vec![SavedSegment {
            start: 0,
            cursor: 0,
            end: 500,
        }];
        assert_eq!(Planner::resume(1000, 64, &bad).unwrap_err(), InvalidState);
    }

    #[test]
    fn disk_wait_prevents_false_stall_detection() {
        let mut p = Planner::new(1024 * 1024, 64 * 1024);
        p.set_stall_after(Duration::from_millis(1));
        p.spread(2, 64 * 1024);
        let a0 = p.assign(0, None).unwrap();
        let a1 = p.assign(1, None).unwrap();
        assert_eq!(p.claim(0, a0.from, 4096), Claim::Granted(4096));
        p.disk_wait(0, true);
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(p.claim(1, a1.from, 4096), Claim::Granted(4096));
        // Worker 0 is waiting on disk, so it must not be marked stalled or taken over.
        assert!(!p.stalled(0));
        assert!(p.take_stalled(2).is_none());
        p.disk_wait(0, false);
    }
}
