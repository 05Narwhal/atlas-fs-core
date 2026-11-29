// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! A run allocator over an allocation bitmap.
//!
//! NTFS (`$Bitmap`, one bit per cluster, 64 KiB pieces loaded on demand) and
//! APFS (one block per chunk) keep their free space as a bitmap with the
//! lowest bit first in each byte; HFS+ keeps it with the highest bit first.
//! [`Bitmap`] does the work they share: find free runs, claim them, release
//! them, count them, over a bitmap that arrives in pieces through a
//! [`BitStore`].
//!
//! A piece store may load a piece the first time it is asked for it and
//! remember which pieces were changed, so a volume writes back only those.
//! [`SliceStore`] is the plain version over a byte slice.
//!
//! Every bit number is checked against the bitmap's length before it is used,
//! scans stop at the window's end, and a claim or release that disagrees with
//! the bitmap (a double allocation, a double free) is an error that leaves the
//! bitmap untouched.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ops::Range;

use crate::error::{CorruptKind, Corruption, Error, Location, Result};

/// Name the errors of this module give the structure.
const STRUCTURE: &str = "allocation bitmap";

/// The largest piece a store may use: 1 GiB, far past any real one.
const MAX_PIECE_BYTES: usize = 1 << 30;

/// Which bit of a byte is bit 0 of that byte's eight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BitOrder {
    /// Bit 0 of byte 0 is the lowest bit (NTFS, APFS).
    Lsb,
    /// Bit 0 of byte 0 is the highest bit (HFS+).
    Msb,
}

/// Where a bitmap's bytes live, in pieces of [`BitStore::piece_bytes`] bytes
/// (the last piece may be shorter).
///
/// The methods take `&mut self` so a store can load a piece on first use and
/// mark a piece dirty when it is changed.
pub trait BitStore {
    /// Bytes in a full piece. Not zero, and the same on every call.
    fn piece_bytes(&self) -> usize;

    /// Runs `f` on the bytes of piece `index` for reading.
    fn with_piece<R>(&mut self, index: u64, f: impl FnOnce(&[u8]) -> R) -> Result<R>;

    /// Runs `f` on the bytes of piece `index` for changing. The store counts
    /// the piece as changed.
    fn with_piece_mut<R>(&mut self, index: u64, f: impl FnOnce(&mut [u8]) -> R) -> Result<R>;
}

/// A [`BitStore`] over a byte slice, cut into pieces of a chosen size, that
/// remembers which pieces were changed.
#[derive(Debug)]
pub struct SliceStore<'a> {
    data: &'a mut [u8],
    piece: usize,
    dirty: Vec<bool>,
}

impl<'a> SliceStore<'a> {
    /// The whole slice as one piece. An empty slice has no pieces.
    pub fn new(data: &'a mut [u8]) -> Self {
        let piece = data.len().clamp(1, MAX_PIECE_BYTES);
        Self::with_piece_bytes(data, piece)
    }

    /// The slice cut into pieces of `piece_bytes` bytes (at least 1).
    pub fn with_piece_bytes(data: &'a mut [u8], piece_bytes: usize) -> Self {
        let piece = piece_bytes.clamp(1, MAX_PIECE_BYTES);
        let count = data.len().div_ceil(piece);
        Self {
            data,
            piece,
            dirty: vec![false; count],
        }
    }

    /// The numbers of the pieces changed since the last [`Self::clear_dirty`], ascending.
    pub fn dirty_pieces(&self) -> Vec<u64> {
        self.dirty
            .iter()
            .enumerate()
            .filter(|(_, d)| **d)
            .map(|(i, _)| i as u64)
            .collect()
    }

    /// Forgets which pieces were changed (after they were written back).
    pub fn clear_dirty(&mut self) {
        self.dirty.fill(false);
    }

    fn piece_range(&self, index: u64) -> Result<Range<usize>> {
        let out = |limit: u64| {
            Error::Corrupt(Corruption::new(
                STRUCTURE,
                Location::Unspecified,
                CorruptKind::OutOfRange {
                    field: "piece",
                    value: index,
                    limit_name: "pieces in the bitmap",
                    limit,
                },
            ))
        };
        let index_us = usize::try_from(index).map_err(|_| out(self.dirty.len() as u64))?;
        let start = index_us
            .checked_mul(self.piece)
            .filter(|s| *s < self.data.len())
            .ok_or_else(|| out(self.dirty.len() as u64))?;
        let end = start.saturating_add(self.piece).min(self.data.len());
        Ok(start..end)
    }
}

