// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! The bar a writer has to meet, as code (feature `testkit`; for tests).
//!
//! - [`CutDevice`] is a target that loses power after a given number of
//!   writes.
//! - [`run_crash_cuts`] runs one operation once to count its writes, then
//!   again on a fresh image for each of up to [`MAX_CUTS`] points of failure,
//!   and hands every resulting image to a check.
//! - [`ops`] has the operations every writer is tried with, the tree of files
//!   each of them leaves, a reader-side [`ops::verify`], and the
//!   `expect.json` an outside checker compares the same image with.
//!
//! Nothing here panics on what a volume says; a writer that panics during a
//! cut run is reported as a failure of that cut.

// Test support: the sizes and indexes here are the kit's own, not a disk's.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::indexing_slicing
)]

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::error::{Error, IoContext, Result};
use crate::io::block::{BlockSource, BlockTarget, MemTarget, check_range};

#[cfg(feature = "model")]
pub mod model;

/// The most points of failure [`run_crash_cuts`] tries.
pub const MAX_CUTS: usize = 64;

/// What a [`CutDevice`] does with the writes after its last good one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CutMode {
    /// They fail, and so does every flush: the writer learns of it.
    Fail,
    /// They seem to succeed and never reach the medium, as in a write cache
    /// that loses power. The writer still reads back what it wrote.
    DropSilently,
    /// As [`CutMode::DropSilently`], except that the first lost write is
    /// torn: its first half, in whole sectors, reaches the medium. (A write
    /// of one sector is all or nothing, as on a disk.)
    TearSector,
}

#[derive(Default)]
struct CutState {
    writes: u64,
    cut: bool,
    /// Sectors as the writer believes them to be, where the medium differs.
    lost: BTreeMap<u64, Vec<u8>>,
}

/// A [`BlockTarget`] that passes its first writes on and then behaves as
/// [`CutMode`] says. Empty writes are not counted. The medium is `inner`.
pub struct CutDevice {
    inner: Arc<dyn BlockTarget>,
    after: u64,
    mode: CutMode,
    state: Mutex<CutState>,
}

impl CutDevice {
    /// A device whose writes number `after + 1` and later are cut.
    pub fn new(inner: Arc<dyn BlockTarget>, after: u64, mode: CutMode) -> Self {
        Self {
            inner,
            after,
            mode,
            state: Mutex::new(CutState::default()),
        }
    }

    /// A device that never cuts, to count an operation's writes.
    pub fn counting(inner: Arc<dyn BlockTarget>) -> Self {
        Self::new(inner, u64::MAX, CutMode::Fail)
    }

    /// The writes asked of the device so far, the cut ones included.
    pub fn writes(&self) -> u64 {
        self.state().writes
    }

    /// True once a write has been refused, dropped or torn.
    pub fn is_cut(&self) -> bool {
        self.state().cut
    }

    fn state(&self) -> MutexGuard<'_, CutState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn sector(&self) -> u64 {
        u64::from(self.inner.sector_size().max(1))
    }

    fn power_cut(offset: u64, len: usize) -> Error {
        Error::io(
            IoContext::Write {
                offset,
                len: len as u64,
            },
            std::io::Error::other("the power was cut"),
        )
    }

    /// Records `buf` at `offset` in the writer's view only.
    fn remember(&self, state: &mut CutState, offset: u64, buf: &[u8]) -> Result<()> {
        let sector = self.sector();
        let mut done = 0usize;
        while done < buf.len() {
            let at = offset + done as u64;
            let index = at / sector;
            let start = index * sector;
            let size = sector.min(self.inner.len() - start) as usize;
            let within = (at - start) as usize;
            let take = (size - within).min(buf.len() - done);
            let held = match state.lost.entry(index) {
                Entry::Occupied(held) => held.into_mut(),
                Entry::Vacant(gap) => {
                    let mut held = vec![0u8; size];
                    self.inner.read_at(start, &mut held)?;
                    gap.insert(held)
                }
            };
            held[within..within + take].copy_from_slice(&buf[done..done + take]);
            done += take;
        }
        Ok(())
    }
}

impl BlockSource for CutDevice {
    fn len(&self) -> u64 {
        self.inner.len()
    }

