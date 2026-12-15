// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! What a format crate can do, as static data (Y5 A1).
//!
//! Every filesystem, layer, image and archive crate describes itself with
//! one or more [`Capabilities`] records, a `const` that needs no volume to
//! exist: the documents are generated from it, and the app asks it before it
//! offers an operation. The two sides are kept apart (what the crate reads,
//! what it writes), each feature is its own [`Cell`], and every cell says how
//! it is known ([`Level`]) and where the proof is ([`Cell::proof`]).
//!
//! There is deliberately no lowest-common-denominator trait: a feature a
//! format does not have is [`Level::NotApplicable`], which is not a gap, while
//! one it should have and lacks is [`Level::NotSupported`], which is.
//!
//! ```
//! use atlas_fs_core::capability::{Capabilities, Cell, Feature, Kind, Level};
//!
//! const READ: &[Cell] = &[Cell::new(Feature::Browse, Level::GeneratedImages)
//!     .proof("test:a_test_name")];
//! const WRITE: &[Cell] = &[Cell::new(Feature::Create, Level::NotSupported)];
//! const CAPS: Capabilities = Capabilities::new("demo", "Demo", Kind::Filesystem, READ, WRITE);
//! assert_eq!(CAPS.level(Feature::Browse, false), Some(Level::GeneratedImages));
//! assert!(atlas_fs_core::capability::validate(&CAPS).is_empty());
//! ```

use std::path::Path;

/// What sort of thing is described.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Kind {
    /// A filesystem.
    Filesystem,
    /// A layer under a filesystem: encryption, volume management, RAID,
    /// storage pools.
    Layer,
    /// A disk image or virtual disk container.
    Image,
    /// An archive.
    Archive,
    /// A partition map.
    PartitionMap,
}

impl Kind {
    /// The word the documents use.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Filesystem => "filesystem",
            Self::Layer => "layer",
            Self::Image => "image",
            Self::Archive => "archive",
            Self::PartitionMap => "partition map",
        }
    }
}

/// How a cell is known, weakest first. "Not applicable" is not a gap; "not
/// supported" is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Level {
    /// The format has no such thing (FAT has no ACLs).
    NotApplicable,
    /// The format has it and this crate does not do it.
    NotSupported,
    /// Some of it, and the cell's note says which part.
    Partial,
    /// The code is there; no test or checker proves it.
    Implemented,
    /// Proven on images this project generated (the mkfs tools, our own
    /// writers, hand-built fixtures).
    GeneratedImages,
    /// Proven on images another system made (a Windows volume, a vendor
    /// image) or accepted by that system's own checker.
    RealImages,
    /// Proven on real devices.
    RealDevices,
}

impl Level {
    /// The phrase the documents use.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotApplicable => "n/a",
            Self::NotSupported => "not supported",
            Self::Partial => "partial",
            Self::Implemented => "implemented",
            Self::GeneratedImages => "generated images",
            Self::RealImages => "real images",
            Self::RealDevices => "real devices",
        }
    }

    /// True when the feature works (at least [`Level::Implemented`]).
    #[must_use]
    pub const fn works(self) -> bool {
        matches!(
            self,
            Self::Implemented | Self::GeneratedImages | Self::RealImages | Self::RealDevices
        )
    }

    /// True for a cell that belongs in the gap list: the format has the
    /// feature and the crate does it not at all or only in part.
    #[must_use]
    pub const fn is_gap(self) -> bool {
        matches!(self, Self::NotSupported | Self::Partial)
    }
}

