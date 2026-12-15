# atlas-fs-core API review (P5)

Written for unit A3 of Disk Atlas Y5, 2026-12-15. **Julian chose the additive set (2026-12-15, ask e12151754432ee): items 1, 2, 3, 7 and 9 and the written write semantics of item 5. Built in unit A4 (fs-core); each crate's implementation is a unit of the lane that owns it. Items 4, 6 and 8, and a transaction type, wait for Y6.**

**Method.** Read `fs.rs`, `error.rs`, `capability.rs` and `io/`, then the call sites that matter: the `identity`, `link_count`, `security` and `JournalState` users in the filesystem crates, and the refusal sites A2 listed. Cells that the capability matrix marks "lane N audits" or "lane L audits" are not findings here.

## The rule that orders everything: what breaks callers

| Item | Today | A change breaks the crates when |
|---|---|---|
| `FileSystem`, `FileSystemWrite` | traits with defaulted methods | never, if the new method has a default |
| `Error`, `JournalState`, `Level`, `Feature`, `Capabilities` | `#[non_exhaustive]` | never: add a variant or field freely |
| `Metadata`, `VolumeInfo`, `VolumeIdentity`, `CheckReport`, `CheckProblem` | **public fields, no `non_exhaustive`, built as literals** (`Metadata {` / `VolumeInfo {` in about 20 files: hfsplus, ntfs, fat, exfat, udf, xfs, squashfs, littlefs, iso9660, hfs, f2fs, ext, erofs, cramfs, btrfs, apfs, affs) | any new field |

So the order is: defaulted trait methods first, new types second, new fields on the literal-built structs last. N, L and M are editing those crates now (wave 2); a field added to `Metadata` lands as a compile error in every one of their branches. Where a field would be natural, this review proposes a defaulted method instead.

## 1. Hard links

- **Today.** Write side: `FileSystemWrite::link` and `remove_name` (`fs.rs:1273`, `:1285`), `WriteSupport::links`. Read side: nothing. `Metadata` has no link count. xfs (`lib.rs:406`), btrfs (`:578`) and f2fs (`:392`) each have an inherent `link_count(node) -> Result<u32>`; ntfs (`write/links.rs:116`) and ext (`write/inode.rs:247`) have private helpers. HFS+ and APFS count links in their own way (indirect nodes, `nlink` in the inode).
- **Gap.** The app cannot say "this file has 3 names" or warn before deleting a linked item without a format-specific call. `scan` already says a node may be reported under several parents.
- **Proposal (additive).** `FileSystem::link_count(&self, node) -> Result<Option<u32>>`, default `Ok(None)` ("the format has no hard links, or this reader does not count them"). Each crate renames its inherent method and returns `Some`. Format-specific: how a count is kept (HFS+ indirect-node refcounts, APFS `nlink`, NTFS `$FILE_NAME` attributes), and folder links (HFS+, which stays out of the count).
- **Owner and order.** Trait method in fs-core: A (A4). Each crate's one-line implementation: the owning lane. **Order 1** (nearly free).

## 2. Volume identity