    fn sector_size(&self) -> u32 {
        self.inner.sector_size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.inner.read_at(offset, buf)?;
        let state = self.state();
        if state.lost.is_empty() || buf.is_empty() {
            return Ok(());
        }
        let sector = self.sector();
        let end = offset + buf.len() as u64;
        for (&index, held) in state.lost.range(offset / sector..=(end - 1) / sector) {
            let start = index * sector;
            let from = offset.max(start);
            let to = end.min(start + held.len() as u64);
            if from < to {
                buf[(from - offset) as usize..(to - offset) as usize]
                    .copy_from_slice(&held[(from - start) as usize..(to - start) as usize]);
            }
        }
        Ok(())
    }
}

impl BlockTarget for CutDevice {
    fn write_at(&self, offset: u64, buf: &[u8]) -> Result<()> {
        check_range(offset, buf.len(), self.inner.len())?;
        if buf.is_empty() {
            return Ok(());
        }
        let mut state = self.state();
        let number = state.writes;
        state.writes += 1;
        if number < self.after {
            return self.inner.write_at(offset, buf);
        }
        state.cut = true;
        match self.mode {
            CutMode::Fail => Err(Self::power_cut(offset, buf.len())),
            CutMode::DropSilently => self.remember(&mut state, offset, buf),
            CutMode::TearSector => {
                self.remember(&mut state, offset, buf)?;
                if number == self.after {
                    let sector = self.sector() as usize;
                    let kept = buf.len() / sector / 2 * sector;
                    self.inner.write_at(offset, &buf[..kept])?;
                }
                Ok(())
            }
        }
    }

    fn flush(&self) -> Result<()> {
        let state = self.state();
        if !state.cut {
            drop(state);
            return self.inner.flush();
        }
        match self.mode {
            CutMode::Fail => Err(Self::power_cut(0, 0)),
            CutMode::DropSilently | CutMode::TearSector => Ok(()),
        }
    }

    /// A length change counts as one write (a point of failure of its own).
    /// Once the power is cut it fails, or is silently dropped: the medium
    /// keeps its length, and a later write past that length fails as it would
    /// on any target.
    fn set_len(&self, len: u64) -> Result<()> {
        let mut state = self.state();
        let number = state.writes;
        state.writes += 1;
        if number < self.after {
            return self.inner.set_len(len);
        }
        state.cut = true;
        match self.mode {
            CutMode::Fail => Err(Self::power_cut(len, 0)),
            CutMode::DropSilently | CutMode::TearSector => Ok(()),
        }
    }
}

/// The points of failure for an operation of `writes` writes: how many writes
/// get through. All of `0..=writes` when there are at most [`MAX_CUTS`] of
/// them; otherwise an even spread that has 0, 1, `writes - 1` and `writes`.
pub fn cut_points(writes: u64) -> Vec<u64> {
    let most = MAX_CUTS as u64;
    let mut points: Vec<u64> = if writes < most {
        (0..=writes).collect()
    } else {
        let spread = most - 4;
        let mut points: Vec<u64> = (0..spread)
            .map(|i| (u128::from(writes) * u128::from(i + 1) / u128::from(spread + 1)) as u64)
            .collect();
        points.extend([0, 1, writes - 1, writes]);
        points
    };
    points.sort_unstable();
    points.dedup();
    points
}

/// One run that did not pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CutFailure {
    /// How many writes got through.
    pub after: u64,
    /// What the check said, or that the operation panicked.
    pub message: String,
}

/// What [`run_crash_cuts`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashCuts {
    /// The writes of the whole operation.
    pub writes: u64,
    /// The points tried.
    pub points: Vec<u64>,
    /// The points that failed, in order.
    pub failures: Vec<CutFailure>,
}

impl CrashCuts {
    /// True when every point passed.
    pub fn is_clean(&self) -> bool {
        self.failures.is_empty()
    }
}

impl fmt::Display for CrashCuts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} of {} cuts failed ({} writes)",
            self.failures.len(),
            self.points.len(),
            self.writes
        )?;
        for failure in self.failures.iter().take(8) {
            write!(f, "\n  after {} writes: {}", failure.after, failure.message)?;
        }
        Ok(())
    }
}

/// A judge of one cut run: how many writes got through, and the image that
/// is left. `Err` says what is wrong with it.
pub type CutCheck<'a> = dyn FnMut(u64, &[u8]) -> std::result::Result<(), String> + 'a;

