# atlas-fs-core

[![crates.io](https://img.shields.io/crates/v/atlas-fs-core.svg)](https://crates.io/crates/atlas-fs-core) [![docs](https://img.shields.io/badge/docs-disk--atlas.julianloy.com-blue)](https://disk-atlas.julianloy.com/docs) [![CI](https://github.com/05Narwhal/atlas-fs-core/actions/workflows/ci.yml/badge.svg)](https://github.com/05Narwhal/atlas-fs-core/actions/workflows/ci.yml) ![License](https://img.shields.io/crates/l/atlas-fs-core.svg)

**The shared traits and types behind every `atlas-*` filesystem and disk image crate.**

`atlas-fs-core` is the small foundation the other crates stand on. It defines how bytes are read from and written to a device or an image, what a filesystem looks like to a caller (reading, and writing where a crate has a writer), and one error type that every crate returns. A format crate such as `atlas-hfsplus` implements `FileSystem` on top of a `BlockSource`; an application written against these traits can open any of them the same way.

## What it provides

- **`io::block::BlockSource`**: positional, thread-safe reads over a device, an image file, memory or a slice of any of them. `FileSource`, `MemSource` and `Slice` implement it; so do the disk image and encryption crates, which present a decoded disk as a `BlockSource`.
- **`io::block::BlockTarget`**: a source that can also be written, with a durable `flush`. `FileTarget`, `MemTarget` and `WritableSlice` implement it.
- **`fs::FileSystem`**: a tree of nodes named by `NodeId`. It offers `lookup`, `read_dir` (a `DirStream` that fills `DirBatch`es, so a large folder never needs one huge allocation), `metadata`, and `open` (a `BlockSource` over a file's bytes). Extents, extended attributes, snapshots and a whole-volume scan are optional capabilities.
- **`fs::FileSystemWrite`**: the write side of a volume mounted writable: create, overwrite, rename, remove, and where a format has them links, attributes, named streams and clones. `verify` reads a written file back; `repair` is the rule for small repairs inside a write.
- **`alloc`**: a run allocator over an allocation bitmap, for writers.
- **Container types**: `ContainerVolume`, `VolumeRole`, `VolumeState` and `LockedVolume` describe containers that hold several volumes (APFS) or volumes that need unlocking (LUKS, BitLocker).
- **`error::Error`**: the one error type every crate returns. Corrupt input is reported as an error with a location and a kind, never as a panic.

## Quick start

```rust
use atlas_fs_core::io::block::{BlockSource, MemSource};

let source = MemSource::new(vec![0u8, 1, 2, 3, 4, 5, 6, 7]);
assert_eq!(source.len(), 8);
let mut buf = [0u8; 4];
source.read_at(2, &mut buf).unwrap();
assert_eq!(buf, [2, 3, 4, 5]);
assert!(source.read_at(6, &mut buf).is_err());
```

`MemSource` is also what the other crates' test suites build their synthetic volumes on.

## Writing a reader

1. Take an `Arc<dyn BlockSource>` in your `mount` function.
2. Validate every length, offset and count you read from it, and return `Error` on damage.
3. Implement `FileSystem` for your volume type, giving each file a stable `NodeId`.

The other `atlas-*` crates follow exactly this shape, so they make good examples.

## Describing a crate

`capability::Capabilities` is the `const` each format crate exports: the features it reads and writes, each with how well it is known (not applicable, not supported, partial, implemented, generated images, real images, real devices) and where the proof is. `capability::validate` checks a description, `render_table` makes the table for a README, and `sync_block` is the test that fails when the README has not followed the code.

## Testing a writer

The `testkit` feature (for dev-dependencies) holds what a writer built on these traits is tried with: `testkit::CutDevice`, a target that loses power after a number of writes (failing, dropping silently or tearing a write); `testkit::run_crash_cuts`, which cuts one operation at up to 64 points and hands each image to your check; and `testkit::ops`, the standard operations with the files they must leave, a read-back (`verify`) and an `expect.json` for an outside checker.

The `model` feature adds `testkit::model`: random sequences of writes (make, resize, rename, move, remove, attributes, dates, cancel, remount) run on a writer and on a model of the tree from a saved seed, compared after each step, with the writer's `check` and a fresh reader at the end. A difference is shrunk to a few steps and printed with the command that repeats it. A format implements `model::Format` from its specification.

## Repair inside a write

`repair` is the contract for the small faults a writer may fix on its own (lost clusters, a stale free count): the caller provides a `RepairJournal` that keeps the old bytes before anything changes, and without one nothing is repaired.

## Dependencies

`thiserror`, `sha2` with the `testkit` feature and `proptest` with the `model` feature. No `unsafe`.

## Safety and robustness

- **No `unsafe`.** The crate is `#![forbid(unsafe_code)]`.
- **On-disk bytes are hostile.** Every length, offset and count read from a disk is validated before use. Damage is returned as an error, never a panic, an unchecked index or an unbounded loop.
- **Lints enforce it.** Clippy's `indexing_slicing`, `arithmetic_side_effects`, `unwrap_used`, `expect_used` and `panic` lints are on for the library code.
- **Writes are explicit.** The readers' traits never write. Writing happens only through a `BlockTarget` the caller opens and hands to a writer.

## Install

```toml
[dependencies]
atlas-fs-core = "26.2.0-a"
```

Versions follow `26.MAJOR.MINOR-STAGE`: the year, the major and minor version, and a stage letter (`a` alpha, `b` beta, `s` stable). Cargo treats a stage suffix as a pre-release, so name the version exactly as above.

Minimum supported Rust version: 1.88 (edition 2024).

## Documentation

Guides and reference live at [disk-atlas.julianloy.com/docs](https://disk-atlas.julianloy.com/docs).

## Licence

Licensed under either of Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE)) or MIT license
([LICENSE-MIT](LICENSE-MIT)) at your option.

<!-- atlas-family -->
## The atlas family

`atlas-fs-core` is one of the `atlas-*` crates: read-only, safe-Rust readers for disk formats, built for [Disk Atlas](https://github.com/05Narwhal/DiskAtlas), a fast cross-platform file explorer that reads disks the host OS cannot. They share the traits in [`atlas-fs-core`](https://github.com/05Narwhal/atlas-fs-core).

| Crate | What it reads |
|---|---|
| [`atlas-fs-core`](https://github.com/05Narwhal/atlas-fs-core) | Core traits and types for reading filesystems and disk images: BlockSource, FileSystem, DirStream and one error type |
| [`atlas-partition`](https://github.com/05Narwhal/atlas-partition) | Read GPT, MBR and Apple Partition Map partition tables, with damage reported instead of hidden |
| [`atlas-fat`](https://github.com/05Narwhal/atlas-fat) | Read FAT12, FAT16 and FAT32 volumes: boot sector, cluster chains, 8.3 and long names |
| [`atlas-exfat`](https://github.com/05Narwhal/atlas-exfat) | Read exFAT volumes: boot sector, allocation bitmap, entry sets, contiguous and chained files |
| [`atlas-ntfs`](https://github.com/05Narwhal/atlas-ntfs) | Read NTFS volumes: MFT records, attribute lists, $I30 indexes, LZNT1 compression, alternate data streams and reparse points |
| [`atlas-hfsplus`](https://github.com/05Narwhal/atlas-hfsplus) | Read HFS+ and HFSX volumes: catalog and extents B-trees, hard links, decmpfs compression, extended attributes and journal replay |
| [`atlas-hfs`](https://github.com/05Narwhal/atlas-hfs) | Read classic HFS (Mac OS Standard) volumes: master directory block, catalog and extents B-trees, forks, Mac text encodings |
| [`atlas-apfs`](https://github.com/05Narwhal/atlas-apfs) | Read APFS containers: checkpoints, object maps, volumes, snapshots, sealed volumes, extended attributes and decmpfs compression |
| [`atlas-btrfs`](https://github.com/05Narwhal/atlas-btrfs) | Read Btrfs volumes: chunk map, subvolumes, inline, regular and sparse extents, zlib, LZO and zstd compression, crc32c checksums |
| [`atlas-xfs`](https://github.com/05Narwhal/atlas-xfs) | Read XFS volumes, versions 4 and 5: shortform, block, leaf and node directories, extent and B-tree data forks |
| [`atlas-iso9660`](https://github.com/05Narwhal/atlas-iso9660) | Read ISO 9660 (ECMA-119) discs with Joliet and Rock Ridge extensions |
| [`atlas-udf`](https://github.com/05Narwhal/atlas-udf) | Read UDF (ECMA-167, OSTA UDF 1.02 to 2.60) discs and images: metadata partitions, extended entries, sparse files |
| [`atlas-dmg`](https://github.com/05Narwhal/atlas-dmg) | Read Apple disk images (UDIF .dmg): zlib, bzip2, LZFSE, LZMA and ADC chunks, plus a bounded property list parser |
| [`atlas-sparsebundle`](https://github.com/05Narwhal/atlas-sparsebundle) | Read Apple sparse bundle and sparse image disk images |
| [`atlas-dc42`](https://github.com/05Narwhal/atlas-dc42) | Read DiskCopy 4.2 floppy disk images |
| [`atlas-vhd`](https://github.com/05Narwhal/atlas-vhd) | Read Microsoft VHD and VHDX virtual disks: fixed, dynamic and differencing images |
| [`atlas-vmdk`](https://github.com/05Narwhal/atlas-vmdk) | Read VMware VMDK virtual disks: monolithic sparse, stream-optimized and descriptor-based images |
| [`atlas-vdi`](https://github.com/05Narwhal/atlas-vdi) | Read VirtualBox VDI virtual disks: dynamic and fixed images |
| [`atlas-luks`](https://github.com/05Narwhal/atlas-luks) | Read LUKS1 and LUKS2 encrypted volumes: keyslot unlock with PBKDF2 or Argon2, AES-XTS and AES-CBC sector decryption |
| [`atlas-bitlocker`](https://github.com/05Narwhal/atlas-bitlocker) | Read BitLocker encrypted volumes: FVE metadata, password and recovery-password unlock, AES-XTS and AES-CBC sector decryption |

Made by Julian A. Loy · [julianloy.com](https://julianloy.com) · [Documentation](https://disk-atlas.julianloy.com/docs)
