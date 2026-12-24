// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Random sequences of writes, run on a writer and on a model of the tree,
//! and compared (feature `model`; for tests).
//!
//! A sequence is made from a seed. Its steps make files and folders, replace
//! and resize a file's contents (the write trait has no partial write, so
//! both are [`FileSystemWrite::overwrite`] with a new length), rename, move,
//! remove, set attributes and dates, cancel a write half way, and close and
//! mount the volume again. Before each call the model says whether the writer
//! has to do it or which refusal it has to give, and after each call the
//! volume has to show the model's tree: names, contents, kinds, sizes, dates
//! and attributes. A refused step must leave the tree as it was. At the end
//! the writer's own check has to be clean, the volume is closed, and a fresh
//! reader and a fresh writable mount have to see the same. A failure is
//! shrunk to a few steps and names the seed that repeats it.
//!
//! A format implements [`Format`] from its specification, not from its
//! writer's code: a rule copied from the writer would hide the writer's
//! mistake.
//!
//! ```ignore
//! let command = "cargo test -p atlas-fat model_fat16";
//! if let Err(failure) = run(&Fat16, &Options::from_env(64), command) {
//!     panic!("{failure}");
//! }
//! ```
//!
//! The environment sets the run: `ATLAS_MODEL_SEED` (the first seed; alone
//! it runs that one sequence), `ATLAS_MODEL_CASES` (sequences, one per seed)
//! and `ATLAS_MODEL_STEPS` (the most steps in one).
//!
//! An outside checker judges volumes the writer made: `ATLAS_MODEL_OUT=<folder>`
//! writes the closed volume of the first `ATLAS_MODEL_SAMPLE` sequences (16)
//! to `<folder>/<format>-seed<seed>.img`. [`run_sampling`] takes the same
//! as an argument.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::ops::ControlFlow;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed, TestCaseError, TestError, TestRunner};

use super::ops::{self, Data, Item as TreeItem, Tree};
use crate::error::{Error, Result};
use crate::fs::{
    EntryFlags, FileAttributes, FileSystem, FileSystemWrite, NewTimes, NodeId, SetTimes, Timestamp,
};
use crate::io::block::{BlockSource, BlockTarget, MemSource, MemTarget};

/// The items one sequence can hold at once.
const SLOTS: u8 = 24;
/// The most steps of a sequence, unless the environment says otherwise.
const STEPS: usize = 60;
/// The most shrinking tries of one failure, and the longest shrinking takes.
const SHRINKS: u32 = 1024;
const SHRINK_MILLIS: u32 = 60_000;

/// Which date of an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateField {
    /// When it was made.
    Created,
    /// When its contents last changed.
    Modified,
    /// When it was last read.
    Accessed,
}

/// What the model knows about a step that a full volume refused.
#[derive(Debug, Clone, Copy)]
pub struct Full<'a> {
    /// The free bytes the volume reported before the step.
    pub free: Option<u64>,
    /// The bytes of file data the step needed.
    pub needed: u64,
    /// True when the step put a new name into the top folder.
    pub in_root: bool,
    /// The name the step added, if it added one.
    pub name: Option<&'a str>,
    /// The names already in that folder.
    pub siblings: &'a [String],
}

/// How a format behaves, as the model predicts it.
pub trait Format: Sync {
    /// A short name for failures ("FAT16").
    fn name(&self) -> &str;

    /// A new empty volume.
    fn blank(&self) -> Vec<u8>;

    /// Mounts the volume for writing.
    fn mount(&self, target: Arc<dyn BlockTarget>) -> Result<Box<dyn FileSystem>>;

    /// Mounts it read-only, with a reader that saw nothing of the writer.
    fn read(&self, source: Arc<dyn BlockSource>) -> Result<Box<dyn FileSystem>>;

    /// The block or cluster size: file lengths are chosen around it.
    fn block(&self) -> u64;

    /// Whether the format stores this name at all.
    fn takes(&self, name: &str) -> bool {
        !matches!(name, "" | "." | "..") && !name.contains(['/', '\0']) && name.len() <= 255
    }

    /// Names with equal keys are one name (case folding, normalisation).
    fn key(&self, name: &str) -> String {
        name.to_owned()
    }

    /// The names the sequences choose from.
    fn names(&self) -> Vec<String> {
        default_names()
    }

    /// The top folder's entries the format keeps for itself (`lost+found`).
    fn ignored(&self) -> Vec<String> {
        Vec::new()
    }

    /// What a date reads back as once stored; `None` when it is not compared.
    fn stored(&self, _field: DateField, date: Timestamp) -> Option<Timestamp> {
        Some(date)
    }

    /// Whether [`FileSystemWrite::set_times`] works.
    fn sets_times(&self) -> bool {
        true
    }

    /// Whether making, renaming and removing change the dates of the folder.
    fn touches_parent(&self) -> bool {
        false
    }

    /// The attribute bits [`FileSystemWrite::set_attributes`] keeps (0: the
    /// format has none).
    fn kept_attributes(&self, _folder: bool) -> u32 {
        0
    }

    /// The attribute bits a new item carries.
    fn new_attributes(&self, _folder: bool) -> u32 {
        0
    }

    /// The attribute bits replacing a file's contents adds.
    fn overwrite_attributes(&self) -> u32 {
        0
    }

    /// The attribute bits that make a listing call an item hidden.
    fn hidden_attributes(&self) -> u32 {
        FileAttributes::HIDDEN
    }

    /// The attribute bits of `node` as stored. `image` is the volume's bytes,
    /// for a format whose reader reports none.
    fn stored_attributes(
        &self,
        fs: &dyn FileSystem,
        _image: &dyn BlockSource,
        node: NodeId,
    ) -> Result<Option<u32>> {
        Ok(fs.file_attributes(node)?.map(|a| a.0))
    }