/// One thing a format, layer or image can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Feature {
    /// Open the volume and list its folders and files.
    Browse,
    /// Read file content.
    ReadData,
    /// Create files and folders.
    Create,
    /// Rename and move.
    Rename,
    /// Remove.
    Remove,
    /// Replace or change file content.
    Overwrite,
    /// Times, mode, owner, attributes.
    Metadata,
    /// A journal or log: replayed on read, kept on write.
    Journal,
    /// Snapshots.
    Snapshots,
    /// Clones and reflinks.
    Clones,
    /// Transparent compression.
    Compression,
    /// Encryption.
    Encryption,
    /// Access control lists and security descriptors.
    Acls,
    /// Extended attributes.
    Xattrs,
    /// Alternate data streams.
    AltStreams,
    /// Resource forks.
    ResourceForks,
    /// Hard links.
    HardLinks,
    /// Symbolic links.
    SymLinks,
    /// Sparse files.
    SparseFiles,
    /// Quotas.
    Quotas,
    /// Several devices under one volume.
    MultiDevice,
    /// Case folding and normalisation rules.
    CaseFolding,
    /// The crate's own consistency check and damage report.
    Check,
    /// A cut or crash during a write leaves the old state or the new one.
    CrashSafety,
    /// Reading back what was written before the job reports success.
    VerifyAfterWrite,
    /// Small common faults fixed inside a write the user confirmed.
    RepairInWrite,
    /// Unlock with a password.
    Password,
    /// Unlock with a recovery key or key file.
    RecoveryKey,
    /// A sparse, growing or differencing image.
    DynamicImage,
    /// Compressed image content.
    ImageCompression,
    /// Make a new one.
    CreateNew,
    /// Something specific to the format, named in the cell.
    Other(&'static str),
}

impl Feature {
    /// The name the documents use.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Browse => "Browse",
            Self::ReadData => "Read data",
            Self::Create => "Create",
            Self::Rename => "Rename and move",
            Self::Remove => "Remove",
            Self::Overwrite => "Overwrite",
            Self::Metadata => "Times, mode, owner",
            Self::Journal => "Journal",
            Self::Snapshots => "Snapshots",
            Self::Clones => "Clones",
            Self::Compression => "Compression",
            Self::Encryption => "Encryption",
            Self::Acls => "ACLs",
            Self::Xattrs => "Extended attributes",
            Self::AltStreams => "Alternate data streams",
            Self::ResourceForks => "Resource forks",
            Self::HardLinks => "Hard links",
            Self::SymLinks => "Symbolic links",
            Self::SparseFiles => "Sparse files",
            Self::Quotas => "Quotas",
            Self::MultiDevice => "Multi-device",
            Self::CaseFolding => "Case folding",
            Self::Check => "Check",
            Self::CrashSafety => "Crash safety",
            Self::VerifyAfterWrite => "Verify after write",
            Self::RepairInWrite => "Repair inside a write",
            Self::Password => "Password unlock",
            Self::RecoveryKey => "Recovery key or key file",
            Self::DynamicImage => "Dynamic image",
            Self::ImageCompression => "Image compression",
            Self::CreateNew => "Create new",
            Self::Other(name) => name,
        }
    }
}

/// One feature on one side, how it is known and where the proof is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Cell {
    /// The feature.
    pub feature: Feature,
    /// How it is known.
    pub level: Level,
    /// The proof: `test:<fn name>` (a test in the crate), `release:<row>` (a
    /// row of `y4-progress/release.md`) or `doc:<path>`. Several are
    /// separated by `; `. Empty for [`Level::NotApplicable`],
    /// [`Level::NotSupported`] and [`Level::Implemented`].
    pub proof: &'static str,
    /// Caveats and limits, shown with the cell. Required for
    /// [`Level::Partial`].
    pub note: &'static str,
}

impl Cell {
    /// A cell with no proof and no note.
    #[must_use]
    pub const fn new(feature: Feature, level: Level) -> Self {
        Self {
            feature,
            level,
            proof: "",
            note: "",
        }
    }

    /// The same cell with its proof.
    #[must_use]
    pub const fn proof(mut self, proof: &'static str) -> Self {
        self.proof = proof;
        self
    }

    /// The same cell with its note.
    #[must_use]
    pub const fn note(mut self, note: &'static str) -> Self {
        self.note = note;
        self
    }
}

/// How a format limits names, for the check before a write (Q4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct NameRule {
    /// Longest name in [`NameRule::unit`]s; `None` when the format sets none
    /// that matters.
    pub max_len: Option<u32>,
    /// What `max_len` counts.
    pub unit: NameUnit,
    /// How the format stores and compares names, in words.
    pub encoding: &'static str,
    /// Characters or names the format refuses, in words. Empty for none.
    pub forbidden: &'static str,
}

/// What a name length counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum NameUnit {
    /// Bytes of the stored encoding.
    Bytes,
    /// UTF-16 code units.
    Utf16,
    /// Unicode scalar values.
    Chars,
}

impl NameRule {
    /// A rule with a length limit.
    #[must_use]
    pub const fn new(max_len: u32, unit: NameUnit, encoding: &'static str) -> Self {
        Self {
            max_len: Some(max_len),
            unit,
            encoding,
            forbidden: "",
        }
    }