impl BitStore for SliceStore<'_> {
    fn piece_bytes(&self) -> usize {
        self.piece
    }

    fn with_piece<R>(&mut self, index: u64, f: impl FnOnce(&[u8]) -> R) -> Result<R> {
        let range = self.piece_range(index)?;
        let bytes = self.data.get(range).unwrap_or_default();
        Ok(f(bytes))
    }

    fn with_piece_mut<R>(&mut self, index: u64, f: impl FnOnce(&mut [u8]) -> R) -> Result<R> {
        let range = self.piece_range(index)?;
        if let Some(flag) = usize::try_from(index)
            .ok()
            .and_then(|i| self.dirty.get_mut(i))
        {
            *flag = true;
        }
        let bytes = self.data.get_mut(range).unwrap_or_default();
        Ok(f(bytes))
    }
}

/// What [`Bitmap::allocate`] is asked for.
#[derive(Debug, Clone)]
pub struct Request<'a> {
    /// Units (bits) wanted. Zero allocates nothing.
    pub want: u64,
    /// Only bits inside this range are used (clamped to the bitmap).
    pub window: Range<u64>,
    /// Bits never handed out even when the bitmap says they are free.
    /// Keep the list short: each run found is checked against it.
    pub exclude: &'a [Range<u64>],
    /// Most runs the answer may have (at least 1). One means "contiguous only".
    pub max_runs: usize,
}

impl Request<'_> {
    /// Most runs a request allows unless it says otherwise.
    pub const DEFAULT_MAX_RUNS: usize = 4096;

    /// `want` units from anywhere in the bitmap, in up to [`Self::DEFAULT_MAX_RUNS`] runs.
    pub fn new(want: u64) -> Request<'static> {
        Request {
            want,
            window: 0..u64::MAX,
            exclude: &[],
            max_runs: Self::DEFAULT_MAX_RUNS,
        }
    }
}

impl<'a> Request<'a> {
    /// Limits the search to `window`.
    pub fn in_window(mut self, window: Range<u64>) -> Self {
        self.window = window;
        self
    }

    /// Never hands out any bit of `exclude`.
    pub fn excluding<'b>(self, exclude: &'b [Range<u64>]) -> Request<'b> {
        Request {
            want: self.want,
            window: self.window,
            exclude,
            max_runs: self.max_runs,
        }
    }

    /// Allows at most `max_runs` runs (1 is "one contiguous run").
    pub fn with_max_runs(mut self, max_runs: usize) -> Self {
        self.max_runs = max_runs;
        self
    }
}

/// An allocation bitmap. A set bit is a used unit and a clear bit is free.
#[derive(Debug)]
pub struct Bitmap<S: BitStore> {
    store: S,
    bits: u64,
    order: BitOrder,
    piece_bits: u64,
    hint: u64,
}

impl<S: BitStore> Bitmap<S> {
    /// A bitmap of `bits` units in `store`.
    ///
    /// Fails when the store's piece size is zero or past 1 GiB. Whether the
    /// store really holds `bits` bits shows when a piece is read: a piece
    /// that is too short is [`Corruption`], not a panic.
    pub fn new(store: S, bits: u64, order: BitOrder) -> Result<Self> {
        let piece = store.piece_bytes();
        let piece_bits = if piece == 0 || piece > MAX_PIECE_BYTES {
            None
        } else {
            (piece as u64).checked_mul(8)
        };
        let Some(piece_bits) = piece_bits else {
            return Err(Error::Corrupt(Corruption::new(
                STRUCTURE,
                Location::Unspecified,
                CorruptKind::InvalidValue {
                    field: "piece bytes",
                    value: piece as u64,
                },
            )));
        };
        Ok(Self {
            store,
            bits,
            order,
            piece_bits,
            hint: 0,
        })
    }

    /// Units in the bitmap.
    pub fn bits(&self) -> u64 {
        self.bits
    }

    /// The bit order.
    pub fn order(&self) -> BitOrder {
        self.order
    }

    /// Where the next search starts (next-fit): the end of the last allocation.
    pub fn hint(&self) -> u64 {
        self.hint
    }