    /// Whether the volume may really have been full.
    fn may_be_full(&self, full: &Full<'_>) -> bool {
        let slack = self.block().saturating_mul(4);
        full.free
            .is_some_and(|free| free < full.needed.saturating_add(slack))
    }
}

/// Names that collide, differ only in case, need more than one directory
/// entry, or are refused by some formats.
pub fn default_names() -> Vec<String> {
    let mut names: Vec<String> = [
        "a",
        "A",
        "b.txt",
        "B.TXT",
        "c",
        "readme.md",
        "data.bin",
        "with space.dat",
        "longfilename1.txt",
        "longfilename2.txt",
        ".hidden",
        "ünïcode.txt",
        "Ünïcode.TXT",
        "emoji 😀.png",
        "a name long enough to need several directory entries to be stored.document",
        "trailing.",
        "bad:name",
        "CON",
    ]
    .iter()
    .map(|&s| s.to_owned())
    .collect();
    names.push("x".repeat(255));
    names.push("y".repeat(256));
    names
}

/// How many sequences to run, and from which seed.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// The first seed; sequence `i` uses `seed + i`.
    pub seed: u64,
    /// How many sequences.
    pub cases: u64,
    /// The most steps in one.
    pub steps: usize,
}

impl Options {
    /// `cases` sequences from seed 1, or what the environment asks for.
    pub fn from_env(cases: u64) -> Self {
        let read = |name: &str| {
            let value = std::env::var(name).ok()?;
            #[allow(clippy::expect_used)] // A typo must not quietly run other seeds.
            Some(
                value
                    .trim()
                    .parse::<u64>()
                    .expect("ATLAS_MODEL_* is a number"),
            )
        };
        let seed = read("ATLAS_MODEL_SEED");
        Self {
            seed: seed.unwrap_or(1),
            cases: read("ATLAS_MODEL_CASES").unwrap_or(if seed.is_some() { 1 } else { cases }),
            steps: read("ATLAS_MODEL_STEPS").map_or(STEPS, |n| n.clamp(1, 10_000) as usize),
        }
    }
}

/// Which volumes a run keeps for an outside checker.
#[derive(Debug, Clone)]
pub struct Sample {
    /// Where the images go; made if it is not there.
    pub folder: PathBuf,
    /// How many of the first sequences leave an image.
    pub count: u64,
}

impl Sample {
    /// What `ATLAS_MODEL_OUT` and `ATLAS_MODEL_SAMPLE` ask for.
    pub fn from_env() -> Option<Self> {
        let folder = std::env::var_os("ATLAS_MODEL_OUT")?;
        let count = std::env::var("ATLAS_MODEL_SAMPLE").ok().map(|value| {
            #[allow(clippy::expect_used)] // A typo must not quietly keep nothing.
            value
                .trim()
                .parse::<u64>()
                .expect("ATLAS_MODEL_SAMPLE is a number")
        });
        Some(Self {
            folder: folder.into(),
            count: count.unwrap_or(16),
        })
    }

    /// The file for the sequence of `seed` on the format called `name`.
    pub fn path(&self, name: &str, seed: u64) -> PathBuf {
        let name: String = name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        self.folder.join(format!("{name}-seed{seed}.img"))
    }

    fn write(&self, path: &Path, image: &[u8]) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.folder)?;
        std::fs::write(path, image)
    }
}

/// What a run without a difference did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Report {
    /// Sequences run.
    pub sequences: u64,
    /// Steps the writer did.
    pub done: u64,
    /// Steps it refused, as it had to.
    pub refused: u64,
    /// Steps a full volume refused.
    pub full: u64,
    /// Writes cancelled half way.
    pub cancelled: u64,
    /// Times a volume was closed and mounted again.
    pub remounts: u64,
}

impl Report {
    fn add(&mut self, other: Report) {
        self.sequences += other.sequences;
        self.done += other.done;
        self.refused += other.refused;
        self.full += other.full;
        self.cancelled += other.cancelled;
        self.remounts += other.remounts;
    }
}

/// A difference between the writer and the model, shrunk.
#[derive(Debug, Clone)]
pub struct Failure {
    /// [`Format::name`].
    pub format: String,
    /// The seed of the sequence.
    pub seed: u64,
    /// The steps of the shrunk sequence, as they ran.
    pub steps: Vec<String>,
    /// What differed.
    pub message: String,
    /// The command that runs this sequence again.
    pub repeat: String,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "{}: seed {}: {}\nsteps ({}):",
            self.format,
            self.seed,
            self.message,
            self.steps.len()
        )?;
        for (i, step) in self.steps.iter().enumerate() {
            writeln!(f, "  {}. {step}", i + 1)?;
        }
        write!(f, "repeat: {}", self.repeat)
    }
}

/// One step, before the slots it names are looked up. A slot is a place for
/// one item. A step that acts on an item takes the first fitting slot from
/// the one it names, so that most steps do something and a step keeps its
/// target when shrinking drops steps it does not depend on.
#[derive(Debug, Clone)]
enum Step {
    Folder {
        slot: u8,
        parent: Option<u8>,
        name: usize,
        created: Timestamp,
        modified: Timestamp,
    },
    File {
        slot: u8,
        parent: Option<u8>,
        name: usize,
        data: Data,
        created: Timestamp,
        modified: Timestamp,
    },
    Overwrite {
        slot: u8,
        data: Data,
        modified: Timestamp,
    },
    Rename {
        slot: u8,
        parent: Option<u8>,
        name: usize,
    },
    Remove {
        slot: u8,
    },
    Attributes {
        slot: u8,
        bits: u32,
    },
    Times {
        slot: u8,
        created: Option<Timestamp>,
        modified: Option<Timestamp>,
        accessed: Option<Timestamp>,
    },
    /// Cancels the overwrite of a file, or the making of one.
    Cancel {
        slot: u8,
        parent: Option<u8>,
        name: usize,
        data: Data,
    },
    Remount,
}

