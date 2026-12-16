// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Repair inside a write (Y5 M1): what a writer may put right on its own, and what it must
//! keep first.
//!
//! A writer repairs **only** small faults that the format's native checker also fixes without
//! asking (lost clusters, a stale free count, a bitmap that disagrees), each listed in the
//! writer's own crate. The rules of the contract:
//!
//! 1. **No journal, no repair.** A writer repairs only when the caller gave it a
//!    [`RepairJournal`]; a read-only check never does.
//! 2. **Only inside a write.** Nothing is repaired before the caller's first change.
//! 3. **Never on a damaged volume.** Damage is what makes a volume look as if it had lost
//!    space; a writer refuses a damaged volume for writing and repairs nothing on it.
//! 4. **Old bytes first.** [`RepairJournal::save`] gets every byte the repair is about to
//!    change, and the repair is skipped when it fails.
//! 5. **One line.** [`RepairJournal::note`] says what was fixed, or why it was not.

use crate::error::Result;

/// One stretch of a volume as it was before a repair changed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    /// Where the bytes were, from the start of the volume the writer was given (a partition,
    /// or the decrypted volume inside an encryption layer).
    pub offset: u64,
    /// The bytes.
    pub bytes: Vec<u8>,
}

/// Keeps what a repair is about to change. The caller of a writer implements it (a file under
/// the program's data folder, say); writing `saved` back at its offsets undoes the repair.
pub trait RepairJournal: std::fmt::Debug + Send + Sync {
    /// Keeps `saved`, the bytes a repair is about to change on `volume` (a short name of the
    /// volume, for the file's name). `Ok` only once they are durable: an error skips the
    /// repair.
    fn save(&self, volume: &str, saved: &[Saved]) -> Result<()>;

    /// One line that says what a repair did on `volume`, or why it was skipped.
    fn note(&self, volume: &str, line: &str);
}