    /// Moves the next search's start.
    pub fn set_hint(&mut self, hint: u64) {
        self.hint = hint;
    }

    /// The piece store.
    pub fn store(&self) -> &S {
        &self.store
    }

    /// The piece store, for writing back dirty pieces.
    pub fn store_mut(&mut self) -> &mut S {
        &mut self.store
    }

    /// Gives the piece store back.
    pub fn into_store(self) -> S {
        self.store
    }

    /// Whether bit `bit` is set (used).
    pub fn get(&mut self, bit: u64) -> Result<bool> {
        self.check_range(&(bit..bit.saturating_add(1)))?;
        let order = self.order;
        let (piece, local) = self.locate(bit);
        self.read_piece(piece, local.saturating_add(1), |b| {
            scan(b, local, local.saturating_add(1), true, order).is_some()
        })
    }

    /// How many bits of `range` are set.
    pub fn count_set(&mut self, range: Range<u64>) -> Result<u64> {
        self.count(range, true)
    }

    /// How many bits of `range` are clear (free).
    pub fn count_clear(&mut self, range: Range<u64>) -> Result<u64> {
        self.count(range, false)
    }

    /// True when every bit of `range` is clear. An empty range is.
    pub fn is_clear(&mut self, range: Range<u64>) -> Result<bool> {
        Ok(self.find(range, true)?.is_none())
    }

    /// True when every bit of `range` is set. An empty range is.
    pub fn is_set(&mut self, range: Range<u64>) -> Result<bool> {
        Ok(self.find(range, false)?.is_none())
    }

    /// The first bit of `range` that is set (`want_set`) or clear, if any.
    pub fn find(&mut self, range: Range<u64>, want_set: bool) -> Result<Option<u64>> {
        self.check_range(&range)?;
        let order = self.order;
        let mut at = range.start;
        while at < range.end {
            let (piece, local) = self.locate(at);
            let piece_end = piece.saturating_add(1).saturating_mul(self.piece_bits);
            let stop = range.end.min(piece_end);
            let hi = local.saturating_add(stop.saturating_sub(at));
            let found = self.read_piece(piece, hi, |b| scan(b, local, hi, want_set, order))?;
            if let Some(local_hit) = found {
                let base = piece.saturating_mul(self.piece_bits);
                return Ok(Some(base.saturating_add(local_hit)));
            }
            at = stop;
        }
        Ok(None)
    }

    /// Marks `range` used. Fails, changing nothing, when any bit of it is
    /// already used or the range leaves the bitmap.
    pub fn mark_used(&mut self, range: Range<u64>) -> Result<()> {
        self.mark(range, true)
    }

    /// Marks `range` free. Fails, changing nothing, when any bit of it is
    /// already free or the range leaves the bitmap.
    pub fn mark_free(&mut self, range: Range<u64>) -> Result<()> {
        self.mark(range, false)
    }

    /// Finds and claims the units a [`Request`] asks for, and returns the runs
    /// (ascending, each non-empty, together exactly `want` units).
    ///
    /// The search is next-fit: it starts at [`Self::hint`] and wraps once, and
    /// takes the first free run that is long enough. When there is none it
    /// takes the largest runs of the window, longest first, until they cover
    /// `want`, within `max_runs`. On failure nothing is claimed, and
    /// [`Error::NoSpace`] says "volume full" (not enough free units in the
    /// window) or "too fragmented" (enough, but not within `max_runs`).
    ///
    /// A free run that crosses the hint is seen as two runs by the first
    /// search; the second search sees it whole.
    pub fn allocate(&mut self, request: &Request<'_>) -> Result<Vec<Range<u64>>> {
        let want = request.want;
        if want == 0 {
            return Ok(Vec::new());
        }
        let window_end = request.window.end.min(self.bits);
        let window_start = request.window.start.min(window_end);
        let exclude = normalise(request.exclude);

        let runs = match self.first_fit(window_start..window_end, want, &exclude)? {
            Some(run) => vec![run],
            None => self.largest_runs(
                window_start..window_end,
                want,
                request.max_runs.max(1),
                &exclude,
            )?,
        };
        self.claim_all(&runs)?;
        if let Some(last) = runs.last() {
            self.hint = last.end;
        }
        Ok(runs)
    }

    // ---- internals ----