fn date() -> impl Strategy<Value = Timestamp> {
    // 1970 to 2112: past both ends of the narrow ranges some formats have.
    (0i64..4_500_000_000, 0u32..1_000_000_000)
        .prop_map(|(secs, nanos)| Timestamp::from_unix(secs, nanos))
}

fn contents(block: u64) -> impl Strategy<Value = Data> {
    let block = block.max(2);
    let len = prop_oneof![
        2 => Just(0),
        2 => Just(1),
        2 => Just(block - 1),
        2 => Just(block),
        2 => Just(block + 1),
        6 => 0..block * 4,
        1 => block * 16..block * 64,
    ];
    (len, any::<u64>()).prop_map(|(len, seed)| Data { len, seed })
}

fn sequence(block: u64, names: usize, steps: usize) -> impl Strategy<Value = Vec<Step>> {
    let slot = 0..SLOTS;
    let parent = proptest::option::of(0..SLOTS);
    let name = 0..names.max(1);
    let step = prop_oneof![
        4 => (slot.clone(), parent.clone(), name.clone(), date(), date()).prop_map(
            |(slot, parent, name, created, modified)| Step::Folder {
                slot, parent, name, created, modified,
            }
        ),
        6 => (slot.clone(), parent.clone(), name.clone(), contents(block), date(), date()).prop_map(
            |(slot, parent, name, data, created, modified)| Step::File {
                slot, parent, name, data, created, modified,
            }
        ),
        3 => (slot.clone(), contents(block), date()).prop_map(|(slot, data, modified)| {
            Step::Overwrite { slot, data, modified }
        }),
        4 => (slot.clone(), parent.clone(), name.clone()).prop_map(|(slot, parent, name)| {
            Step::Rename { slot, parent, name }
        }),
        3 => slot.clone().prop_map(|slot| Step::Remove { slot }),
        1 => (slot.clone(), 0u32..64).prop_map(|(slot, bits)| Step::Attributes { slot, bits }),
        1 => (
            slot.clone(),
            proptest::option::of(date()),
            proptest::option::of(date()),
            proptest::option::of(date()),
        )
            .prop_map(|(slot, created, modified, accessed)| Step::Times {
                slot, created, modified, accessed,
            }),
        1 => (slot, parent, name, contents(block)).prop_map(|(slot, parent, name, data)| {
            Step::Cancel { slot, parent, name, data }
        }),
        1 => Just(Step::Remount),
    ];
    proptest::collection::vec(step, 1..=steps.max(1))
}

/// A date the volume has to show.
#[derive(Debug, Clone, Copy)]
enum Want {
    Is(Option<Timestamp>),
    /// No step said: what is seen first has to stay.
    Unseen,
    /// Not compared.
    Any,
}

impl Want {
    fn of<F: Format + ?Sized>(format: &F, field: DateField, date: Timestamp) -> Want {
        format
            .stored(field, date)
            .map_or(Want::Any, |d| Want::Is(Some(d)))
    }

    fn check(&mut self, seen: Option<Timestamp>) -> bool {
        match *self {
            Want::Is(want) => want == seen,
            Want::Unseen => {
                *self = Want::Is(seen);
                true
            }
            Want::Any => true,
        }
    }
}

#[derive(Debug, Clone)]
struct Node {
    parent: Option<u8>,
    name: String,
    /// `None`: a folder.
    data: Option<Data>,
    attributes: u32,
    created: Want,
    modified: Want,
    accessed: Want,
}

/// The refusals a step may have to get.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    InvalidName,
    AlreadyExists,
    NotEmpty,
}

impl Refusal {
    fn is(self, error: &Error) -> bool {
        matches!(
            (self, error),
            (Refusal::InvalidName, Error::InvalidName { .. })
                | (Refusal::AlreadyExists, Error::AlreadyExists { .. })
                | (Refusal::NotEmpty, Error::NotEmpty)
        )
    }
}

/// The tree the volume should hold.
#[derive(Debug, Clone)]
struct Model {
    slots: Vec<Option<Node>>,
}

impl Model {
    fn new() -> Self {
        Model {
            slots: vec![None; usize::from(SLOTS)],
        }
    }

    fn node(&self, slot: u8) -> Option<&Node> {
        self.slots.get(usize::from(slot))?.as_ref()
    }

    fn node_mut(&mut self, slot: u8) -> Option<&mut Node> {
        self.slots.get_mut(usize::from(slot))?.as_mut()
    }

    fn set(&mut self, slot: u8, node: Option<Node>) {
        if let Some(s) = self.slots.get_mut(usize::from(slot)) {
            *s = node;
        }
    }

    /// The first slot from `pick`, going round, that `fits`.
    fn pick(&self, pick: u8, fits: impl Fn(Option<&Node>) -> bool) -> Option<u8> {
        (0..SLOTS)
            .map(|i| (pick + i) % SLOTS)
            .find(|&s| fits(self.node(s)))
    }

    /// The folder a step's parent means; `None` is the top folder.
    fn folder(&self, pick: Option<u8>) -> Option<u8> {
        self.pick(pick?, |n| n.is_some_and(|n| n.data.is_none()))
    }

    fn path(&self, slot: u8) -> String {
        let mut names = Vec::new();
        let mut at = Some(slot);
        while let Some(node) = at.and_then(|s| self.node(s)) {
            names.push(node.name.as_str());
            at = node.parent;
        }
        names.reverse();
        names.join("/")
    }

    fn folder_path(&self, folder: Option<u8>) -> String {
        folder.map_or_else(String::new, |s| self.path(s))
    }