    /// The same rule with the characters or names the format refuses.
    #[must_use]
    pub const fn forbidden(mut self, forbidden: &'static str) -> Self {
        self.forbidden = forbidden;
        self
    }
}

/// What one format (or one family of variants) can do. The `const` each
/// crate exports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Capabilities {
    /// A short stable id: lowercase, no spaces (`"hfsplus"`). Marks the
    /// block in a README.
    pub id: &'static str,
    /// The name as people know it ("HFS+ and HFSX").
    pub name: &'static str,
    /// What sort of thing it is.
    pub kind: Kind,
    /// The crate that does the work; empty for a format nobody reads yet.
    pub crate_name: &'static str,
    /// What the crate reads.
    pub read: &'static [Cell],
    /// What the crate writes. Empty for a format that has no writer.
    pub write: &'static [Cell],
    /// Unsupported features and compatibility limits, one sentence each.
    pub limits: &'static [&'static str],
    /// The format's name rule, where it has one a writer must obey.
    pub name_rule: Option<NameRule>,
}

impl Capabilities {
    /// A description with no limits and no name rule.
    #[must_use]
    pub const fn new(
        id: &'static str,
        name: &'static str,
        kind: Kind,
        read: &'static [Cell],
        write: &'static [Cell],
    ) -> Self {
        Self {
            id,
            name,
            kind,
            crate_name: "",
            read,
            write,
            limits: &[],
            name_rule: None,
        }
    }

    /// A format nobody reads yet: no cells, so nothing is claimed.
    #[must_use]
    pub const fn planned(id: &'static str, name: &'static str, kind: Kind) -> Self {
        Self::new(id, name, kind, &[], &[])
    }

    /// The same description, naming the crate.
    #[must_use]
    pub const fn crate_name(mut self, crate_name: &'static str) -> Self {
        self.crate_name = crate_name;
        self
    }

    /// The same description with its limits.
    #[must_use]
    pub const fn limits(mut self, limits: &'static [&'static str]) -> Self {
        self.limits = limits;
        self
    }

    /// The same description with its name rule.
    #[must_use]
    pub const fn name_rule(mut self, rule: NameRule) -> Self {
        self.name_rule = Some(rule);
        self
    }

    /// The cell for `feature` on the read side, or on the write side when
    /// `write` is set.
    #[must_use]
    pub fn cell(&self, feature: Feature, write: bool) -> Option<&'static Cell> {
        let cells = if write { self.write } else { self.read };
        cells.iter().find(|cell| cell.feature == feature)
    }

    /// How well `feature` is known on a side; `None` when the description
    /// says nothing about it.
    #[must_use]
    pub fn level(&self, feature: Feature, write: bool) -> Option<Level> {
        self.cell(feature, write).map(|cell| cell.level)
    }

    /// True when the crate can open the format at all: some read cell works
    /// (a layer has no folders to browse, only content to unlock).
    #[must_use]
    pub fn can_read(&self) -> bool {
        self.read.iter().any(|cell| cell.level.works())
    }

    /// True when the crate has a writer: some write operation works (create,
    /// rename, remove, overwrite or a format-specific one).
    #[must_use]
    pub fn can_write(&self) -> bool {
        self.write.iter().any(|cell| {
            cell.level.works()
                && matches!(
                    cell.feature,
                    Feature::Create
                        | Feature::Rename
                        | Feature::Remove
                        | Feature::Overwrite
                        | Feature::Other(_)
                )
        })
    }

    /// Every cell with something missing, as `(on the write side, cell)`,
    /// read side first.
    pub fn gaps(&self) -> impl Iterator<Item = (bool, &'static Cell)> + '_ {
        self.read
            .iter()
            .map(|cell| (false, cell))
            .chain(self.write.iter().map(|cell| (true, cell)))
            .filter(|(_, cell)| cell.level.is_gap())
    }
}