/// Runs the operation once on a whole device to count its writes, then once
/// per [`cut_points`] on a fresh one that is cut there, and gives each
/// resulting image to `check` with the number of writes that got through.
///
/// `make_image` returns the volume as it is before the operation (set up and
/// closed). `op` mounts it writable on the target, does the operation and
/// closes; its writes, the mount's included, are the ones counted. It may
/// fail under a cut: only `check` judges. An error is returned only when the
/// uncut run fails.
pub fn run_crash_cuts(
    mode: CutMode,
    make_image: &mut dyn FnMut() -> Vec<u8>,
    op: &mut dyn FnMut(Arc<dyn BlockTarget>) -> Result<()>,
    check: &mut CutCheck<'_>,
) -> Result<CrashCuts> {
    let whole = Arc::new(CutDevice::counting(Arc::new(MemTarget::new(make_image()))));
    op(whole.clone())?;
    let writes = whole.writes();
    let points = cut_points(writes);
    let mut failures = Vec::new();
    for &after in &points {
        let medium = Arc::new(MemTarget::new(make_image()));
        let device = Arc::new(CutDevice::new(medium.clone(), after, mode));
        if catch_unwind(AssertUnwindSafe(|| op(device))).is_err() {
            failures.push(CutFailure {
                after,
                message: "the operation panicked".into(),
            });
            continue;
        }
        if let Err(message) = check(after, &medium.snapshot()) {
            failures.push(CutFailure { after, message });
        }
    }
    Ok(CrashCuts {
        writes,
        points,
        failures,
    })
}

pub mod ops {
    //! The operations every writer is tried with, as data: what to set up,
    //! what to do, and the files there should be before and after.

    use std::collections::BTreeMap;
    use std::io::Read;
    use std::ops::ControlFlow;
    use std::path::Path;

    use sha2::{Digest, Sha256};

    use crate::error::{Error, Result};
    use crate::fs::{DirBatch, DirProgress, FileSystem, NewTimes, NodeId, NodeKind, Stream};

    /// The length of the large file of [`standard`].
    pub const LARGE_FILE: u64 = 64 << 20;
    /// The files of the large folder of [`standard`].
    pub const MANY_FILES: u32 = 10_000;

    /// Most entries [`verify`] looks at.
    const MAX_ENTRIES: usize = 1 << 20;
    /// Deepest folder [`verify`] looks into.
    const MAX_DEPTH: usize = 32;
    const CHUNK: usize = 64 << 10;