    fn children(&self, folder: Option<u8>) -> impl Iterator<Item = (u8, &Node)> {
        (0..SLOTS)
            .filter_map(|i| self.node(i).map(|n| (i, n)))
            .filter(move |(_, n)| n.parent == folder)
    }

    /// Whether `folder` is `slot` or below it.
    fn inside(&self, folder: Option<u8>, slot: u8) -> bool {
        let mut at = folder;
        while let Some(s) = at {
            if s == slot {
                return true;
            }
            at = self.node(s).and_then(|n| n.parent);
        }
        false
    }

    /// Why `name` cannot go into `folder`; `moved` is the item that has it now.
    fn refusals<F: Format + ?Sized>(
        &self,
        format: &F,
        folder: Option<u8>,
        name: &str,
        moved: Option<u8>,
    ) -> Vec<Refusal> {
        let mut why = Vec::new();
        if !format.takes(name) {
            why.push(Refusal::InvalidName);
        }
        let key = format.key(name);
        if self
            .children(folder)
            .any(|(s, n)| Some(s) != moved && format.key(&n.name) == key)
        {
            why.push(Refusal::AlreadyExists);
        }
        if let Some(slot) = moved
            && self.inside(folder, slot)
        {
            why.push(Refusal::InvalidName);
        }
        why
    }
}

type Outcome<T = ()> = std::result::Result<T, String>;

fn said<T>(what: impl fmt::Display) -> impl FnOnce(Error) -> Outcome<T> {
    move |error| Err(format!("{what}: {error}"))
}

fn writer(fs: &dyn FileSystem) -> Outcome<&dyn FileSystemWrite> {
    fs.writer()
        .ok_or_else(|| "the volume is not mounted writable".to_owned())
}

fn node_at(fs: &dyn FileSystem, path: &str) -> Outcome<NodeId> {
    ops::find(fs, path).or_else(said(format!("finding /{path}")))
}

fn check_clean(fs: &dyn FileSystem, when: &str) -> Outcome {
    match writer(fs)?.check() {
        Ok(report) if report.is_clean() => Ok(()),
        Ok(report) => Err(format!("the check {when} found: {:?}", report.problems)),
        Err(Error::Unsupported(_)) => Ok(()),
        Err(error) => Err(format!("the check {when} failed: {error}")),
    }
}

/// `name` with each letter in the other case, where a letter has one partner.
fn flip_case(name: &str) -> String {
    name.chars()
        .map(|c| {
            let mut other: Vec<char> = if c.is_lowercase() {
                c.to_uppercase().collect()
            } else {
                c.to_lowercase().collect()
            };
            match other.pop() {
                Some(one) if other.is_empty() => one,
                _ => c,
            }
        })
        .collect()
}

/// One sequence being run.
struct Run<'a, F: ?Sized> {
    format: &'a F,
    names: &'a [String],
    target: Arc<MemTarget>,
    model: Model,
    log: &'a mut Vec<String>,
    report: Report,
    /// Keep the closed volume of this sequence.
    keep: bool,
    image: Option<Vec<u8>>,
}

