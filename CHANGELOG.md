# Changelog

## Unreleased

- Feature `model`: `testkit::model`, random sequences of writes run on a writer and on a model of the tree, compared and shrunk (Y6 K1). Test support; adds `proptest` when on.
- `testkit::model`: `ATLAS_MODEL_OUT=<folder>` (with `ATLAS_MODEL_SAMPLE`, 16) keeps the closed volume of the first sequences as `<format>-seed<seed>.img` for an outside checker; `run_sampling` takes the same as an argument (Y6 K10).

- `JournalState::ReplayedChanges { redone, undone }`: a log replayed in memory by a format that counts single changes (NTFS). Additive (Y5 N6).

- `FileSystem::file_attributes` (Windows attribute bits) and `FileSystem::holes` (the sparse ranges of a file), both defaulted to nothing, so that a copy of a volume's items can carry them (Y5 N5b). Additive.
- `repair`: repair inside a write (`RepairJournal`, `Saved`): a writer fixes only what the native checker fixes without asking, keeps the old bytes first and says what it did (Y5 M1). Additive.
- `JournalState::Partial { transactions, reason }`: the journal was replayed but newer changes are in a part that was not read (ext4 fast commits). Additive (the enum is `#[non_exhaustive]`) (Y5 L1).
- `FileSystem::link_count`, `volume_uuid` (with `VolumeUuid`), `health` (with `VolumeHealth`, `HealthFlag`, `WriteVerdict`) and `capabilities`, all defaulted (`None`, `Ok(None)`, unknown, `None`); the default health is never "writable". The rule that a volume in a state that forbids writing is `Error::ReadOnly`, not `Unsupported`, is written on both variants; `FileSystemWrite::batch` now says what each writer does (Y5 A4). Additive.
- `verify`: verify after write, the read-back half of the write contract (`Tee` and `Fingerprinter` fingerprint the source as it streams out, `read_back` fingerprints the node on the committed volume, `Fingerprint::check` and the new `Error::VerifyFailed` name the file that differs, `VerifyPolicy` says when it runs) (Y5 A2). Additive.
- `capability`: what a format crate can do as static data (`Capabilities`, `Cell`, `Feature`, `Level`, `NameRule`), read and write kept apart, every cell with how it is known and its proof; `validate`, `render_table`, `render_matrix` and `sync_block` / `sync_file` for the generated README tables and `docs/capabilities.md` (Y5 A1). Additive.

## 26.1.1-a

- Version moves to 26.1.1-a with the rest of the atlas crates (no licence change: MIT OR Apache-2.0).
- `FileSystemWrite::set_mode`, `set_owner` and `check`; `NewFile::unix` (`UnixMeta`), `WriteSupport::unix`, `CheckReport`.
- Feature `testkit`: a device that loses power, crash-cut runs, the standard write operations and the `expect.json` for outside checkers.

## 26.0.3-a

Write interface: BlockTarget, WritableSlice, MemTarget, FileTarget, FileSystemWrite, and a bitmap allocator.

## 26.0.2-a

Crate metadata: the documentation link now points to https://disk-atlas.julianloy.com/docs and the homepage field is removed. No code changes.

## 26.0.1-a

New version scheme (26.MAJOR.MINOR-a|b|s: year, major, minor, alpha, beta or stable). No code changes. Replaces 0.1.0, which is yanked.

## 0.1.0

- Initial release, extracted from Disk Atlas: the `Error` type, `BlockSource`
  with `Slice`, `MemSource` and `FileSource`, and the `FileSystem` trait with
  its model types.