    /// The contents of a file: `len` bytes that follow from `seed`, so that
    /// no two blocks look alike and nothing has to be held in memory.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Data {
        /// The length in bytes.
        pub len: u64,
        /// Which contents.
        pub seed: u64,
    }

    impl Data {
        /// Bytes `at..at + out.len()` of the contents.
        pub fn fill(&self, at: u64, out: &mut [u8]) {
            let mut word = [0u8; 8];
            let mut held = u64::MAX;
            for (i, byte) in out.iter_mut().enumerate() {
                let position = at + i as u64;
                if position / 8 != held {
                    held = position / 8;
                    word = mix(self.seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ held).to_le_bytes();
                }
                *byte = word[(position % 8) as usize];
            }
        }

        /// A reader of the contents.
        pub fn reader(&self) -> DataReader {
            DataReader { data: *self, at: 0 }
        }

        /// All the contents (for small files).
        pub fn bytes(&self) -> Vec<u8> {
            let mut out = vec![0u8; self.len as usize];
            self.fill(0, &mut out);
            out
        }

        /// Their SHA-256, in lower-case hex.
        pub fn sha256(&self) -> String {
            let mut hash = Sha256::new();
            let mut chunk = vec![0u8; CHUNK];
            let mut at = 0u64;
            while at < self.len {
                let take = (self.len - at).min(CHUNK as u64) as usize;
                self.fill(at, &mut chunk[..take]);
                hash.update(&chunk[..take]);
                at += take as u64;
            }
            hash.finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        }
    }

    fn mix(seed: u64) -> u64 {
        let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Streams a [`Data`].
    pub struct DataReader {
        data: Data,
        at: u64,
    }

    impl Read for DataReader {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let take = (self.data.len - self.at).min(out.len() as u64) as usize;
            self.data.fill(self.at, &mut out[..take]);
            self.at += take as u64;
            Ok(take)
        }
    }

    /// One thing in a [`Tree`].
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Item {
        /// A folder.
        Folder,
        /// A file with these contents.
        File(Data),
    }

    /// The files and folders a volume should hold, by path from the top
    /// folder with `/` between the names.
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct Tree(pub BTreeMap<String, Item>);

    impl Tree {
        /// What is the same in `self` and `other`: what an operation that
        /// turns one into the other must leave alone, however it is cut off.
        pub fn unchanged(&self, other: &Tree) -> Tree {
            Tree(
                self.0
                    .iter()
                    .filter(|(path, item)| other.0.get(*path) == Some(item))
                    .map(|(path, item)| (path.clone(), *item))
                    .collect(),
            )
        }

        /// The paths of `before` that are not in `self`.
        pub fn gone_since(&self, before: &Tree) -> Vec<String> {
            before
                .0
                .keys()
                .filter(|path| !self.0.contains_key(*path))
                .cloned()
                .collect()
        }

        fn apply(&mut self, step: &Step) {
            match step {
                Step::Folder(path) => {
                    self.0.insert(path.clone(), Item::Folder);
                }
                Step::Create(path, data) | Step::Overwrite(path, data) => {
                    self.0.insert(path.clone(), Item::File(*data));
                }
                Step::Rename(from, to) => {
                    let below = format!("{from}/");
                    let moved: Vec<String> = self
                        .0
                        .keys()
                        .filter(|path| *path == from || path.starts_with(&below))
                        .cloned()
                        .collect();
                    for path in moved {
                        if let Some(item) = self.0.remove(&path) {
                            self.0.insert(format!("{to}{}", &path[from.len()..]), item);
                        }
                    }
                }
                Step::Remove(path) => {
                    self.0.remove(path);
                }
            }
        }

        /// The `expect.json` of this tree, as `tools/y4/check-linux.sh
        /// --expect` and the Windows check queue read it: every file with its
        /// size and SHA-256, and `absent` as the paths that must not exist.
        /// `name` is the image's base name, `format` the checker's name for
        /// the format.
        pub fn expect_json(&self, name: &str, format: &str, absent: &[String]) -> String {
            let files: Vec<String> = self
                .0
                .iter()
                .filter_map(|(path, item)| match item {
                    Item::File(data) => Some(format!(
                        "    {{ \"path\": {}, \"size\": {}, \"sha256\": \"{}\" }}",
                        quoted(path),
                        data.len,
                        data.sha256()
                    )),
                    Item::Folder => None,
                })
                .collect();
            let absent: Vec<String> = absent.iter().map(|path| quoted(path)).collect();
            format!(
                "{{\n  \"name\": {},\n  \"format\": {},\n  \"files\": [\n{}\n  ],\n  \"absent\": [{}]\n}}\n",
                quoted(name),
                quoted(format),
                files.join(",\n"),
                absent.join(", ")
            )
        }
    }

    fn quoted(text: &str) -> String {
        let mut out = String::from("\"");
        for c in text.chars() {
            match c {
                '"' | '\\' => {
                    out.push('\\');
                    out.push(c);
                }
                c if c < ' ' => out.push_str(&format!("\\u{:04x}", u32::from(c))),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }

    /// Writes `<name>.img` and `<name>.expect.json` into `dir`, for an
    /// outside checker.
    pub fn dump(
        dir: &Path,
        name: &str,
        format: &str,
        image: &[u8],
        expect: &Tree,
        absent: &[String],
    ) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        std::fs::write(dir.join(format!("{name}.img")), image)?;
        std::fs::write(
            dir.join(format!("{name}.expect.json")),
            expect.expect_json(name, format, absent),
        )
    }

    /// One write of a user's.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Step {
        /// Make a folder.
        Folder(String),
        /// Make a file.
        Create(String, Data),
        /// Replace a file's contents.
        Overwrite(String, Data),
        /// Rename or move.
        Rename(String, String),
        /// Remove a file or an empty folder.
        Remove(String),
    }

    /// An operation to try a writer with.
    #[derive(Debug, Clone)]
    pub struct Op {
        /// A short name, usable in a file name.
        pub name: &'static str,
        /// What the volume holds first.
        pub setup: Vec<Step>,
        /// The operation itself.
        pub steps: Vec<Step>,
        /// Large: a lane may give it fewer cut runs, or a bigger volume.
        pub heavy: bool,
    }

    impl Op {
        /// The tree after [`Op::setup`].
        pub fn before(&self) -> Tree {
            let mut tree = Tree::default();
            for step in &self.setup {
                tree.apply(step);
            }
            tree
        }

        /// The tree after the operation.
        pub fn after(&self) -> Tree {
            let mut tree = self.before();
            for step in &self.steps {
                tree.apply(step);
            }
            tree
        }

        /// Does the setup on a volume mounted writable. Does not close.
        pub fn prepare(&self, fs: &dyn FileSystem) -> Result<()> {
            self.setup.iter().try_for_each(|step| perform(fs, step))
        }

        /// Does the operation on a volume mounted writable. Does not close.
        pub fn run(&self, fs: &dyn FileSystem) -> Result<()> {
            self.steps.iter().try_for_each(|step| perform(fs, step))
        }
    }

    /// The node at `path`.
    pub fn find(fs: &dyn FileSystem, path: &str) -> Result<NodeId> {
        let mut at = fs.root();
        for name in path.split('/').filter(|name| !name.is_empty()) {
            at = fs
                .lookup(at, name)?
                .ok_or_else(|| Error::unsupported(format!("{path}: not found")))?;
        }
        Ok(at)
    }

    fn split(path: &str) -> (&str, &str) {
        path.rsplit_once('/').unwrap_or(("", path))
    }

    /// Does one step through the volume's writer.
    pub fn perform(fs: &dyn FileSystem, step: &Step) -> Result<()> {
        let writer = fs.writer().ok_or_else(|| Error::ReadOnly {
            reason: "the volume is not mounted writable".into(),
        })?;
        let times = NewTimes::default();
        let mut go = |_: u64| ControlFlow::Continue(());
        match step {
            Step::Folder(path) => {
                let (parent, name) = split(path);
                writer.create_dir(find(fs, parent)?, name, &times)?;
            }
            Step::Create(path, data) => {
                let (parent, name) = split(path);
                writer.create_file(
                    find(fs, parent)?,
                    name,
                    &mut data.reader(),
                    data.len,
                    &times,
                    &mut go,
                )?;
            }
            Step::Overwrite(path, data) => {
                writer.overwrite(
                    find(fs, path)?,
                    &mut data.reader(),
                    data.len,
                    &times,
                    &mut go,
                )?;
            }
            Step::Rename(from, to) => {
                let (parent, name) = split(to);
                writer.rename(find(fs, from)?, find(fs, parent)?, name)?;
            }
            Step::Remove(path) => writer.remove(find(fs, path)?)?,
        }
        Ok(())
    }

    /// The operations of the release bar, for a volume with blocks (or
    /// clusters) of `block` bytes. Each sets up a file `bystander` beside what
    /// it works on, which no operation touches.
    pub fn standard(block: u64) -> Vec<Op> {
        let data = |len, seed| Data { len, seed };
        let path = String::from;
        let bystander = Step::Create(path("bystander"), data(block + 1, 1));
        let op = |name, setup: Vec<Step>, steps: Vec<Step>| {
            let mut all = vec![bystander.clone()];
            all.extend(setup);
            Op {
                name,
                setup: all,
                steps,
                heavy: false,
            }
        };
        let create = |name, len| op(name, vec![], vec![Step::Create(path("made"), data(len, 2))]);
        let mut list = vec![
            create("create-empty", 0),
            create("create-one-byte", 1),
            create("create-one-block", block),
            create("create-blocks-and-a-byte", 3 * block + 1),
            create("create-large", LARGE_FILE),
            op("create-folder", vec![], vec![Step::Folder(path("folder"))]),
            op(
                "overwrite-grow",
                vec![Step::Create(path("grows"), data(block, 3))],
                vec![Step::Overwrite(path("grows"), data(5 * block + 3, 4))],
            ),
            op(
                "overwrite-shrink",
                vec![Step::Create(path("shrinks"), data(5 * block + 3, 5))],
                vec![Step::Overwrite(path("shrinks"), data(7, 6))],
            ),
            op(
                "rename-in-place",
                vec![Step::Create(path("old name"), data(block, 7))],
                vec![Step::Rename(path("old name"), path("new name"))],
            ),
            op(
                "move-across-folders",
                vec![
                    Step::Folder(path("from")),
                    Step::Folder(path("to")),
                    Step::Create(path("from/moves"), data(block, 8)),
                ],
                vec![Step::Rename(path("from/moves"), path("to/moves"))],
            ),
            op(
                "remove-file",
                vec![Step::Create(path("goes"), data(3 * block, 9))],
                vec![Step::Remove(path("goes"))],
            ),
            op(
                "remove-empty-folder",
                vec![Step::Folder(path("empty"))],
                vec![Step::Remove(path("empty"))],
            ),
            many_files(MANY_FILES),
        ];
        for op in &mut list {
            op.heavy |= op.name == "create-large";
        }
        list
    }

    /// A folder filled with `count` small files, for the growth of a
    /// directory.
    pub fn many_files(count: u32) -> Op {
        let mut steps = vec![Step::Folder("many".into())];
        steps.extend((0..count).map(|i| {
            Step::Create(
                format!("many/file {i:05}"),
                Data {
                    len: 16,
                    seed: u64::from(i),
                },
            )
        }));
        Op {
            name: "many-files",
            setup: Vec::new(),
            steps,
            heavy: true,
        }
    }

    /// The names in the top folder: what a fresh volume has of its own, to
    /// give [`verify`] as `ignore`.
    pub fn top_names(fs: &dyn FileSystem) -> Result<Vec<String>> {
        Ok(list(fs, fs.root())?
            .into_iter()
            .map(|(_, name, _)| name)
            .collect())
    }

    fn list(fs: &dyn FileSystem, dir: NodeId) -> Result<Vec<(NodeId, String, NodeKind)>> {
        let mut stream = fs.read_dir(dir)?;
        let mut batch = DirBatch::new();
        let mut out = Vec::new();
        loop {
            batch.clear();
            let progress = stream.next_batch(&mut batch, 1024)?;
            out.extend(
                batch
                    .iter()
                    .map(|entry| (entry.node, entry.name.to_owned(), entry.kind)),
            );
            if out.len() > MAX_ENTRIES {
                return Err(Error::unsupported("a folder that does not end"));
            }
            if progress != DirProgress::More || batch.iter().next().is_none() {
                return Ok(out);
            }
        }
    }

    fn compare(fs: &dyn FileSystem, node: NodeId, data: &Data) -> Result<Option<String>> {
        let source = fs.open(node, Stream::Data)?;
        if source.len() != data.len {
            return Ok(Some(format!(
                "{} bytes, expected {}",
                source.len(),
                data.len
            )));
        }
        let mut got = vec![0u8; CHUNK];
        let mut want = vec![0u8; CHUNK];
        let mut at = 0u64;
        while at < data.len {
            let take = (data.len - at).min(CHUNK as u64) as usize;
            source.read_at(at, &mut got[..take])?;
            data.fill(at, &mut want[..take]);
            if got[..take] != want[..take] {
                return Ok(Some(format!("wrong bytes near offset {at}")));
            }
            at += take as u64;
        }
        Ok(None)
    }

    /// Reads the volume back and says every way it differs from `tree`: what
    /// is missing or wrong and, when `exact`, what is there that should not
    /// be. `ignore` names entries of the top folder that are the volume's own
    /// ([`top_names`] of a fresh one). An empty answer: as expected.
    pub fn verify(fs: &dyn FileSystem, tree: &Tree, exact: bool, ignore: &[String]) -> Vec<String> {
        // One walk of the volume first: finding each path by its names would
        // read a folder of thousands once per file.
        let mut listed = BTreeMap::new();
        let mut walked = Vec::new();
        let mut folders = vec![(fs.root(), String::new(), 0usize)];
        let mut seen = 0usize;
        while let Some((dir, prefix, depth)) = folders.pop() {
            let entries = match list(fs, dir) {
                Ok(entries) => entries,
                Err(error) => {
                    walked.push(format!("/{prefix}: {error}"));
                    continue;
                }
            };
            for (node, name, kind) in entries {
                seen += 1;
                if depth == 0 && ignore.contains(&name) {
                    continue;
                }
                let path = format!("{prefix}{name}");
                if !tree.0.contains_key(&path) {
                    walked.push(format!("{path}: should not be there"));
                } else if kind == NodeKind::Directory && depth < MAX_DEPTH && seen < MAX_ENTRIES {
                    folders.push((node, format!("{path}/"), depth + 1));
                }
                listed.insert(path, node);
            }
        }
        let mut problems = Vec::new();
        for (path, item) in &tree.0 {
            let found = (|| -> Result<Option<String>> {
                // A path the walk did not give is looked up by name, as a
                // format that matches names by its own rules answers it.
                let node = match listed.get(path) {
                    Some(&node) => node,
                    None => find(fs, path)?,
                };
                let kind = fs.metadata(node)?.kind;
                match item {
                    Item::Folder if kind == NodeKind::Directory => Ok(None),
                    Item::File(data) if kind == NodeKind::File => compare(fs, node, data),
                    _ => Ok(Some(format!("is a {kind:?}"))),
                }
            })();
            match found {
                Ok(None) => {}
                Ok(Some(wrong)) => problems.push(format!("{path}: {wrong}")),
                Err(error) => problems.push(format!("{path}: {error}")),
            }
        }
        if exact {
            problems.append(&mut walked);
        }
        problems
    }
}

