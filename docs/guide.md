## Block sources and targets

Every reader starts from a [`BlockSource`](crate::io::block::BlockSource): a run of bytes of a fixed size, read at any offset. It has no cursor, so any number of threads may read at once.

| Method | Contract |
|---|---|
| `len` | The size in bytes. It does not change while the source is open. |
| `sector_size` | The logical sector size, a power of two from 512 to 65536. Sources that are not devices report 512. |
| `read_at` | Fills the whole buffer or fails. A range past the end, or one whose end overflows, is [`Error::OutOfBounds`](crate::error::Error::OutOfBounds) and reads nothing. |
| `read_bulk` | The same, for large sequential reads. A cache may pass these straight through. It defaults to `read_at`. |

### What the crate provides

- [`FileSource`](crate::io::file::FileSource) opens a host file read-only. The size is taken once, at open. The file is never memory mapped, so a file that shrinks or disappears is an I/O error, not a crash. It works on Unix and Windows hosts.
- [`MemSource`](crate::io::block::MemSource) holds the bytes in memory. `with_sector_size` models a disk with 4096-byte sectors.
- [`Slice`](crate::io::block::Slice) is a sub-range of another source, such as one partition. Offsets are relative to its start, and it never reads outside its range.

`FileSource` takes its size from the file's metadata, so it is meant for image files. To read a raw device, write a source of your own that asks the system for the size and sector size.

### Writing to a source of your own

A source only has to do two things right: report its size, and check every range. [`check_range`](crate::io::block::check_range) does the check.

```rust,no_run
use atlas_fs_core::error::Result;
use atlas_fs_core::io::block::{BlockSource, check_range};

/// A source of `size` zero bytes.
struct Zeros {
    size: u64,
}

impl BlockSource for Zeros {
    fn len(&self) -> u64 {
        self.size
    }

    fn sector_size(&self) -> u32 {
        512
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        check_range(offset, buf.len(), self.size)?;
        buf.fill(0);
        Ok(())
    }
}
```

### Targets

A [`BlockTarget`](crate::io::block::BlockTarget) is a source that can also be written. Writers take one.

- `write_at` writes the whole buffer or fails. It is bounded like a read, so a write never grows the medium.
- `flush` is a durable barrier: every write that returned before it is on the medium when it returns.
- `set_len` changes the length. Only targets that are files can do it. The default refuses.

[`FileTarget`](crate::io::file::FileTarget) opens an existing file for reading and writing. It never creates or truncates one. On Windows it holds a share mode that stops any other handle from writing the file. Unix has no such lock here, so make sure only one writer has the file. [`MemTarget`](crate::io::block::MemTarget) is the same in memory, for tests, and [`WritableSlice`](crate::io::block::WritableSlice) is one partition of a target.

## The FileSystem trait

A [`FileSystem`](crate::fs::FileSystem) is a tree of nodes named by [`NodeId`](crate::fs::NodeId). An id means something only to the volume that gave it. All methods block, and any number of threads may call them at once.

### Required methods

| Method | Answers |
|---|---|
| `info` | The volume's name, format, sizes and journal state. It must answer from memory. |
| `root` | The top folder. |
| `metadata` | Everything known about one node. |
| `lookup` | The entry with a given name, compared the way the format compares names. |
| `read_dir` | A [`DirStream`](crate::fs::DirStream) over a folder. |

### Optional methods

Every other method has a default that says "this format has none" or "cannot say". A new reader starts with the five above and grows.