- **Today.** `VolumeIdentity { id, change }` (`fs.rs:607`) via `FileSystem::identity()`; implemented by hfsplus, apfs, ntfs, ext, xfs, btrfs, f2fs. Its only consumers are the saved search index and folder sizes (`state/search.rs`, `sizes.rs`, `index_watch.rs`). `VolumeInfo` carries a name but no UUID or serial.
- **Gap.** FAT, exFAT and UDF return `None`, so their search index is never saved. FAT has a volume serial (boot sector) and exFAT a serial too, but neither has a change counter: `change` there would have to be derived (FSInfo next-free hint plus the dirty-flag history is not reliable; the honest value is a hash of the FAT's first and last sectors plus the root directory's first cluster, cheap and "may change" in the contract's own wording). UDF has the volume set identifier and the logical volume integrity descriptor's recording time. Properties and the volume list cannot show a UUID or serial at all.
- **Proposal.** (a) Additive: FAT, exFAT and UDF implement `identity()` with the rules above, each documented as best effort. (b) Additive: a `VolumeIdentity`-independent accessor `FileSystem::volume_uuid(&self) -> Option<VolumeUuid>` where `VolumeUuid` is a new enum (`Uuid([u8;16])`, `Serial32(u32)`, `Serial64(u64)`), default `None`, for display and for matching a volume across mounts. Kept apart from `id` on purpose: `id` is a search-index key and may be a hash. Per format: where the number comes from, and that two volumes cloned from one image share it.
- **Owner and order.** Trait method: A. Implementations: M (FAT, exFAT, UDF), the others as one-liners by their lanes. **Order 2.**

## 3. Health and state

- **Today.** Read side: `JournalState` in `VolumeInfo::journal` (`fs.rs:431`), `None` for formats without a journal. Write side: `FileSystemWrite::check() -> CheckReport` (`fs.rs:1351`), which exists only on a mounted writer. A dirty, hibernated, unreplayed or "not cleanly unmounted" volume is learned by trying to mount it for writing and receiving an error string (A2's table: HFS `write.rs:1457`, APFS `tx.rs:267`, NTFS `volume.rs:238`, Btrfs `commit.rs:84`, FAT, exFAT, F2FS, XFS, ext, AFFS).
- **Gap.** The app cannot say "this volume cannot be written because it is dirty (run First Aid)" before the user asks for a write, nor show a state badge on a read-only mount. `VolumeState` already exists (`fs.rs:2297`, for containers: locked, unlocked), so the name is taken.
- **Proposal (additive).** `FileSystem::health(&self) -> VolumeHealth`, default `VolumeHealth::unknown()`, with `VolumeHealth { state: Vec<HealthFlag>, writable: WriteVerdict }`, `HealthFlag` `#[non_exhaustive]` (`Dirty`, `Hibernated`, `UnreplayedJournal`, `ErrorsRecorded`, `ReadOnlyFeature`, `Unfinished` (a cut-off write the format repairs on mount), `Unknown`), `WriteVerdict { Allowed, AllowedAfterReplay, Refused(HealthFlag) }`. It answers from what mounting already read (no extra I/O), so the refusal sites and the verdict share one decision function per format (today each writer re-derives it). **Per format:** which flags exist (HFS+ journal replay is `AllowedAfterReplay`; XFS and Btrfs refuse an unreplayed log; littlefs is always `Allowed`).
- **Owner and order.** Types and default in fs-core: A. The verdict function per format: N, L, M for their crates (the same work as A2's missing refusal tests), A for littlefs and AFFS. **Order 3.**

## 4. Structured diagnostics

- **Today.** `CheckProblem { kind: Damage | Leftover, message: String }` (`fs.rs:1068`); `JournalState::NotReplayed { reason: String }`; refusals are `Error::ReadOnly { reason }`. A refusal is a sentence the app shows verbatim; it cannot localise it or pick an icon, and a test has to match text.
- **Gap.** Nothing machine-readable says *what* was wrong, only how bad.
- **Proposal.** Add `code: ProblemCode` (`#[non_exhaustive]`, small shared set: `FreeSpaceMismatch`, `OrphanedBlocks`, `DirtyFlag`, `ChecksumMismatch`, `LinkCountMismatch`, `Other`) to `CheckProblem`. `CheckProblem` has public fields and no `non_exhaustive`: adding a field breaks every literal, so it is built as `#[non_exhaustive]` with a `CheckProblem::new(kind, code, message)` constructor first, and only crates that already call `CheckReport::add` (the sole place that builds one) change: `add` keeps its signature and gains an `add_coded`. For refusals, the `HealthFlag` of item 3 is the code; `Error::ReadOnly` gains no field (it is `#[non_exhaustive]` on the enum, not on the variant, so adding a field to the variant would break matches).
- **Per format.** The text stays; the code is the best common name, `Other` where nothing fits.
- **Owner and order.** A for the types; each lane tags its `add` calls when it next touches them. **Order 4**, and only with item 3.

## 5. A write transaction

- **Today (read from the writers, A4).** `FileSystemWrite::batch(f)` (`fs.rs`): the default runs `f` once, each operation its own commit, nothing pending. Four writers override it:

| Writer | When `f` fails or is cancelled | Source |
|---|---|---|
| HFS+ | what `f` finished is committed (`flush` always runs), `f`'s error returned | `atlas-hfsplus/src/write.rs` `batch` |
| APFS | what `f` finished is committed, `f`'s error wins | `atlas-apfs/src/write/volume.rs` `batch` |
| Btrfs | pending work is flushed at the outermost batch's end (a depth counter), `f`'s error wins | `atlas-btrfs/src/write/volume.rs` `batch` |
| NTFS | staged creations and renames are committed, **except** that an operation that fails after it began to change the volume drops the whole uncommitted group: files `f` saw succeed can be gone, and `batch` fails (`lost` counter) | `atlas-ntfs/src/write/fs_impl.rs` `batch` |
| every other writer (FAT, exFAT, ext, XFS, F2FS, HFS, UDF, AFFS, littlefs) | the default: nothing is pending, nothing is lost, nothing is atomic across operations | no override found |

  No writer promises "all of `f` or none of it". The text is now in the `batch` doc comment. FAT and exFAT order their writes and repair on mount; CoW and journaled formats are atomic per commit, with different granularity.
- **Gap.** No type states "everything in this closure or nothing". Rolling a `Transaction` type into the trait would promise something FAT, exFAT and littlefs-style formats cannot keep, and would touch every writer.
- **Proposal.** Not a type. The per-writer semantics are written down (the table above and the `batch` doc comment: done in A4). A `Feature::Atomicity` and a defaulted `atomicity()` method were not built: a new `Feature` forces a regenerated README in every crate and a method on `FileSystemWrite` must be forwarded by every wrapper, for a fact the doc already states. Leave a transaction type until at least three writers agree on the contract.
- **Owner and order.** The table: each lane for its crates, collected by A. **Y6** for a type; the documented semantics belong in Y5 because verify-after-write already depends on them.

## 6. Async I/O

- **Today.** `BlockSource`/`BlockTarget` (`io/block.rs:20`, `:184`) are blocking and thread-safe by design; the app owns every executor (project rule 3).
- **Recommendation: no async in the engine.** An `async` trait would pull a runtime or `Future` machinery into every `atlas-*` crate (crates.io consumers included), cannot be cancelled mid-read without the same token we already have, and buys nothing the app does not already have through its background executors. The in-rule alternatives: `Error::Cancelled` and a cancellation token on long calls (`scan` already takes a `ControlFlow` visitor), and a defaulted vectored read on `BlockSource` (`read_many(&[(offset, len)])`) so a layer can issue a batch (useful for `scan`, B-tree walks, and later for network targets). The vectored read is additive and optional; it belongs to a performance task with a benchmark (rule 5), not to this review.
- **Order.** Leave as is. Revisit only if a network or device backend needs it.

## 7. Consistent errors

- **Today.** One shared `Error` (`#[non_exhaustive]`) with `Io`, `Corrupt`, `Unsupported`, `ReadOnly`, `NoSpace`, `AlreadyExists`, `InvalidName`, `NotEmpty`, `Cancelled`, `VerifyFailed` and others, and the crates use it directly (only `atlas-dsstore` and `atlas-hop` define their own, and those are not filesystems). The variants are consistent. **The use of them is not**: a dirty or unreplayed volume is refused with `ReadOnly` by HFS (`write.rs:137`), HFS+, APFS (`write/tx.rs:59`), NTFS (`write/volume.rs:73`) and XFS (`write/log.rs:262`), and with `Unsupported` by Btrfs (`commit.rs:84`: "writing a Btrfs volume with an unreplayed log") and F2FS (`engine.rs:175`: "was not unmounted cleanly"). The app cannot tell "this volume is not writable now, fixable by the user" from "this format cannot do that" without matching text.
- **Proposal.** (a) A rule, not code: *a volume in a state that forbids writing is `ReadOnly { reason }`; a format that lacks a feature is `Unsupported`.* Move Btrfs and F2FS (and any others found by a grep of `unsupported(` in `write/mount*`/`commit`) to `ReadOnly`. A change of variant, not of text, and the refusal tests A2 listed as missing are the place to pin it. (b) With item 3, `ReadOnly` gets the health flag through the `reason` text unchanged; the flag comes from `health()`, not from the error.
- **Owner and order.** The rule goes into `error.rs` docs: A. The two moves: L (Btrfs, F2FS). **Order 1**, no new API.

## 8. A common ACL form

- **Today.** NTFS has a full parser in `atlas-ntfs/src/security.rs` (SIDs, ACEs, `Acl`, `Descriptor`, `AceKind`, an edit module) behind `FileSystem::security(node)` (raw self-relative descriptor, `fs.rs:807`) and `FileSystemWrite::set_security(.., ApplySecurity)`. POSIX ACLs on ext, Btrfs, XFS and F2FS are `system.posix_acl_access` and `_default` extended attributes (`atlas-ext/src/xattr.rs`, btrfs `write/xattr.rs`), readable raw. The HFS+ ACL is a raw attribute; APFS has the NFSv4-style `com.apple.system.Security`. The capability cells for these say "raw, not interpreted" and the N and L audits have not yet confirmed what each write path preserves.
- **Gap.** No way to show "who can do what" the same way on every volume, and no way to carry an ACL across formats on copy.
- **Proposal.** Read-only first. `FileSystem::access_list(&self, node) -> Result<Option<AccessList>>`, default `Ok(None)`, with `AccessList { model: Posix | Nt | Nfs4, entries: Vec<AccessEntry> }`, `AccessEntry { who: Principal, kind: Allow | Deny, rights: Rights, flags }` where `Principal` is `User(u32)`, `Group(u32)`, `Everyone`, `Sid(Vec<u8>)`, `Name(String)`. **Not a lowest common denominator**: `model` says which rules apply (POSIX has no deny, NT has inheritance), and writing stays per format through `set_security` and xattrs. A conversion between models is a separate, lossy, opt-in step that tells the user what it loses.
- **Per format.** NT: the existing parser. POSIX: parse the xattr (a small, well-specified format). NFSv4/APFS and HFS+: parse the attribute after the audit says what the format holds.
- **Owner and order.** Wait for the N and L audits (N2, L1) before fixing the shape. **Y6**, read side only, after those units.

## 9. The carried item: `FileSystem::capabilities()`

A1 left this open. **Decision: add it, with owner A4, and keep the probe-content lookup.** Today `disk_atlas_lib::fs::capabilities::for_content` maps a probe result to a description; that is right for the app (it knows the probe before it mounts) and it stays. A defaulted `fn capabilities(&self) -> Option<&'static Capabilities>` on `FileSystem` (default `None`) lets a caller holding only an `Arc<dyn FileSystem>` (a snapshot from `open_snapshot`, a filesystem inside a layer) ask what the open volume can do, without re-probing. Each crate returns its own `CAPABILITIES` (one line). It breaks nothing. Without it the answer "can I write here" for a nested volume needs the probe kept alongside; that is the only reason to add it, and it is a small one, so it rides with item 3, not by itself.

## Order, and what stays per format

1. **Now, free of breakage:** the error rule (item 7), `link_count` (item 1), the documented write semantics and `Atomicity` (item 5, doc part).
2. **Next, additive:** identity for FAT, exFAT and UDF and `volume_uuid` (item 2), `health()` with the refusal verdict (item 3), `capabilities()` (item 9).
3. **With the above, if wanted:** `ProblemCode` (item 4).
4. **Y6:** the common ACL view (item 8, after N2 and L1), a transaction type (item 5), a vectored read (item 6).
5. **Not built:** async I/O, a lowest-common-denominator ACL or write API, new fields on `Metadata` or `VolumeInfo` (every format would have to be touched while three lanes edit them).

What stays per format regardless: how a count, an identity, an ACL or a state is stored and read; every writer's own commit and replay; the text of every message.

## The question for Julian

Which of these does Y5 build? The recommended set is the additive one: items 1, 2, 3, 7 and 9 plus the written write semantics (item 5, doc part). The ACL view, a transaction type and a vectored read go to Y6, because they touch every writer and the N and L audits have not yet said what each format preserves. Async I/O is not recommended for any year.