#[cfg(test)]
mod tests {
    use super::ops::{Data, Item, Step, Tree};
    use super::*;

    fn medium() -> Arc<MemTarget> {
        Arc::new(MemTarget::new(vec![0u8; 8192]))
    }

    #[test]
    fn a_length_change_is_a_write_of_its_own() {
        for mode in [CutMode::Fail, CutMode::DropSilently, CutMode::TearSector] {
            let mem = medium();
            let device = CutDevice::new(mem.clone(), 1, mode);
            device.write_at(0, &[1; 512]).unwrap();
            // The second operation is the length change: it is the cut one.
            let grown = device.set_len(16384);
            assert_eq!(grown.is_err(), mode == CutMode::Fail, "{mode:?}");
            assert!(device.is_cut());
            assert_eq!(mem.len(), 8192, "the medium keeps its length");
            assert_eq!(device.writes(), 2);
        }
        let mem = medium();
        let device = CutDevice::new(mem.clone(), 5, CutMode::Fail);
        device.set_len(16384).unwrap();
        assert_eq!(device.len(), 16384);
        device.write_at(16000, &[9; 384]).unwrap();
        assert!(!device.is_cut());
    }

    #[test]
    fn a_failing_cut_stops_writes_and_flushes() {
        let mem = medium();
        let device = CutDevice::new(mem.clone(), 1, CutMode::Fail);
        device.write_at(0, &[1; 512]).unwrap();
        device.flush().unwrap();
        assert!(!device.is_cut());
        assert!(device.write_at(512, &[2; 512]).is_err());
        assert!(device.write_at(1024, &[3; 512]).is_err());
        assert!(device.flush().is_err());
        assert!(device.is_cut());
        assert_eq!(device.writes(), 3);
        // Out of range is refused as on any target, and not counted.
        assert!(device.write_at(8191, &[0; 2]).is_err());
        assert_eq!(device.writes(), 3);
        let bytes = mem.snapshot();
        assert_eq!((bytes[0], bytes[512], bytes[1024]), (1, 0, 0));
    }