/// What is wrong with a description, one line each. Empty when it is sound.
#[must_use]
pub fn validate(caps: &Capabilities) -> Vec<String> {
    let mut problems = Vec::new();
    if caps.id.is_empty()
        || !caps
            .id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        problems.push(format!(
            "{}: the id must be lowercase letters, digits and dashes",
            caps.id
        ));
    }
    for (side, cells) in [("read", caps.read), ("write", caps.write)] {
        for (at, cell) in cells.iter().enumerate() {
            let who = format!("{} {side} {}", caps.id, cell.feature.label());
            if cells
                .iter()
                .take(at)
                .any(|other| other.feature == cell.feature)
            {
                problems.push(format!("{who}: listed twice"));
            }
            if cell.level >= Level::GeneratedImages && cell.proof.is_empty() {
                problems.push(format!("{who}: {} needs a proof", cell.level.label()));
            }
            if cell.level == Level::Partial && cell.note.is_empty() {
                problems.push(format!("{who}: partial needs a note saying which part"));
            }
            if matches!(cell.level, Level::NotApplicable) && !cell.proof.is_empty() {
                problems.push(format!("{who}: n/a takes no proof"));
            }
            for one in cell.proof.split("; ").filter(|one| !one.is_empty()) {
                if !(one.starts_with("test:")
                    || one.starts_with("release:")
                    || one.starts_with("doc:"))
                {
                    problems.push(format!(
                        "{who}: proof `{one}` must start with test:, release: or doc:"
                    ));
                }
            }
        }
    }
    if caps.write.iter().any(|cell| cell.level.works()) && !caps.can_read() {
        problems.push(format!("{}: writes but does not read", caps.id));
    }
    problems
}

fn cell_text(cell: Option<&Cell>, other: Option<&Cell>) -> String {
    let Some(cell) = cell else {
        // A feature the format does not have is absent on both sides.
        return match other {
            Some(other) if other.level == Level::NotApplicable => "n/a".to_string(),
            _ => "-".to_string(),
        };
    };
    let mut text = cell.level.label().to_string();
    if !cell.proof.is_empty() {
        text.push_str(" (`");
        text.push_str(&cell.proof.replace("; ", "`, `"));
        text.push_str("`)");
    }
    if !cell.note.is_empty() {
        text.push_str(": ");
        text.push_str(cell.note);
    }
    text
}

/// The table a crate's README shows: one row per feature, a read and a write
/// column, then the limits as a list.
#[must_use]
pub fn render_table(caps: &Capabilities) -> String {
    let mut features: Vec<Feature> = Vec::new();
    for cell in caps.read.iter().chain(caps.write.iter()) {
        if !features.contains(&cell.feature) {
            features.push(cell.feature);
        }
    }
    let mut out = String::new();
    out.push_str(&format!("**{}** ({})\n\n", caps.name, caps.kind.label()));
    if features.is_empty() {
        out.push_str("Not supported yet.\n");
    } else {
        out.push_str("| Feature | Read | Write |\n|---|---|---|\n");
        for feature in features {
            out.push_str(&format!(
                "| {} | {} | {} |\n",
                feature.label(),
                cell_text(caps.cell(feature, false), caps.cell(feature, true)),
                cell_text(caps.cell(feature, true), caps.cell(feature, false))
            ));
        }
    }
    if !caps.limits.is_empty() {
        out.push_str("\nLimits and unsupported features:\n\n");
        for limit in caps.limits {
            out.push_str(&format!("- {limit}\n"));
        }
    }
    if let Some(rule) = caps.name_rule {
        let unit = match rule.unit {
            NameUnit::Bytes => "bytes",
            NameUnit::Utf16 => "UTF-16 units",
            NameUnit::Chars => "characters",
        };
        out.push_str("\nNames: ");
        if let Some(max) = rule.max_len {
            out.push_str(&format!("up to {max} {unit}, "));
        }
        out.push_str(rule.encoding);
        if !rule.forbidden.is_empty() {
            out.push_str(&format!("; refused: {}", rule.forbidden));
        }
        out.push_str(".\n");
    }
    out
}

fn side_summary(caps: &Capabilities, write: bool) -> String {
    let cells = if write { caps.write } else { caps.read };
    // The best a side does: a layer has no folders to browse, so the summary
    // looks at every cell rather than at one feature.
    if let Some(best) = cells
        .iter()
        .map(|cell| cell.level)
        .filter(|level| level.works())
        .max()
    {
        return best.label().to_string();
    }
    if cells.iter().any(|cell| cell.level == Level::Partial) {
        return "partial".to_string();
    }
    if write && cells.is_empty() {
        return "no writer".to_string();
    }
    "not supported".to_string()
}