impl<F: Format + ?Sized> Run<'_, F> {
    fn mount(&self) -> Outcome<Box<dyn FileSystem>> {
        self.format
            .mount(self.target.clone())
            .or_else(said("mount"))
    }

    /// Takes the writer's answer to a step: `Ok(true)` when it did it.
    fn judge(
        &mut self,
        result: Result<()>,
        why: &[Refusal],
        full: Option<Full<'_>>,
    ) -> Outcome<bool> {
        let (word, outcome) = match result {
            Ok(()) if why.is_empty() => {
                self.report.done += 1;
                ("done".to_owned(), Ok(true))
            }
            Ok(()) => (
                "done".to_owned(),
                Err(format!("done, though it has to be refused: {why:?}")),
            ),
            Err(error) if why.iter().any(|r| r.is(&error)) => {
                self.report.refused += 1;
                (format!("refused: {error}"), Ok(false))
            }
            Err(error @ Error::NoSpace { .. })
                if why.is_empty() && full.is_some_and(|f| self.format.may_be_full(&f)) =>
            {
                self.report.full += 1;
                (format!("full: {error}"), Ok(false))
            }
            Err(error) => (
                format!("error: {error}"),
                Err(if why.is_empty() {
                    format!("failed: {error}")
                } else {
                    format!("failed with {error}, expected {why:?}")
                }),
            ),
        };
        if let Some(line) = self.log.last_mut() {
            line.push_str(" -> ");
            line.push_str(&word);
        }
        outcome
    }

    fn step(&mut self, fs: &mut Option<Box<dyn FileSystem>>, step: &Step) -> Outcome {
        if let Step::Remount = step {
            return self.remount(fs);
        }
        let Some(fs) = fs.as_deref() else {
            return Err("no volume".to_owned());
        };
        match *step {
            Step::Folder {
                slot,
                parent,
                name,
                created,
                modified,
            } => self.make(fs, slot, parent, name, None, (created, modified)),
            Step::File {
                slot,
                parent,
                name,
                data,
                created,
                modified,
            } => self.make(fs, slot, parent, name, Some(data), (created, modified)),
            Step::Overwrite {
                slot,
                data,
                modified,
            } => self.overwrite(fs, slot, data, modified),
            Step::Rename { slot, parent, name } => self.rename(fs, slot, parent, name),
            Step::Remove { slot } => self.remove(fs, slot),
            Step::Attributes { slot, bits } => self.attributes(fs, slot, bits),
            Step::Times {
                slot,
                created,
                modified,
                accessed,
            } => {
                let times = SetTimes {
                    created,
                    modified,
                    accessed,
                    changed: None,
                };
                self.times(fs, slot, times)
            }
            Step::Cancel {
                slot,
                parent,
                name,
                data,
            } => self.cancel(fs, slot, parent, name, data),
            Step::Remount => Ok(()),
        }
    }

    fn touch(&mut self, folder: Option<u8>) {
        if self.format.touches_parent()
            && let Some(n) = folder.and_then(|s| self.model.node_mut(s))
        {
            n.modified = Want::Unseen;
            n.accessed = Want::Unseen;
        }
    }

    fn names_in(&self, folder: Option<u8>) -> Vec<String> {
        self.model
            .children(folder)
            .map(|(_, n)| n.name.clone())
            .collect()
    }

    fn made(&mut self, slot: u8, node: Node) {
        let folder = node.parent;
        self.model.set(slot, Some(node));
        self.touch(folder);
    }

    fn make(
        &mut self,
        fs: &dyn FileSystem,
        slot: u8,
        parent: Option<u8>,
        name: usize,
        data: Option<Data>,
        (created, modified): (Timestamp, Timestamp),
    ) -> Outcome {
        let Some(slot) = self.model.pick(slot, |n| n.is_none()) else {
            return Ok(());
        };
        let names = self.names;
        let Some(name) = names.get(name) else {
            return Ok(());
        };
        let folder = self.model.folder(parent);
        let why = self.model.refusals(self.format, folder, name, None);
        let at = self.model.folder_path(folder);
        let parent = node_at(fs, &at)?;
        let w = writer(fs)?;
        self.log.push(match data {
            Some(d) => format!("make file {name:?} in /{at} ({} bytes)", d.len),
            None => format!("make folder {name:?} in /{at}"),
        });
        match w.check_name(parent, name) {
            Ok(()) if !self.format.takes(name) => {
                return Err(format!(
                    "check_name takes {name:?}, which the format cannot"
                ));
            }
            Err(error) if why.is_empty() => {
                return Err(format!("check_name refuses {name:?}: {error}"));
            }
            _ => {}
        }
        let free = fs.info().free_bytes;
        let times = NewTimes {
            created: Some(created),
            modified: Some(modified),
        };
        let mut go = |_: u64| ControlFlow::Continue(());
        let result = match data {
            Some(d) => w.create_file(parent, name, &mut d.reader(), d.len, &times, &mut go),
            None => w.create_dir(parent, name, &times),
        };
        let id = result.as_ref().ok().copied();
        let siblings = self.names_in(folder);
        let full = Full {
            free,
            needed: data.map_or(0, |d| d.len),
            in_root: folder.is_none(),
            name: Some(name),
            siblings: &siblings,
        };
        if self.judge(result.map(drop), &why, Some(full))? {
            let found = fs.lookup(parent, name).or_else(said("lookup"))?;
            if found != id {
                return Err(format!(
                    "the writer gave {id:?} for {name:?}, a lookup {found:?}"
                ));
            }
            let node = Node {
                parent: folder,
                name: name.clone(),
                data,
                attributes: self.format.new_attributes(data.is_none()),
                created: Want::of(self.format, DateField::Created, created),
                modified: Want::of(self.format, DateField::Modified, modified),
                accessed: Want::Unseen,
            };
            self.made(slot, node);
        }
        Ok(())
    }

    /// The model's side of an overwrite that was done.
    fn overwritten(&mut self, slot: u8, data: Data, modified: Timestamp) {
        let want = Want::of(self.format, DateField::Modified, modified);
        let adds = self.format.overwrite_attributes();
        if let Some(n) = self.model.node_mut(slot) {
            n.data = Some(data);
            n.modified = want;
            n.accessed = Want::Unseen;
            n.attributes |= adds;
        }
    }

    fn overwrite(
        &mut self,
        fs: &dyn FileSystem,
        slot: u8,
        data: Data,
        modified: Timestamp,
    ) -> Outcome {
        let Some(slot) = self
            .model
            .pick(slot, |n| n.is_some_and(|n| n.data.is_some()))
        else {
            return Ok(());
        };
        let path = self.model.path(slot);
        let node = node_at(fs, &path)?;
        self.log
            .push(format!("overwrite /{path} with {} bytes", data.len));
        let free = fs.info().free_bytes;
        let times = NewTimes {
            created: None,
            modified: Some(modified),
        };
        let mut go = |_: u64| ControlFlow::Continue(());
        let result = writer(fs)?.overwrite(node, &mut data.reader(), data.len, &times, &mut go);
        let full = Full {
            free,
            needed: data.len,
            in_root: false,
            name: None,
            siblings: &[],
        };
        if self.judge(result, &[], Some(full))? {
            self.overwritten(slot, data, modified);
        }
        Ok(())
    }

    fn rename(
        &mut self,
        fs: &dyn FileSystem,
        slot: u8,
        parent: Option<u8>,
        name: usize,
    ) -> Outcome {
        let names = self.names;
        let Some(slot) = self.model.pick(slot, |n| n.is_some()) else {
            return Ok(());
        };
        let (Some(node), Some(name)) = (self.model.node(slot), names.get(name)) else {
            return Ok(());
        };
        let from = node.parent;
        let folder = self.model.folder(parent);
        let why = self.model.refusals(self.format, folder, name, Some(slot));
        let path = self.model.path(slot);
        let at = self.model.folder_path(folder);
        let id = node_at(fs, &path)?;
        let into = node_at(fs, &at)?;
        self.log
            .push(format!("rename /{path} to {name:?} in /{at}"));
        let free = fs.info().free_bytes;
        let result = writer(fs)?.rename(id, into, name);
        let siblings = self.names_in(folder);
        let full = Full {
            free,
            needed: 0,
            in_root: folder.is_none(),
            name: Some(name),
            siblings: &siblings,
        };
        if self.judge(result, &why, Some(full))? {
            if let Some(n) = self.model.node_mut(slot) {
                n.parent = folder;
                n.name.clone_from(name);
            }
            self.touch(from);
            self.touch(folder);
        }
        Ok(())
    }

    fn remove(&mut self, fs: &dyn FileSystem, slot: u8) -> Outcome {
        let Some(slot) = self.model.pick(slot, |n| n.is_some()) else {
            return Ok(());
        };
        let Some(node) = self.model.node(slot) else {
            return Ok(());
        };
        let folder = node.parent;
        let why = if node.data.is_none() && self.model.children(Some(slot)).next().is_some() {
            vec![Refusal::NotEmpty]
        } else {
            Vec::new()
        };
        let path = self.model.path(slot);
        let id = node_at(fs, &path)?;
        self.log.push(format!("remove /{path}"));
        let result = writer(fs)?.remove(id);
        if self.judge(result, &why, None)? {
            self.model.set(slot, None);
            self.touch(folder);
        }
        Ok(())
    }

    fn attributes(&mut self, fs: &dyn FileSystem, slot: u8, bits: u32) -> Outcome {
        let Some(slot) = self.model.pick(slot, |n| n.is_some()) else {
            return Ok(());
        };
        let Some(node) = self.model.node(slot) else {
            return Ok(());
        };
        let kept = self.format.kept_attributes(node.data.is_none());
        if kept == 0 {
            return Ok(());
        }
        let path = self.model.path(slot);
        let id = node_at(fs, &path)?;
        self.log
            .push(format!("set attributes {bits:#04x} on /{path}"));
        let result = writer(fs)?.set_attributes(id, FileAttributes(bits));
        if self.judge(result, &[], None)?
            && let Some(n) = self.model.node_mut(slot)
        {
            n.attributes = bits & kept;
        }
        Ok(())
    }

    fn times(&mut self, fs: &dyn FileSystem, slot: u8, times: SetTimes) -> Outcome {
        let format = self.format;
        let Some(slot) = self.model.pick(slot, |n| n.is_some()) else {
            return Ok(());
        };
        if !format.sets_times() {
            return Ok(());
        }
        let path = self.model.path(slot);
        let id = node_at(fs, &path)?;
        self.log.push(format!(
            "set dates on /{path}: created {:?}, modified {:?}, accessed {:?}",
            times.created, times.modified, times.accessed
        ));
        let result = writer(fs)?.set_times(id, &times);
        if self.judge(result, &[], None)?
            && let Some(n) = self.model.node_mut(slot)
        {
            if let Some(d) = times.created {
                n.created = Want::of(format, DateField::Created, d);
            }
            if let Some(d) = times.modified {
                n.modified = Want::of(format, DateField::Modified, d);
            }
            if let Some(d) = times.accessed {
                n.accessed = Want::of(format, DateField::Accessed, d);
            }
        }
        Ok(())
    }

    /// A write whose progress says stop. A writer that reports no progress
    /// (nothing to write) does the step instead.
    fn cancel(
        &mut self,
        fs: &dyn FileSystem,
        slot: u8,
        parent: Option<u8>,
        name: usize,
        data: Data,
    ) -> Outcome {
        let mut asked = false;
        let mut stop = |_: u64| {
            asked = true;
            ControlFlow::Break(())
        };
        let date = Timestamp::from_unix(1_600_000_000, 0);
        let times = NewTimes {
            created: Some(date),
            modified: Some(date),
        };
        let free = fs.info().free_bytes;
        let names = self.names;
        // `made` names the new file and its folder; `None` for an overwrite.
        let file = self.model.node(slot).is_some_and(|n| n.data.is_some());
        let target = if file {
            Some(slot)
        } else {
            self.model.pick(slot, |n| n.is_none())
        };
        let Some(slot) = target else {
            return Ok(());
        };
        let (result, why, made) = match self.model.node(slot) {
            Some(_) => {
                let path = self.model.path(slot);
                let id = node_at(fs, &path)?;
                self.log.push(format!(
                    "cancel an overwrite of /{path} with {} bytes",
                    data.len
                ));
                let result =
                    writer(fs)?.overwrite(id, &mut data.reader(), data.len, &times, &mut stop);
                (result, Vec::new(), None)
            }
            None => {
                let Some(name) = names.get(name) else {
                    return Ok(());
                };
                let folder = self.model.folder(parent);
                let why = self.model.refusals(self.format, folder, name, None);
                let at = self.model.folder_path(folder);
                let into = node_at(fs, &at)?;
                self.log.push(format!(
                    "cancel making {name:?} in /{at} ({} bytes)",
                    data.len
                ));
                let result = writer(fs)?.create_file(
                    into,
                    name,
                    &mut data.reader(),
                    data.len,
                    &times,
                    &mut stop,
                );
                (result.map(drop), why, Some((name, folder)))
            }
        };
        if asked {
            return match result {
                Err(Error::Cancelled) => {
                    self.report.cancelled += 1;
                    Ok(())
                }
                Err(error) => Err(format!("cancelled, and it failed with: {error}")),
                Ok(()) => Err("cancelled, and it says done".to_owned()),
            };
        }
        let siblings = self.names_in(made.and_then(|(_, folder)| folder));
        let full = Full {
            free,
            needed: data.len,
            in_root: made.is_some_and(|(_, folder)| folder.is_none()),
            name: made.map(|(name, _)| name.as_str()),
            siblings: &siblings,
        };
        if self.judge(result, &why, Some(full))? {
            match made {
                None => self.overwritten(slot, data, date),
                Some((name, folder)) => {
                    let node = Node {
                        parent: folder,
                        name: name.clone(),
                        data: Some(data),
                        attributes: self.format.new_attributes(false),
                        created: Want::of(self.format, DateField::Created, date),
                        modified: Want::of(self.format, DateField::Modified, date),
                        accessed: Want::Unseen,
                    };
                    self.made(slot, node);
                }
            }
        }
        Ok(())
    }

    /// Compares the volume with the model.
    fn verify(&mut self, fs: &dyn FileSystem, image: &dyn BlockSource) -> Outcome {
        let mut tree = Tree::default();
        for slot in 0..SLOTS {
            if let Some(n) = self.model.node(slot) {
                let item = n.data.map_or(TreeItem::Folder, TreeItem::File);
                tree.0.insert(self.model.path(slot), item);
            }
        }
        let problems = ops::verify(fs, &tree, true, &self.format.ignored());
        if !problems.is_empty() {
            return Err(problems.join("; "));
        }
        for slot in 0..SLOTS {
            let Some(mut node) = self.model.node(slot).cloned() else {
                continue;
            };
            self.compare(fs, image, &self.model.path(slot), &mut node)?;
            // What was seen for the first time is what has to stay.
            self.model.set(slot, Some(node));
        }
        Ok(())
    }

    /// The metadata of one item.
    fn compare(
        &self,
        fs: &dyn FileSystem,
        image: &dyn BlockSource,
        path: &str,
        node: &mut Node,
    ) -> Outcome {
        let folder = node.data.is_none();
        let id = node_at(fs, path)?;
        let meta = fs.metadata(id).or_else(said(format!("/{path}")))?;
        if let Some(data) = node.data
            && meta.size != Some(data.len)
        {
            return Err(format!(
                "/{path}: size {:?}, expected {}",
                meta.size, data.len
            ));
        }
        for (field, want, seen) in [
            ("created", &mut node.created, meta.created),
            ("modified", &mut node.modified, meta.modified),
            ("accessed", &mut node.accessed, meta.accessed),
        ] {
            if !want.check(seen) {
                return Err(format!("/{path}: {field} {seen:?}, expected {want:?}"));
            }
        }
        let mut mask = self.format.kept_attributes(folder) | self.format.new_attributes(folder);
        if !folder {
            mask |= self.format.overwrite_attributes();
        }
        if mask != 0 {
            let seen = self
                .format
                .stored_attributes(fs, image, id)
                .or_else(said(format!("/{path}: attributes")))?;
            if seen.map(|s| s & mask) != Some(node.attributes & mask) {
                return Err(format!(
                    "/{path}: attributes {seen:?}, expected {:#04x}",
                    node.attributes
                ));
            }
            let hidden = node.attributes & self.format.hidden_attributes() != 0;
            if meta.flags.contains(EntryFlags::HIDDEN) != hidden {
                return Err(format!(
                    "/{path}: flags {:?}, expected hidden: {hidden}",
                    meta.flags
                ));
            }
        }
        let other = flip_case(&node.name);
        if other != node.name && self.format.key(&other) == self.format.key(&node.name) {
            let parent = node_at(fs, &self.model.folder_path(node.parent))?;
            let found = fs.lookup(parent, &other).or_else(said("lookup"))?;
            if found != Some(id) {
                return Err(format!("/{path}: a lookup of {other:?} gives {found:?}"));
            }
        }
        Ok(())
    }

    /// Checks, closes and checks again, then shows the closed volume to a
    /// fresh reader. Returns the free bytes the writer counted.
    fn close(&mut self, fs: &mut Option<Box<dyn FileSystem>>) -> Outcome<Option<u64>> {
        let Some(volume) = fs.take() else {
            return Err("no volume".to_owned());
        };
        check_clean(&*volume, "before closing")?;
        let free = volume.info().free_bytes;
        writer(&*volume)?.close().or_else(said("close"))?;
        check_clean(&*volume, "after closing")?;
        let target = self.target.clone();
        self.verify(&*volume, &*target)
            .map_err(|e| format!("after closing: {e}"))?;
        drop(volume);
        let source: Arc<dyn BlockSource> = Arc::new(MemSource::new(target.snapshot()));
        let fresh = self
            .format
            .read(source.clone())
            .or_else(said("a fresh reader"))?;
        self.verify(&*fresh, &*source)
            .map_err(|e| format!("a fresh reader: {e}"))?;
        Ok(free)
    }

    fn mount_again(&mut self, free: Option<u64>) -> Outcome<Box<dyn FileSystem>> {
        let volume = self.mount()?;
        let counted = volume.info().free_bytes;
        if free != counted {
            return Err(format!(
                "the writer counted {free:?} free bytes, a new mount {counted:?}"
            ));
        }
        let target = self.target.clone();
        self.verify(&*volume, &*target)
            .map_err(|e| format!("a new mount: {e}"))?;
        Ok(volume)
    }

    fn remount(&mut self, fs: &mut Option<Box<dyn FileSystem>>) -> Outcome {
        self.log.push("close and mount again".to_owned());
        let free = self.close(fs)?;
        *fs = Some(self.mount_again(free)?);
        self.report.remounts += 1;
        Ok(())
    }

    fn sequence(&mut self, steps: &[Step]) -> Outcome {
        let mut fs = Some(self.mount()?);
        let target = self.target.clone();
        for step in steps {
            self.step(&mut fs, step)?;
            if let Some(volume) = fs.as_deref() {
                self.verify(volume, &*target)?;
            }
        }
        let free = self.close(&mut fs)?;
        if self.keep {
            self.image = Some(self.target.snapshot());
        }
        self.mount_again(free)?;
        Ok(())
    }
}