    #[test]
    fn dropped_writes_are_still_read_back_by_the_writer() {
        let mem = medium();
        let device = CutDevice::new(mem.clone(), 0, CutMode::DropSilently);
        // Unaligned, over three sectors; then over part of it again.
        device.write_at(500, &[7; 600]).unwrap();
        device.write_at(600, &[9; 10]).unwrap();
        device.flush().unwrap();
        let mut seen = [0u8; 700];
        device.read_at(450, &mut seen).unwrap();
        assert_eq!((seen[49], seen[50], seen[150], seen[160]), (0, 7, 9, 7));
        assert_eq!((seen[649], seen[650]), (7, 0));
        assert!(
            mem.snapshot().iter().all(|&b| b == 0),
            "nothing reached the medium"
        );
    }

    #[test]
    fn a_torn_write_keeps_its_first_half_in_whole_sectors() {
        let mem = medium();
        let device = CutDevice::new(mem.clone(), 0, CutMode::TearSector);
        device.write_at(1024, &[5; 2048]).unwrap();
        device.write_at(4096, &[6; 1024]).unwrap();
        let bytes = mem.snapshot();
        assert_eq!(
            (bytes[1024], bytes[2047], bytes[2048], bytes[4096]),
            (5, 5, 0, 0)
        );
        let mut seen = [0u8; 1];
        device.read_at(3000, &mut seen).unwrap();
        assert_eq!(seen, [5]);
        // One sector is all or nothing.
        let mem = medium();
        CutDevice::new(mem.clone(), 0, CutMode::TearSector)
            .write_at(0, &[1; 512])
            .unwrap();
        assert!(mem.snapshot().iter().all(|&b| b == 0));
    }