    /// Splits a bit number into its piece and the bit's place in it.
    fn locate(&self, bit: u64) -> (u64, u64) {
        (
            bit.checked_div(self.piece_bits).unwrap_or(0),
            bit.checked_rem(self.piece_bits).unwrap_or(0),
        )
    }

    fn check_range(&self, range: &Range<u64>) -> Result<()> {
        if range.end > self.bits {
            return Err(Error::Corrupt(Corruption::new(
                STRUCTURE,
                Location::Unspecified,
                CorruptKind::OutOfRange {
                    field: "bit range end",
                    value: range.end,
                    limit_name: "bits in the bitmap",
                    limit: self.bits,
                },
            )));
        }
        Ok(())
    }

    /// Reads piece `piece`, checking it holds at least `needed_bits` bits.
    fn read_piece<R>(
        &mut self,
        piece: u64,
        needed_bits: u64,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Result<R> {
        let needed_bytes = needed_bits.div_ceil(8);
        self.store.with_piece(piece, |b| {
            if (b.len() as u64) < needed_bytes {
                Err(short_piece(needed_bytes, b.len() as u64))
            } else {
                Ok(f(b))
            }
        })?
    }

    fn count(&mut self, range: Range<u64>, want_set: bool) -> Result<u64> {
        self.check_range(&range)?;
        let order = self.order;
        let mut total = 0u64;
        let mut at = range.start;
        while at < range.end {
            let (piece, local) = self.locate(at);
            let piece_end = piece.saturating_add(1).saturating_mul(self.piece_bits);
            let stop = range.end.min(piece_end);
            let hi = local.saturating_add(stop.saturating_sub(at));
            let n = self.read_piece(piece, hi, |b| count_bits(b, local, hi, want_set, order))?;
            total = total.saturating_add(n);
            at = stop;
        }
        Ok(total)
    }

    fn mark(&mut self, range: Range<u64>, used: bool) -> Result<()> {
        self.check_range(&range)?;
        if range.start >= range.end {
            return Ok(());
        }
        // Every bit must be in the opposite state first: nothing is changed on a mismatch.
        if let Some(bit) = self.find(range.clone(), used)? {
            return Err(Error::Corrupt(Corruption::new(
                STRUCTURE,
                Location::Unspecified,
                CorruptKind::InvalidValue {
                    field: if used {
                        "bit already used"
                    } else {
                        "bit already free"
                    },
                    value: bit,
                },
            )));
        }
        let order = self.order;
        let mut at = range.start;
        while at < range.end {
            let (piece, local) = self.locate(at);
            let piece_end = piece.saturating_add(1).saturating_mul(self.piece_bits);
            let stop = range.end.min(piece_end);
            let hi = local.saturating_add(stop.saturating_sub(at));
            self.store.with_piece_mut(piece, |b| {
                if (b.len() as u64) < hi.div_ceil(8) {
                    return Err(short_piece(hi.div_ceil(8), b.len() as u64));
                }
                fill(b, local, hi, used, order);
                Ok(())
            })??;
            at = stop;
        }
        Ok(())
    }

    /// Claims every run, or none: an error rolls back what was claimed.
    fn claim_all(&mut self, runs: &[Range<u64>]) -> Result<()> {
        for (i, run) in runs.iter().enumerate() {
            if let Err(e) = self.mark_used(run.clone()) {
                for done in runs.iter().take(i) {
                    // Best effort: the runs were free a moment ago.
                    let _ = self.mark_free(done.clone());
                }
                return Err(e);
            }
        }
        Ok(())
    }

    /// The first free run of at least `want` units from the hint, wrapping once.
    /// Returns exactly `want` units of it.
    fn first_fit(
        &mut self,
        window: Range<u64>,
        want: u64,
        exclude: &[Range<u64>],
    ) -> Result<Option<Range<u64>>> {
        if window.start >= window.end {
            return Ok(None);
        }
        let hint = if (window.start..window.end).contains(&self.hint) {
            self.hint
        } else {
            window.start
        };
        for segment in [hint..window.end, window.start..hint] {
            let mut at = segment.start;
            while let Some(run) = self.next_free_run(at, segment.end, want, exclude)? {
                if run.end.saturating_sub(run.start) >= want {
                    return Ok(Some(run.start..run.start.saturating_add(want)));
                }
                at = run.end;
            }
        }
        Ok(None)
    }

    /// The first free run at or after `from` and before `limit`, cut at
    /// excluded bits and at `cap` units (a run longer than `cap` is
    /// reported as exactly `cap`, which is all a caller needs to know).
    fn next_free_run(
        &mut self,
        from: u64,
        limit: u64,
        cap: u64,
        exclude: &[Range<u64>],
    ) -> Result<Option<Range<u64>>> {
        let mut at = from;
        loop {
            if at >= limit {
                return Ok(None);
            }
            let Some(start) = self.find(at..limit, false)? else {
                return Ok(None);
            };
            if let Some(ex) = exclude.iter().find(|e| e.start <= start && start < e.end) {
                at = ex.end;
                continue;
            }
            let mut end_limit = limit.min(start.saturating_add(cap));
            if let Some(next_ex) = exclude
                .iter()
                .filter(|e| e.start > start)
                .map(|e| e.start)
                .min()
            {
                end_limit = end_limit.min(next_ex);
            }
            let end = self.find(start..end_limit, true)?.unwrap_or(end_limit);
            return Ok(Some(start..end));
        }
    }

    /// The largest free runs of the window that together cover `want`.
    fn largest_runs(
        &mut self,
        window: Range<u64>,
        want: u64,
        max_runs: usize,
        exclude: &[Range<u64>],
    ) -> Result<Vec<Range<u64>>> {
        // A min-heap of the `max_runs` longest runs seen: (length, start).
        let mut heap: BinaryHeap<Reverse<(u64, u64)>> = BinaryHeap::new();
        let mut total_free = 0u64;
        let mut at = window.start;
        while let Some(run) = self.next_free_run(at, window.end, u64::MAX, exclude)? {
            let len = run.end.saturating_sub(run.start);
            total_free = total_free.saturating_add(len);
            if heap.len() < max_runs {
                heap.push(Reverse((len, run.start)));
            } else if heap
                .peek()
                .is_some_and(|Reverse(smallest)| len > smallest.0)
            {
                heap.pop();
                heap.push(Reverse((len, run.start)));
            }
            at = run.end;
        }
        let mut longest: Vec<(u64, u64)> = heap.into_iter().map(|Reverse(r)| r).collect();
        longest.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let mut runs = Vec::new();
        let mut left = want;
        for (len, start) in longest {
            if left == 0 {
                break;
            }
            let take = len.min(left);
            runs.push(start..start.saturating_add(take));
            left = left.saturating_sub(take);
        }
        if left > 0 {
            let what = if total_free >= want {
                "too fragmented"
            } else {
                "volume full"
            };
            return Err(Error::NoSpace {
                needed: want,
                free: total_free,
                what,
            });
        }
        runs.sort_unstable_by_key(|r| r.start);
        Ok(runs)
    }
}

/// Sorted, non-empty, non-overlapping copy of `ranges`.
fn normalise(ranges: &[Range<u64>]) -> Vec<Range<u64>> {
    let mut v: Vec<Range<u64>> = ranges.iter().filter(|r| r.start < r.end).cloned().collect();
    v.sort_unstable_by_key(|r| r.start);
    let mut out: Vec<Range<u64>> = Vec::with_capacity(v.len());
    for r in v {
        match out.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

fn short_piece(needed: u64, available: u64) -> Error {
    Error::Corrupt(Corruption::new(
        STRUCTURE,
        Location::Unspecified,
        CorruptKind::Truncated { needed, available },
    ))
}

// ---- byte-level scans: local bit numbers inside one piece ----

/// The bits `a..b` (`a <= b <= 8`) of one byte, numbered from the low end.
fn low_mask(a: u32, b: u32) -> u8 {
    let upto = (1u16 << b).wrapping_sub(1);
    let below = (1u16 << a).wrapping_sub(1);
    // The u16 holds at most 8 bits here.
    u8::try_from(upto & !below & 0xff).unwrap_or(0)
}

/// The mask of bits `a..b` of one byte in the given order.
fn byte_mask(a: u32, b: u32, order: BitOrder) -> u8 {
    let m = low_mask(a, b);
    match order {
        BitOrder::Lsb => m,
        BitOrder::Msb => m.reverse_bits(),
    }
}

/// Eight bytes from `start` as a word whose bit `i` is the bitmap's bit `i`
/// of that stretch, whatever the order. Bytes past the end read as zero.
fn word(b: &[u8], start: usize, order: BitOrder) -> u64 {
    let mut a = [0u8; 8];
    if let Some(rest) = b.get(start..) {
        for (dst, src) in a.iter_mut().zip(rest) {
            *dst = *src;
        }
    }
    let w = u64::from_le_bytes(a);
    match order {
        BitOrder::Lsb => w,
        // Reverse the bits inside each byte and keep the bytes where they are.
        BitOrder::Msb => w.reverse_bits().swap_bytes(),
    }
}

/// The bit numbers `lo..hi` as a mask over the word that starts at bit `base`.
fn word_mask(base: usize, lo: usize, hi: usize) -> u64 {
    let from = lo.saturating_sub(base).min(64);
    let to = hi.saturating_sub(base).min(64);
    if from >= to {
        return 0;
    }
    let upto = if to >= 64 {
        u64::MAX
    } else {
        (1u64 << to).wrapping_sub(1)
    };
    let below = if from >= 64 {
        u64::MAX
    } else {
        (1u64 << from).wrapping_sub(1)
    };
    upto & !below
}

/// The first bit in `lo..hi` of `b` that is set (`want_set`) or clear.
/// Returns its number in `b`. The caller has checked `hi <= b.len() * 8`.
fn scan(b: &[u8], lo: u64, hi: u64, want_set: bool, order: BitOrder) -> Option<u64> {
    let (lo, hi) = (usize::try_from(lo).ok()?, usize::try_from(hi).ok()?);
    let mut byte = lo / 8;
    while byte.saturating_mul(8) < hi {
        let base = byte.saturating_mul(8);
        let mut w = word(b, byte, order);
        if !want_set {
            w = !w;
        }
        w &= word_mask(base, lo, hi);
        if w != 0 {
            return Some((base as u64).saturating_add(u64::from(w.trailing_zeros())));
        }
        byte = byte.saturating_add(8);
    }
    None
}

/// How many bits in `lo..hi` of `b` are set (`want_set`) or clear.
fn count_bits(b: &[u8], lo: u64, hi: u64, want_set: bool, order: BitOrder) -> u64 {
    let (Ok(lo), Ok(hi)) = (usize::try_from(lo), usize::try_from(hi)) else {
        return 0;
    };
    let mut total = 0u64;
    let mut byte = lo / 8;
    while byte.saturating_mul(8) < hi {
        let base = byte.saturating_mul(8);
        let mut w = word(b, byte, order);
        if !want_set {
            w = !w;
        }
        w &= word_mask(base, lo, hi);
        total = total.saturating_add(u64::from(w.count_ones()));
        byte = byte.saturating_add(8);
    }
    total
}

/// Sets (`value`) or clears the bits `lo..hi` of `b`. The caller has checked
/// `hi <= b.len() * 8`.
fn fill(b: &mut [u8], lo: u64, hi: u64, value: bool, order: BitOrder) {
    let (Ok(lo), Ok(hi)) = (usize::try_from(lo), usize::try_from(hi)) else {
        return;
    };
    let first = lo / 8;
    let last = hi.div_ceil(8);
    let Some(bytes) = b.get_mut(first..last) else {
        return;
    };
    for (i, byte) in bytes.iter_mut().enumerate() {
        let base = first.saturating_add(i).saturating_mul(8);
        let from = u32::try_from(lo.saturating_sub(base).min(8)).unwrap_or(8);
        let to = u32::try_from(hi.saturating_sub(base).min(8)).unwrap_or(8);
        let mask = byte_mask(from, to, order);
        if value {
            *byte |= mask;
        } else {
            *byte &= !mask;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bitmap(
        bytes: &mut [u8],
        bits: u64,
        order: BitOrder,
        piece: usize,
    ) -> Bitmap<SliceStore<'_>> {
        Bitmap::new(SliceStore::with_piece_bytes(bytes, piece), bits, order).unwrap()
    }

    /// Reference model: a Vec<bool>.
    fn model_bit(bytes: &[u8], bit: usize, order: BitOrder) -> bool {
        let byte = bytes[bit / 8];
        let k = (bit % 8) as u32;
        match order {
            BitOrder::Lsb => byte >> k & 1 == 1,
            BitOrder::Msb => byte >> (7 - k) & 1 == 1,
        }
    }

    #[test]
    fn bit_order_places_bit_zero() {
        let mut lsb = [0u8; 2];
        let mut bm = bitmap(&mut lsb, 16, BitOrder::Lsb, 2);
        bm.mark_used(0..1).unwrap();
        bm.mark_used(9..10).unwrap();
        drop(bm);
        assert_eq!(lsb, [0x01, 0x02]);
        let mut msb = [0u8; 2];
        let mut bm = bitmap(&mut msb, 16, BitOrder::Msb, 2);
        bm.mark_used(0..1).unwrap();
        bm.mark_used(9..10).unwrap();
        drop(bm);
        assert_eq!(msb, [0x80, 0x40]);
    }

    #[test]
    fn scans_match_the_model_at_word_edges() {
        for order in [BitOrder::Lsb, BitOrder::Msb] {
            // 3 pieces of 16 bytes: bits 63, 64, 65 and the piece edges are inside.
            let mut data = vec![0u8; 48];
            let bits = 48 * 8;
            let mut bm = bitmap(&mut data, bits, order, 16);
            for b in [0u64, 7, 8, 63, 64, 65, 127, 128, 129, 300, 383] {
                bm.mark_used(b..b + 1).unwrap();
            }
            for b in 0..bits {
                let expect = [0u64, 7, 8, 63, 64, 65, 127, 128, 129, 300, 383].contains(&b);
                assert_eq!(bm.get(b).unwrap(), expect, "{order:?} bit {b}");
            }
            assert_eq!(bm.find(0..bits, true).unwrap(), Some(0));
            assert_eq!(bm.find(1..bits, true).unwrap(), Some(7));
            assert_eq!(bm.find(9..bits, true).unwrap(), Some(63));
            assert_eq!(bm.find(66..bits, true).unwrap(), Some(127));
            assert_eq!(bm.find(130..bits, true).unwrap(), Some(300));
            assert_eq!(bm.find(301..383, true).unwrap(), None);
            assert_eq!(bm.count_set(0..bits).unwrap(), 11);
            assert_eq!(bm.count_set(64..129).unwrap(), 4);
            assert_eq!(bm.count_clear(0..bits).unwrap(), bits - 11);
            assert_eq!(bm.find(0..1, false).unwrap(), None);
            assert_eq!(bm.find(0..2, false).unwrap(), Some(1));
            // The layout agrees with the byte-level model.
            drop(bm);
            for b in 0..bits as usize {
                let expect = [0usize, 7, 8, 63, 64, 65, 127, 128, 129, 300, 383].contains(&b);
                assert_eq!(model_bit(&data, b, order), expect);
            }
        }
    }

    #[test]
    fn mark_ranges_cross_pieces_and_refuse_double_use() {
        let mut data = vec![0u8; 32];
        let mut bm = bitmap(&mut data, 256, BitOrder::Lsb, 8);
        bm.mark_used(60..200).unwrap();
        assert!(bm.is_set(60..200).unwrap());
        assert!(bm.is_clear(0..60).unwrap() && bm.is_clear(200..256).unwrap());
        // Double allocation, partial overlap: refused, nothing changed.
        assert!(bm.mark_used(190..220).is_err());
        assert!(bm.is_clear(200..220).unwrap());
        // Double free, partial overlap.
        assert!(bm.mark_free(50..70).is_err());
        assert!(bm.is_set(60..70).unwrap());
        bm.mark_free(60..200).unwrap();
        assert_eq!(bm.count_set(0..256).unwrap(), 0);
        // Out of range and empty ranges.
        assert!(bm.mark_used(250..257).is_err());
        assert!(bm.get(256).is_err());
        bm.mark_used(10..10).unwrap();
        assert_eq!(bm.count_set(0..256).unwrap(), 0);
    }

    #[test]
    fn next_fit_wraps_around_the_end() {
        let mut data = vec![0u8; 16];
        let mut bm = bitmap(&mut data, 128, BitOrder::Lsb, 16);
        bm.mark_used(0..10).unwrap();
        bm.mark_used(20..128).unwrap();
        bm.set_hint(100);
        // Nothing free from 100 to the end: the search wraps to the 10..20 hole.
        let runs = bm.allocate(&Request::new(4)).unwrap();
        assert_eq!(runs, vec![10..14]);
        // The hint follows the allocation, so the next one continues from 14.
        assert_eq!(bm.hint(), 14);
        assert_eq!(bm.allocate(&Request::new(6)).unwrap(), vec![14..20]);
    }

    #[test]
    fn full_bitmap_is_no_space_and_unchanged() {
        let mut data = vec![0xFFu8; 16];
        let mut bm = bitmap(&mut data, 128, BitOrder::Lsb, 16);
        let err = bm.allocate(&Request::new(1)).unwrap_err();
        assert!(
            matches!(
                err,
                Error::NoSpace {
                    needed: 1,
                    free: 0,
                    what: "volume full"
                }
            ),
            "{err:?}"
        );
        drop(bm);
        assert!(data.iter().all(|b| *b == 0xFF));
    }

    #[test]
    fn fragmented_takes_the_largest_runs_and_obeys_the_cap() {
        // Free runs: 5 at 10, 3 at 30, 8 at 50, 2 at 70 (each between used bits).
        let mut data = vec![0xFFu8; 16];
        let mut bm = bitmap(&mut data, 128, BitOrder::Lsb, 16);
        for r in [10..15, 30..33, 50..58, 70..72] {
            bm.mark_free(r).unwrap();
        }
        bm.set_hint(0);
        // 12 units: no run holds it. The largest two (8 and 5) cover it, last one trimmed.
        let runs = bm.allocate(&Request::new(12)).unwrap();
        assert_eq!(runs, vec![10..14, 50..58]);
        assert_eq!(bm.count_clear(0..128).unwrap(), 18 - 12);
        // Contiguous only: 6 units are free (14..15, 30..33, 70..72) but no run holds 4.
        let err = bm.allocate(&Request::new(4).with_max_runs(1)).unwrap_err();
        assert!(
            matches!(
                err,
                Error::NoSpace {
                    needed: 4,
                    free: 6,
                    what: "too fragmented"
                }
            ),
            "{err:?}"
        );
        // More than is free at all.
        let err = bm.allocate(&Request::new(7)).unwrap_err();
        assert!(
            matches!(
                err,
                Error::NoSpace {
                    what: "volume full",
                    ..
                }
            ),
            "{err:?}"
        );
        // Failed allocations changed nothing.
        assert_eq!(bm.count_clear(0..128).unwrap(), 6);
    }

    #[test]
    fn window_and_exclusions_limit_the_search() {
        let mut data = vec![0u8; 16];
        let mut bm = bitmap(&mut data, 128, BitOrder::Lsb, 16);
        // Only 40..60 may be used, and 40..50 is excluded.
        let req = Request::new(5)
            .in_window(40..60)
            .excluding(std::slice::from_ref(&(40..50)));
        assert_eq!(bm.allocate(&req).unwrap(), vec![50..55]);
        // 5 more fit, then the window is full.
        assert_eq!(bm.allocate(&req).unwrap(), vec![55..60]);
        assert!(bm.allocate(&req).is_err());
        // An excluded range in the middle of a free run splits it.
        let req = Request::new(6)
            .in_window(0..30)
            .excluding(std::slice::from_ref(&(10..20)));
        let runs = bm.allocate(&req).unwrap();
        assert_eq!(runs, vec![0..6]);
        let req = Request::new(8)
            .in_window(0..30)
            .excluding(std::slice::from_ref(&(10..20)));
        let runs = bm.allocate(&req).unwrap();
        // Hint is 6: 6..10 (4 units) is too short, 20..30 holds it.
        assert_eq!(runs, vec![20..28]);
        // A window past the bitmap is clamped; one entirely past it has no room.
        assert!(bm.allocate(&Request::new(1).in_window(500..600)).is_err());
        assert_eq!(
            bm.allocate(&Request::new(0)).unwrap(),
            Vec::<Range<u64>>::new()
        );
    }

    #[test]
    fn dirty_pieces_are_remembered() {
        let mut data = vec![0u8; 64];
        let mut bm = bitmap(&mut data, 512, BitOrder::Lsb, 16);
        bm.mark_used(130..140).unwrap();
        bm.mark_used(250..260).unwrap();
        assert_eq!(bm.store().dirty_pieces(), vec![1, 2]);
        bm.store_mut().clear_dirty();
        assert!(bm.store().dirty_pieces().is_empty());
        // Reads do not dirty a piece.
        assert!(bm.get(300).is_ok() && bm.count_set(0..512).unwrap() == 20);
        assert!(bm.store().dirty_pieces().is_empty());
    }
}