/// Runs `steps` on a new volume. A panic in the writer is a failure too.
fn case<F: Format + ?Sized>(
    format: &F,
    names: &[String],
    steps: &[Step],
    log: &mut Vec<String>,
    keep: bool,
) -> Outcome<(Report, Option<Vec<u8>>)> {
    log.clear();
    let mut run = Run {
        format,
        names,
        target: Arc::new(MemTarget::new(format.blank())),
        model: Model::new(),
        log,
        report: Report {
            sequences: 1,
            ..Report::default()
        },
        keep,
        image: None,
    };
    match catch_unwind(AssertUnwindSafe(|| run.sequence(steps))) {
        Ok(Ok(())) => Ok((run.report, run.image)),
        Ok(Err(message)) => Err(message),
        Err(panic) => {
            let text = panic
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            Err(format!("panic: {text}"))
        }
    }
}

/// Leaves out every step the failure does not need. The shrinker's own pass
/// over the steps comes before it shrinks their values, which can make more
/// of them needless.
fn drop_steps<F: Format + ?Sized>(format: &F, names: &[String], mut steps: Vec<Step>) -> Vec<Step> {
    let mut lines = Vec::new();
    let mut at = steps.len();
    while at > 0 {
        at -= 1;
        let mut fewer = steps.clone();
        fewer.remove(at);
        if case(format, names, &fewer, &mut lines, false).is_err() {
            steps = fewer;
        }
    }
    steps
}