/// The page `docs/capabilities.md` shows: one summary row per described
/// format, then each one's table, then the gap list.
#[must_use]
pub fn render_matrix(all: &[&Capabilities]) -> String {
    let mut out = String::new();
    out.push_str("| Format | Kind | Crate | Read | Write |\n|---|---|---|---|---|\n");
    for caps in all {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            caps.name,
            caps.kind.label(),
            if caps.crate_name.is_empty() {
                "none yet"
            } else {
                caps.crate_name
            },
            side_summary(caps, false),
            side_summary(caps, true)
        ));
    }
    for caps in all {
        out.push_str(&format!("\n### {}\n\n", caps.name));
        out.push_str(&render_table(caps));
    }
    out.push_str("\n## Gaps\n\nCells where the format has the feature and the crate lacks it or does it in part.\n\n");
    let mut any = false;
    for caps in all {
        for (write, cell) in caps.gaps() {
            any = true;
            out.push_str(&format!(
                "- {} {} {}: {}\n",
                caps.name,
                if write { "write" } else { "read" },
                cell.feature.label(),
                cell_text(Some(cell), None)
            ));
        }
    }
    if !any {
        out.push_str("None recorded.\n");
    }
    out
}

/// The environment variable that turns the sync checks into rewrites.
pub const UPDATE_VARIABLE: &str = "DISK_ATLAS_UPDATE_CAPABILITIES";

fn updating() -> bool {
    std::env::var_os(UPDATE_VARIABLE).is_some()
}