| Method | Default |
|---|---|
| `open` (a file's content as a `BlockSource`) | `Unsupported` |
| `extents`, `allocation_map` (where data lies on disk) | `Unsupported` |
| `xattrs`, `read_xattr` | none |
| `security` (a Windows security descriptor), `file_attributes` | `None` |
| `holes` (sparse ranges) | none |
| `snapshots`, `open_snapshot` | none, `Unsupported` |
| `scan` (every entry of the volume) | a breadth-first walk with `read_dir` |
| `identity`, `volume_uuid`, `link_count` | `None` |
| `health` | unknown |
| `capabilities` | `None` |
| `writer` | `None`, a read-only mount |

`open` may read metadata, but never the content. A damaged file then fails in `read_at`, at the damage, and the rest of it stays readable.

### Listing a folder

A stream appends entries to a [`DirBatch`](crate::fs::DirBatch), which keeps all names of a page in one buffer.

- Entries come in whatever order is cheapest. `.` and `..` are never reported.
- A call with `max == 0` appends nothing and returns `More`.
- After an error, the entries already appended stay valid, and the stream is finished.
- A single entry whose metadata cannot be read is reported without its size and date. It is not an error.

[`default_scan`](crate::fs::default_scan) lists each folder once, so a cycle on a damaged disk ends. It never follows symbolic links. A folder that fails counts as skipped. It stops after [`MAX_SCAN_FOLDERS`](crate::fs::MAX_SCAN_FOLDERS) folders.

### A complete reader

This volume holds one file in its top folder.

```rust,no_run
use std::sync::Arc;

use atlas_fs_core::error::{Error, Result};
use atlas_fs_core::fs::{
    DirBatch, DirEntry, DirProgress, DirStream, EntryFlags, FileSystem, Metadata, NodeId,
    NodeKind, Stream, VolumeInfo,
};
use atlas_fs_core::io::block::{BlockSource, MemSource};

const ROOT: NodeId = NodeId(1);
const FILE: NodeId = NodeId(2);
const NAME: &str = "hello.txt";

struct OneFile {
    content: Arc<[u8]>,
}

struct Listing {
    size: u64,
    done: bool,
}

impl DirStream for Listing {
    fn next_batch(&mut self, out: &mut DirBatch, max: usize) -> Result<DirProgress> {
        if max == 0 {
            return Ok(DirProgress::More);
        }
        if !self.done {
            out.push(DirEntry {
                node: FILE,
                name: NAME,
                kind: NodeKind::File,
                size: Some(self.size),
                resource_size: None,
                modified: None,
                flags: EntryFlags::EMPTY,
            });
            self.done = true;
        }
        Ok(DirProgress::Done)
    }
}

impl FileSystem for OneFile {
    fn info(&self) -> VolumeInfo {
        VolumeInfo::new("one file")
    }

    fn root(&self) -> NodeId {
        ROOT
    }

    fn metadata(&self, node: NodeId) -> Result<Metadata> {
        let (kind, size) = match node {
            ROOT => (NodeKind::Directory, None),
            FILE => (NodeKind::File, Some(self.content.len() as u64)),
            _ => return Err(Error::NotFound { node: node.0 }),
        };
        Ok(Metadata {
            node,
            kind,
            size,
            resource_size: None,
            created: None,
            modified: None,
            accessed: None,
            flags: EntryFlags::EMPTY,
            link_target: None,
            finder_codes: None,
            owner: None,
            attributes: None,
            finder_info: None,
        })
    }

    fn lookup(&self, dir: NodeId, name: &str) -> Result<Option<NodeId>> {
        if dir != ROOT {
            return Err(Error::NotADirectory { node: dir.0 });
        }
        Ok((name == NAME).then_some(FILE))
    }

    fn read_dir(&self, dir: NodeId) -> Result<Box<dyn DirStream>> {
        if dir != ROOT {
            return Err(Error::NotADirectory { node: dir.0 });
        }
        let size = self.content.len() as u64;
        Ok(Box::new(Listing { size, done: false }))
    }

    fn open(&self, node: NodeId, stream: Stream) -> Result<Arc<dyn BlockSource>> {
        match (node, stream) {
            (FILE, Stream::Data) => Ok(Arc::new(MemSource::new(self.content.clone()))),
            (FILE, Stream::Resource) => Err(Error::NoSuchStream { node: node.0 }),
            (ROOT, _) => Err(Error::IsADirectory { node: node.0 }),
            _ => Err(Error::NotFound { node: node.0 }),
        }
    }
}
```

## Volume states and health

### Containers and locked volumes

Some formats hold several volumes, and some volumes are encrypted. A container reports each as a [`ContainerVolume`](crate::fs::ContainerVolume): a name, an optional [`VolumeRole`](crate::fs::VolumeRole) (system, data, preboot, recovery or VM) and a [`VolumeState`](crate::fs::VolumeState).

| State | Meaning |
|---|---|
| `Ready` | Mounted, as a `FileSystem`. |
| `Locked` | Encrypted. A [`LockedVolume`](crate::fs::LockedVolume) takes the password. |
| `Failed` | This volume could not be mounted. The others are not affected. |

A locked volume has a `hint` and, where it is known, the name of its `cipher`. `unlock` mounts it. It is slow on purpose, because the key derivation is slow, and it keeps no copy of the password. A wrong password is [`Error::WrongPassword`](crate::error::Error::WrongPassword). When no password can work, as with keys held by a machine's hardware, the error is `Unsupported`. Some formats also give out the decrypted bytes through `unlock_payload`, for content that is not one file system.

```rust,no_run
use std::sync::Arc;

use atlas_fs_core::error::{Error, Result};
use atlas_fs_core::fs::{ContainerVolume, FileSystem, VolumeState};

fn open(volume: ContainerVolume, password: &str) -> Result<Arc<dyn FileSystem>> {
    match volume.state {
        VolumeState::Ready(fs) => Ok(fs),
        VolumeState::Locked(locked) => locked.unlock(password),
        VolumeState::Failed(error) => Err(error),
        _ => Err(Error::unsupported("a volume state this program does not know")),
    }
}
```

`VolumeState` and `VolumeRole` are non-exhaustive, so keep a `_` arm.

### What mounting did with the journal

[`VolumeInfo::journal`](crate::fs::VolumeInfo) says what happened to the journal or log, as a [`JournalState`](crate::fs::JournalState): clean, replayed in memory (counted in transactions or in single changes), replayed in part, or not replayed with the reason. `NotReplayed` means the volume is shown as it is on disk and may be inconsistent.

`VolumeInfo::local_times` is set for formats that record local time with no zone. Show their dates as stored, without conversion.

### Health and the write verdict

[`FileSystem::health`](crate::fs::FileSystem::health) tells what mounting learned, without reading anything more. It returns [`HealthFlag`](crate::fs::HealthFlag)s and a [`WriteVerdict`](crate::fs::WriteVerdict).

| Flag | Meaning |
|---|---|
| `Dirty` | Not cleanly unmounted. |
| `Hibernated` | A system will resume from a saved state. |
| `UnreplayedJournal` | A journal or log holds changes that were not replayed. |
| `ErrorsRecorded` | The volume recorded errors. |
| `ReadOnlyFeature` | A feature that cannot be written safely is on. |
| `Unfinished` | A cut-off write the format repairs when mounted for writing. |
| `Unknown` | The format cannot tell. |

The verdict is `Allowed`, `AllowedAfterReplay`, `Refused` with a flag, or `Unknown`. The default is `Unknown`. Never treat `Unknown` as writable.

A volume in a state that forbids writing is refused with [`Error::ReadOnly`](crate::error::Error::ReadOnly): the user can fix it. A feature the writer does not have is [`Error::Unsupported`](crate::error::Error::Unsupported).

### Identity

`volume_uuid` is the volume's own number as a [`VolumeUuid`](crate::fs::VolumeUuid): a UUID, or a 32 or 64-bit serial. It prints in the form people know. Volumes cloned from one image share it. `identity` is for a saved index: an `id` that stays for the life of the volume and a `change` value that moves whenever its content may have.

## Writing

A volume mounted for writing answers [`FileSystem::writer`](crate::fs::FileSystem::writer) with a [`FileSystemWrite`](crate::fs::FileSystemWrite). Its methods block, take `&self` and may be called from any thread. The implementation serialises them.

This crate defines the contract. It does not write any format itself. What a format crate writes, and how well that is known, is in that crate's documents.

### The operations

A writer must implement `write_support`, `create_dir`, `create_file`, `overwrite`, `rename`, `remove`, `check_name` and `close`. The rest have defaults that answer `Unsupported`:

| Group | Methods |
|---|---|
| Creation with more facts | `create_file_with`, `create_dir_as` |
| Named streams and extended attributes | `write_xattr`, `remove_xattr` |
| Hard links | `link`, `remove_name`, `rename_name` |
| Symbolic links and junctions | `create_link` |
| Metadata | `set_times`, `set_attributes`, `set_security`, `set_mode`, `set_owner` |
| Clones | `clone_file` |
| Checking | `check` |

Ask [`write_support`](crate::fs::FileSystemWrite::write_support) before offering an operation. It gives, for one node, [`Allowed::Yes`](crate::fs::Allowed) or a reason in words for each kind of operation.

- `remove` takes a file or an empty folder. A recursive delete is the caller's walk.
- `create_file` and `overwrite` call `progress` with the bytes done. Return `Break` to cancel. A cancelled new file is removed again, and the call returns `Cancelled`.
- [`NewTimes`](crate::fs::NewTimes) with `None` means now. [`SetTimes`](crate::fs::SetTimes) with `None` leaves a date as it is.
- [`FileAttributes`](crate::fs::FileAttributes) holds the Windows attribute bits. Formats with other flags map what they have.

### Copying a file with its facts

[`create_file_with`](crate::fs::FileSystemWrite::create_file_with) takes a [`NewFile`](crate::fs::NewFile): length, dates, attributes, holes, compression, and POSIX mode and owner.

With holes, the data reader yields only the bytes outside them, in order. Passing the whole file would shift everything after the first hole.

A writer with its own version may keep holes or compress. The default refuses both before it writes anything. It then creates the file, sets owner, mode and attributes, and ignores the ones the format cannot store.

### Batches and closing

[`batch`](crate::fs::FileSystemWrite::batch) lets a format commit many creations together. The default commits each on its own. No writer promises that all of a batch happens or none of it. Look at the volume to know what reached it.

Always call `close`. It writes everything out and marks the volume cleanly unmounted.

### Reading back what was written

The [`verify`](crate::verify) module checks a new file against its source without reading the source twice. [`Tee`](crate::verify::Tee) fingerprints the bytes as they stream into the writer. [`read_back`](crate::verify::read_back) reads the file from the volume after the commit. A difference is [`Error::VerifyFailed`](crate::error::Error::VerifyFailed), which names the file and leaves it in place.

```rust,no_run
use std::ops::ControlFlow;

use atlas_fs_core::error::{Error, Result};
use atlas_fs_core::fs::{Allowed, FileSystem, NewTimes};
use atlas_fs_core::verify::{Fingerprinter, Tee, read_back};

fn add_file(fs: &dyn FileSystem, name: &str, mut data: &[u8]) -> Result<()> {
    let writer = fs.writer().ok_or_else(|| Error::ReadOnly {
        reason: "the volume is not mounted writable".into(),
    })?;
    let folder = fs.root();
    if let Allowed::No(reason) = writer.write_support(folder).create {
        return Err(Error::ReadOnly { reason });
    }
    writer.check_name(folder, name)?;

    let len = data.len() as u64;
    let mut prints = Fingerprinter::new();
    let node = writer.create_file(
        folder,
        name,
        &mut Tee::new(&mut data, &mut prints),
        len,
        &NewTimes::default(),
        &mut |_| ControlFlow::Continue(()),
    )?;
    prints.finish().check(&read_back(fs, node, name)?, name)?;
    writer.close()
}
```

[`VerifyPolicy`](crate::verify::VerifyPolicy) says when to do this: `Auto` for writers not proven on real devices, `Always` for every writer. The fingerprint is a 64-bit hash and the length. It catches a faulty writer or device, not an attacker.

### Repair inside a write

The [`repair`](crate::repair) module is the rule for small faults a writer may fix by itself, such as a stale free count. The caller provides a [`RepairJournal`](crate::repair::RepairJournal).

1. Without a journal, nothing is repaired.
2. Nothing is repaired before the caller's first change.
3. A damaged volume is refused and never repaired.
4. The journal saves the old bytes first. If that fails, the repair is skipped.
5. The journal gets one line that says what was done, or why not.

Which faults a writer fixes is written in that writer's crate.

### Checking

[`check`](crate::fs::FileSystemWrite::check) runs the format's own consistency check and returns a [`CheckReport`](crate::fs::CheckReport). Each problem is `Damage`, or a `Leftover`: something a cut-off write may leave that replay or a checker puts right without loss. `is_clean` means nothing was found. `is_crash_safe` means nothing found is damage. A report keeps at most 100 problems, and damage is never crowded out by leftovers.

## Capabilities

Each format crate describes itself with a `const` [`Capabilities`](crate::capability::Capabilities) record. A program can ask it what is possible before it opens anything, and the README tables are generated from it.

A record has a read side and a write side. Each is a list of [`Cell`](crate::capability::Cell)s: one [`Feature`](crate::capability::Feature), how well it is known, the proof and a note.

| Level | Meaning |
|---|---|
| `NotApplicable` | The format has no such thing. Not a gap. |
| `NotSupported` | The format has it and the crate does not do it. |
| `Partial` | Some of it. The note says which part. |
| `Implemented` | The code is there. No test or checker proves it. |
| `GeneratedImages` | Proven on images made by this project's tools or tests. |
| `RealImages` | Proven on images another system made, or accepted by its checker. |
| `RealDevices` | Proven on real devices. |

The record also lists limits in sentences, and may carry a [`NameRule`](crate::capability::NameRule): the longest name, its unit, the encoding and what is refused.

```rust,no_run
use atlas_fs_core::capability::{self, Capabilities, Cell, Feature, Kind, Level};

const READ: &[Cell] = &[
    Cell::new(Feature::Browse, Level::GeneratedImages).proof("test:lists_the_root"),
    Cell::new(Feature::Journal, Level::Partial).note("clean journals only"),
];
const DEMO: Capabilities = Capabilities::new("demo", "Demo FS", Kind::Filesystem, READ, &[])
    .limits(&["Volumes over 2 TiB are refused."]);

fn main() {
    assert!(capability::validate(&DEMO).is_empty());
    assert!(DEMO.can_read() && !DEMO.can_write());
    println!("{}", capability::render_table(&DEMO));
}
```

[`validate`](crate::capability::validate) refuses an unsound record. A level of `GeneratedImages` or higher needs a proof, `Partial` needs a note, a feature is listed once per side, and a writer must also read. A proof starts with `test:`, `release:` or `doc:`.

In a crate's own test, [`sync_block`](crate::capability::sync_block) fails when the table in a file no longer matches the record. Run it with [`UPDATE_VARIABLE`](crate::capability::UPDATE_VARIABLE) set to rewrite the table. [`render_matrix`](crate::capability::render_matrix) and [`sync_file`](crate::capability::sync_file) do the same for one page about many formats.

## Testing a writer

Two features hold the tests a writer built on these traits should pass. Turn them on for tests only.

| Feature | Module | Adds |
|---|---|---|
| `testkit` | `testkit` | power cuts, standard operations, images for outside checkers (uses `sha2`) |
| `model` | `testkit::model` | random sequences of writes against a model; includes `testkit` (uses `proptest`) |

### Power cuts

`testkit::CutDevice` passes a number of writes on and then behaves as a `CutMode` says.

| Mode | After the cut |
|---|---|
| `Fail` | Writes and flushes fail. |
| `DropSilently` | Writes seem to succeed and never reach the medium. The writer still reads them back. |
| `TearSector` | As above, but the first lost write reaches the medium as its first half, in whole sectors. |

`testkit::run_crash_cuts` runs an operation once to count its writes. Then it runs it again on fresh images, cut at up to 64 points, and gives each resulting image to your check. A writer that panics counts as a failed cut.

```rust
# #[cfg(feature = "testkit")]
# mod example {
use std::sync::Arc;

use atlas_fs_core::error::Result;
use atlas_fs_core::io::block::BlockTarget;
use atlas_fs_core::testkit::{CutMode, run_crash_cuts};

/// A "writer" that must never leave the second sector without the first.
fn two_writes(target: Arc<dyn BlockTarget>) -> Result<()> {
    target.write_at(0, &[1; 512])?;
    target.flush()?;
    target.write_at(512, &[1; 512])
}

pub fn crash_cuts() -> Result<()> {
    let report = run_crash_cuts(
        CutMode::TearSector,
        &mut || vec![0; 4096],
        &mut two_writes,
        &mut |_after, image| {
            if image[512] == 1 && image[0] != 1 {
                return Err("the second write landed without the first".into());
            }
            Ok(())
        },
    )?;
    assert!(report.is_clean(), "{report}");
    Ok(())
}
# }
# fn main() {
# #[cfg(feature = "testkit")]
# example::crash_cuts().unwrap();
# }
```

### Standard operations

`testkit::ops::standard` gives the operations every writer is tried with: creating files of several sizes up to 64 MiB, creating a folder, growing and shrinking a file, renaming, moving, removing, and filling a folder with 10,000 files. Each says which tree of files it leaves. `ops::verify` reads a volume back and lists every difference. `ops::dump` writes the image with an `expect.json` of sizes and SHA-256 sums, for an outside checker.

### Random sequences

`testkit::model` makes a sequence of writes from a seed: create, resize, rename, move, remove, set attributes and dates, cancel a write, and remount. It compares the volume with a model of the tree after every step, then runs the writer's `check` and reads the volume with a fresh reader. A difference is shrunk to a few steps and printed with the command that repeats it.

A format implements `model::Format`: how to make, mount and read a volume, and how names and dates behave. Write those rules from the format's specification, not from the writer's code. A rule copied from the writer hides its mistake.

The environment sets a run: `ATLAS_MODEL_SEED`, `ATLAS_MODEL_CASES` and `ATLAS_MODEL_STEPS`. `ATLAS_MODEL_OUT` names a folder that keeps the volumes of the first `ATLAS_MODEL_SAMPLE` sequences (16) for an outside checker.

## Allocation bitmaps

The [`alloc`](crate::alloc) module finds and claims free space in an allocation bitmap, for writers whose format keeps one. A set bit is used. [`BitOrder`](crate::alloc::BitOrder) says whether bit 0 is the lowest bit of a byte or the highest.

The bitmap arrives in pieces through a [`BitStore`](crate::alloc::BitStore). A store may load a piece on first use and remember which pieces changed, so only those are written back. [`SliceStore`](crate::alloc::SliceStore) is the plain version over a byte slice.

```rust,no_run
use atlas_fs_core::alloc::{BitOrder, Bitmap, Request, SliceStore};

# fn main() -> atlas_fs_core::error::Result<()> {
let mut bytes = [0u8; 16];
let mut bitmap = Bitmap::new(SliceStore::new(&mut bytes), 128, BitOrder::Lsb)?;
bitmap.mark_used(0..3)?;
let runs = bitmap.allocate(&Request::new(10))?;
assert_eq!(runs, vec![3..13]);
assert_eq!(bitmap.count_clear(0..128)?, 115);
# Ok(())
# }
```

[`allocate`](crate::alloc::Bitmap::allocate) takes the first free run that is long enough, starting where the last one ended. When no single run is long enough, it takes the largest runs, up to the request's limit. A [`Request`](crate::alloc::Request) can also name a window, ranges to leave alone and the most runs allowed. When it cannot be met, nothing is claimed, and the error is [`Error::NoSpace`](crate::error::Error::NoSpace): "volume full" or "too fragmented".

Every bit number is checked. A claim of a used bit, or a release of a free one, is an error that leaves the bitmap as it was.