/// `command` with the environment that runs the sequence of `seed`.
fn repeat(command: &str, seed: u64, steps: usize) -> String {
    let mut env = vec![("ATLAS_MODEL_SEED", seed.to_string())];
    if steps != STEPS {
        env.push(("ATLAS_MODEL_STEPS", steps.to_string()));
    }
    let set: String = env
        .iter()
        .map(|(name, value)| {
            if cfg!(windows) {
                format!("$env:{name}='{value}'; ")
            } else {
                format!("{name}={value} ")
            }
        })
        .collect();
    format!("{set}{command}")
}

/// The sequence of one seed; a failure is shrunk.
fn one<F: Format + ?Sized>(
    format: &F,
    names: &[String],
    seed: u64,
    steps: usize,
    command: &str,
    sample: Option<&Sample>,
) -> std::result::Result<Report, Box<Failure>> {
    let config = Config {
        cases: 1,
        max_shrink_iters: SHRINKS,
        max_shrink_time: SHRINK_MILLIS,
        failure_persistence: None,
        rng_seed: RngSeed::Fixed(seed),
        ..Config::default()
    };
    let strategy = sequence(format.block(), names.len(), steps);
    let report = Cell::new(Report::default());
    let log = RefCell::new(Vec::new());
    let image = RefCell::new(None);
    let result = TestRunner::new(config).run(&strategy, |steps| {
        let (done, kept) = case(
            format,
            names,
            &steps,
            &mut log.borrow_mut(),
            sample.is_some(),
        )
        .map_err(TestCaseError::fail)?;
        report.set(done);
        *image.borrow_mut() = kept;
        Ok(())
    });
    let (message, shrunk) = match result {
        Ok(()) => {
            if let (Some(sample), Some(image)) = (sample, image.into_inner()) {
                let path = sample.path(format.name(), seed);
                if let Err(error) = sample.write(&path, &image) {
                    return Err(Box::new(Failure {
                        format: format.name().to_owned(),
                        seed,
                        steps: Vec::new(),
                        message: format!("cannot write {}: {error}", path.display()),
                        repeat: repeat(command, seed, steps),
                    }));
                }
            }
            return Ok(report.get());
        }
        Err(TestError::Fail(reason, shrunk)) => (reason.message().to_owned(), Some(shrunk)),
        Err(TestError::Abort(reason)) => (reason.message().to_owned(), None),
    };
    // Run the shrunk sequence once more for its steps as they happen.
    let mut lines = Vec::new();
    let message = shrunk
        .map(|shrunk| drop_steps(format, names, shrunk))
        .and_then(|shrunk| case(format, names, &shrunk, &mut lines, false).err())
        .unwrap_or(message);
    Err(Box::new(Failure {
        format: format.name().to_owned(),
        seed,
        steps: lines,
        message,
        repeat: repeat(command, seed, steps),
    }))
}