/// Checks that the block between `<!-- capabilities:ID -->` and
/// `<!-- /capabilities:ID -->` in the file at `path` holds `rendered`; with
/// [`UPDATE_VARIABLE`] set, writes it (the markers are added at the end when
/// the file has none). For a test in each crate that guards its README.
///
/// # Errors
/// The text is out of date, or the file cannot be read or written.
pub fn sync_block(path: &Path, id: &str, rendered: &str) -> Result<(), String> {
    let open = format!("<!-- capabilities:{id} -->");
    let close = format!("<!-- /capabilities:{id} -->");
    // A checkout with CRLF line ends holds the same text.
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .replace("\r\n", "\n");
    let wanted = format!("{open}\n{rendered}{close}");
    let current = match (text.find(&open), text.find(&close)) {
        (Some(start), Some(end)) if end > start => text.get(start..end.saturating_add(close.len())),
        _ => None,
    };
    if current == Some(wanted.as_str()) {
        return Ok(());
    }
    if !updating() {
        return Err(format!(
            "{}: the capability table is out of date; run the test again with {UPDATE_VARIABLE}=1",
            path.display()
        ));
    }
    let new_text = match (text.find(&open), text.find(&close)) {
        (Some(start), Some(end)) if end > start => {
            let tail = text.get(end.saturating_add(close.len())..).unwrap_or("");
            format!("{}{wanted}{tail}", text.get(..start).unwrap_or(""))
        }
        _ => format!("{}\n## Capabilities\n\n{wanted}\n", text.trim_end()),
    };
    std::fs::write(path, new_text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Checks that the whole file at `path` is `rendered`; with
/// [`UPDATE_VARIABLE`] set, writes it. For `docs/capabilities.md`.
///
/// # Errors
/// The text is out of date, or the file cannot be read or written.
pub fn sync_file(path: &Path, rendered: &str) -> Result<(), String> {
    if std::fs::read_to_string(path).is_ok_and(|text| text.replace("\r\n", "\n") == rendered) {
        return Ok(());
    }
    if !updating() {
        return Err(format!(
            "{}: out of date; run the test again with {UPDATE_VARIABLE}=1",
            path.display()
        ));
    }
    std::fs::write(path, rendered).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const READ: &[Cell] = &[
        Cell::new(Feature::Browse, Level::RealImages).proof("test:browse_works"),
        Cell::new(Feature::Acls, Level::NotApplicable),
    ];
    const WRITE: &[Cell] = &[
        Cell::new(Feature::Create, Level::GeneratedImages).proof("release:Demo"),
        Cell::new(Feature::Journal, Level::Partial).note("replay only"),
        Cell::new(Feature::Xattrs, Level::NotSupported),
    ];
    const CAPS: Capabilities = Capabilities::new("demo", "Demo FS", Kind::Filesystem, READ, WRITE)
        .crate_name("atlas-demo")
        .limits(&["no volumes over 2 TiB"])
        .name_rule(NameRule::new(255, NameUnit::Bytes, "UTF-8").forbidden("NUL and /"));

    #[test]
    fn a_sound_description_validates_and_answers() {
        assert!(validate(&CAPS).is_empty());
        assert!(CAPS.can_read() && CAPS.can_write());
        assert_eq!(CAPS.level(Feature::Acls, false), Some(Level::NotApplicable));
        assert_eq!(CAPS.level(Feature::Acls, true), None);
        let gaps: Vec<_> = CAPS.gaps().map(|(w, c)| (w, c.feature)).collect();
        assert_eq!(
            gaps,
            vec![(true, Feature::Journal), (true, Feature::Xattrs)],
            "n/a is not a gap"
        );
    }

    #[test]
    fn unproven_claims_and_unexplained_partials_are_refused() {
        const BAD: &[Cell] = &[
            Cell::new(Feature::Browse, Level::RealImages),
            Cell::new(Feature::Journal, Level::Partial),
            Cell::new(Feature::Browse, Level::Implemented).proof("whatever"),
        ];
        let caps = Capabilities::new("Bad id", "Bad", Kind::Image, BAD, &[]);
        let problems = validate(&caps);
        assert!(problems.iter().any(|p| p.contains("lowercase")));
        assert!(problems.iter().any(|p| p.contains("needs a proof")));
        assert!(problems.iter().any(|p| p.contains("which part")));
        assert!(problems.iter().any(|p| p.contains("listed twice")));
        assert!(problems.iter().any(|p| p.contains("must start with")));
    }

    #[test]
    fn a_layer_reads_by_unlocking_and_writes_by_overwriting() {
        const R: &[Cell] = &[Cell::new(Feature::Password, Level::Implemented)];
        const W: &[Cell] = &[Cell::new(Feature::Overwrite, Level::Implemented)];
        let caps = Capabilities::new("l", "L", Kind::Layer, R, W);
        assert!(caps.can_read() && caps.can_write() && validate(&caps).is_empty());
    }

    #[test]
    fn a_writer_without_a_reader_is_refused() {
        const W: &[Cell] = &[Cell::new(Feature::Create, Level::Implemented)];
        let caps = Capabilities::new("w", "W", Kind::Filesystem, &[], W);
        assert!(validate(&caps).iter().any(|p| p.contains("does not read")));
    }

    #[test]
    fn a_planned_format_claims_nothing() {
        let caps = Capabilities::planned("zfs", "ZFS", Kind::Filesystem);
        assert!(!caps.can_read() && !caps.can_write());
        assert!(validate(&caps).is_empty());
        assert!(render_table(&caps).contains("Not supported yet."));
        assert!(
            render_matrix(&[&caps])
                .contains("| ZFS | filesystem | none yet | not supported | no writer |")
        );
    }

    #[test]
    fn the_table_shows_both_sides_the_limits_and_the_name_rule() {
        let table = render_table(&CAPS);
        assert!(table.contains("| Create | - | generated images (`release:Demo`) |"));
        assert!(table.contains("| Journal | - | partial: replay only |"));
        assert!(table.contains("- no volumes over 2 TiB"));
        assert!(table.contains("Names: up to 255 bytes, UTF-8; refused: NUL and /."));
    }

    #[test]
    fn sync_block_checks_then_rewrites_between_the_markers() {
        let dir = std::env::temp_dir().join(format!("atlas-cap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("README.md");
        std::fs::write(&path, "# T\n\ntext\n").unwrap();
        // Out of date and not updating: refused.
        assert!(
            sync_block(&path, "demo", "rows\n")
                .unwrap_err()
                .contains("out of date")
        );
        // The rewrite itself needs the environment variable, which edition 2024
        // makes unsafe to set: this test covers the check, the app's tests the rewrite.
        std::fs::write(
            &path,
            "# T\n<!-- capabilities:demo -->\nrows\n<!-- /capabilities:demo -->\nafter\n",
        )
        .unwrap();
        assert!(sync_block(&path, "demo", "rows\n").is_ok());
        std::fs::write(
            &path,
            "# T\r\n<!-- capabilities:demo -->\r\nrows\r\n<!-- /capabilities:demo -->\r\n",
        )
        .unwrap();
        assert!(
            sync_block(&path, "demo", "rows\n").is_ok(),
            "CRLF checkouts match"
        );
        assert!(sync_block(&path, "demo", "other\n").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