    #[test]
    fn cut_points_are_bounded_and_have_both_ends() {
        assert_eq!(cut_points(0), [0]);
        assert_eq!(cut_points(1), [0, 1]);
        assert_eq!(cut_points(63).len(), 64);
        for writes in [64, 65, 1000, u64::MAX] {
            let points = cut_points(writes);
            assert!(points.len() <= MAX_CUTS, "{writes}: {}", points.len());
            for must in [0, 1, writes - 1, writes] {
                assert!(points.contains(&must), "{writes} lacks {must}");
            }
            assert!(points.windows(2).all(|pair| pair[0] < pair[1]));
        }
    }

    #[test]
    fn crash_cuts_report_failing_points_and_panics() {
        let report = run_crash_cuts(
            CutMode::Fail,
            &mut || vec![0u8; 4096],
            &mut |device| {
                device.write_at(0, &[1; 512])?;
                if device.write_at(512, &[2; 512]).is_err() {
                    panic!("a writer that cannot take an error");
                }
                device.write_at(1024, &[3; 512])
            },
            &mut |after, image| {
                if image[0] == 1 && image[1024] == 0 {
                    Err(format!("half done after {after}"))
                } else {
                    Ok(())
                }
            },
        )
        .unwrap();
        assert_eq!(report.writes, 3);
        assert_eq!(report.points, [0, 1, 2, 3]);
        let failed: Vec<(u64, &str)> = report
            .failures
            .iter()
            .map(|f| (f.after, f.message.as_str()))
            .collect();
        // After 0 writes the first one's error ends the operation properly.
        assert_eq!(
            failed,
            [(1, "the operation panicked"), (2, "half done after 2")]
        );
        assert!(report.to_string().starts_with("2 of 4 cuts failed"));
        // An uncut run that fails is the caller's error.
        let broken = run_crash_cuts(
            CutMode::Fail,
            &mut || vec![0u8; 512],
            &mut |device| device.write_at(512, &[0]),
            &mut |_, _| Ok(()),
        );
        assert!(broken.is_err());
    }