/// Runs the sequences of `options` on all cores. `command` is what runs the
/// calling test (`cargo test ...`); a failure prints it behind the seed.
///
/// # Errors
///
/// The difference of the lowest seed that had one, shrunk.
pub fn run<F: Format + ?Sized>(
    format: &F,
    options: &Options,
    command: &str,
) -> std::result::Result<Report, Box<Failure>> {
    run_sampling(format, options, command, Sample::from_env().as_ref())
}

/// [`run`], keeping the volumes `sample` asks for.
///
/// # Errors
///
/// As [`run`], and a volume that cannot be written out.
pub fn run_sampling<F: Format + ?Sized>(
    format: &F,
    options: &Options,
    command: &str,
    sample: Option<&Sample>,
) -> std::result::Result<Report, Box<Failure>> {
    let names = format.names();
    let next = AtomicU64::new(0);
    let stop = AtomicBool::new(false);
    let total = Mutex::new(Report::default());
    let failed: Mutex<Option<Box<Failure>>> = Mutex::new(None);
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get() as u64)
        .min(options.cases);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= options.cases {
                        break;
                    }
                    let seed = options.seed.wrapping_add(i);
                    let sample = sample.filter(|sample| i < sample.count);
                    match one(format, &names, seed, options.steps, command, sample) {
                        Ok(report) => total
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .add(report),
                        Err(failure) => {
                            stop.store(true, Ordering::Relaxed);
                            let mut failed = failed.lock().unwrap_or_else(PoisonError::into_inner);
                            if failed.as_ref().is_none_or(|f| failure.seed < f.seed) {
                                *failed = Some(failure);
                            }
                        }
                    }
                }
            });
        }
    });
    if let Some(failure) = failed.into_inner().unwrap_or_else(PoisonError::into_inner) {
        return Err(failure);
    }
    Ok(total.into_inner().unwrap_or_else(PoisonError::into_inner))
}