    #[test]
    fn the_standard_operations_describe_their_own_results() {
        let ops = ops::standard(4096);
        let moved = ops
            .iter()
            .find(|o| o.name == "move-across-folders")
            .unwrap();
        let (before, after) = (moved.before(), moved.after());
        assert_eq!(after.gone_since(&before), ["from/moves"]);
        assert!(after.0.contains_key("to/moves"));
        let stable = before.unchanged(&after);
        assert!(stable.0.contains_key("bystander") && stable.0.contains_key("from"));
        assert!(!stable.0.contains_key("from/moves"));
        // Renaming a folder takes what is below it.
        let folder = ops::Op {
            name: "x",
            setup: vec![
                Step::Folder("a".into()),
                Step::Folder("ab".into()),
                Step::Create("a/f".into(), Data { len: 1, seed: 1 }),
            ],
            steps: vec![Step::Rename("a".into(), "b".into())],
            heavy: false,
        };
        let names: Vec<String> = folder.after().0.into_keys().collect();
        assert_eq!(names, ["ab", "b", "b/f"]);
        assert_eq!(ops.iter().filter(|o| o.heavy).count(), 2);
    }

    #[test]
    fn contents_read_the_same_in_any_pieces_and_expect_json_names_them() {
        let data = Data { len: 100, seed: 42 };
        let whole = data.bytes();
        let mut tail = [0u8; 33];
        data.fill(67, &mut tail);
        assert_eq!(tail, whole[67..]);
        let mut streamed = Vec::new();
        std::io::Read::read_to_end(&mut data.reader(), &mut streamed).unwrap();
        assert_eq!(streamed, whole);
        assert_ne!(whole, Data { len: 100, seed: 43 }.bytes());
        // The digest of no bytes is the well-known one.
        assert!(Data { len: 0, seed: 7 }.sha256().starts_with("e3b0c442"));
        let tree = Tree(
            [
                ("d".to_owned(), Item::Folder),
                ("d/a \"b\"".to_owned(), Item::File(data)),
            ]
            .into(),
        );
        let json = tree.expect_json("f1", "fat32", &["gone".into()]);
        assert!(json.contains(r#""name": "f1""#) && json.contains(r#""format": "fat32""#));
        assert!(json.contains(r#""path": "d/a \"b\"", "size": 100"#));
        assert!(json.contains(r#""absent": ["gone"]"#));
        assert!(!json.contains(r#""path": "d""#));
    }
}
