// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Image files read through positional reads.
//!
//! [`FileSource`] opens a host file read-only and reads it with `pread` on
//! Unix and `ReadFile` with an offset on Windows. There is no shared cursor,
//! so any number of threads may read at once. The file is never memory
//! mapped: a truncated or removed file must turn into an error, not a crash.
//!
//! [`FileTarget`] is the writable twin: the same positional I/O, opened
//! read and write, never created, never truncated and never grown.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{Error, IoContext, Result};
use crate::io::block::{BlockSource, BlockTarget, check_range};

/// A host file, such as a raw disk image, as a [`BlockSource`].
///
/// The size is taken once at open, as the trait requires. If the file
/// shrinks afterwards, reads past its new end fail with an I/O error.
pub struct FileSource {
    file: File,
    path: PathBuf,
    len: u64,
}

impl FileSource {
    /// Opens `path` read-only.
    ///
    /// Fails with an I/O error in the "opening" context when the path does
    /// not exist, cannot be read, or is a directory.
    pub fn open(path: &Path) -> Result<Self> {
        let context = || IoContext::Path {
            op: "opening",
            path: path.to_path_buf(),
        };
        let is_dir_error = || io::Error::from(io::ErrorKind::IsADirectory);
        let file = File::open(path).map_err(|e| {
            // Windows refuses to open a directory as a file with "access
            // denied"; say what is actually wrong.
            let e = if path.is_dir() { is_dir_error() } else { e };
            Error::io(context(), e)
        })?;
        let meta = file.metadata().map_err(|e| Error::io(context(), e))?;
        if meta.is_dir() {
            return Err(Error::io(context(), is_dir_error()));
        }
        Ok(Self {
            file,
            path: path.to_path_buf(),
            len: meta.len(),
        })
    }

    /// The path the file was opened from.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl BlockSource for FileSource {
    fn len(&self) -> u64 {
        self.len
    }

    fn sector_size(&self) -> u32 {
        512
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        check_range(offset, buf.len(), self.len)?;
        if buf.is_empty() {
            return Ok(());
        }
        let len = u64::try_from(buf.len()).unwrap_or(u64::MAX);
        read_exact_at(&self.file, buf, offset)
            .map_err(|e| Error::io(IoContext::Read { offset, len }, e))
    }
}

/// Fills `buf` from `offset`, or fails. A file that ends early fails with
/// `UnexpectedEof`.
#[cfg(unix)]
fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.read_exact_at(buf, offset)
}

/// Fills `buf` from `offset`, or fails. A file that ends early fails with
/// `UnexpectedEof`.
///
/// `seek_read` also moves the handle's cursor; nothing here uses the cursor.
#[cfg(windows)]
fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    // Every successful pass shortens `buf` by at least one byte; a 0-byte
    // read ends the loop with an error.
    while !buf.is_empty() {
        match file.seek_read(buf, offset) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "file ended before the read was filled",
                ));
            }
            Ok(n) => {
                let advanced = u64::try_from(n).ok();
                let rest = std::mem::take(&mut buf).get_mut(n..);
                match (rest, advanced.and_then(|a| offset.checked_add(a))) {
                    (Some(rest), Some(next)) => {
                        buf = rest;
                        offset = next;
                    }
                    _ => return Err(io::Error::other("read returned more bytes than asked")),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Positional reads are only implemented for Unix and Windows hosts.
#[cfg(not(any(unix, windows)))]
fn read_exact_at(_file: &File, _buf: &mut [u8], _offset: u64) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// A host file, such as a raw disk image, as a [`BlockTarget`].
///
/// Opened for reading and writing; it is not created and not truncated, and
/// its length is fixed at open: a write past the end fails with
/// [`Error::OutOfBounds`] and the file does not grow. On Windows the file is
/// opened with a share mode of read only, so no other handle can write it
/// (a second `FileTarget` on the same path fails to open) while readers such
/// as a [`FileSource`] still can.
pub struct FileTarget {
    file: File,
    path: PathBuf,
    len: AtomicU64,
}

impl FileTarget {
    /// Opens the existing file at `path` for reading and writing.
    ///
    /// Fails with an I/O error in the "opening" context when the path does
    /// not exist, cannot be written, is a directory, or (Windows) is already
    /// open for writing elsewhere.
    pub fn open(path: &Path) -> Result<Self> {
        let context = || IoContext::Path {
            op: "opening",
            path: path.to_path_buf(),
        };
        let is_dir_error = || io::Error::from(io::ErrorKind::IsADirectory);
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(false).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_SHARE_READ: others may read, nobody else may write or delete.
            options.share_mode(1);
        }
        let file = options.open(path).map_err(|e| {
            let e = if path.is_dir() { is_dir_error() } else { e };
            Error::io(context(), e)
        })?;
        let meta = file.metadata().map_err(|e| Error::io(context(), e))?;
        if meta.is_dir() {
            return Err(Error::io(context(), is_dir_error()));
        }
        Ok(Self {
            file,
            path: path.to_path_buf(),
            len: AtomicU64::new(meta.len()),
        })
    }

    /// The path the file was opened from.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl BlockSource for FileTarget {
    fn len(&self) -> u64 {
        self.len.load(Ordering::Acquire)
    }

    fn sector_size(&self) -> u32 {
        512
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        check_range(offset, buf.len(), self.len.load(Ordering::Acquire))?;
        if buf.is_empty() {
            return Ok(());
        }
        let len = u64::try_from(buf.len()).unwrap_or(u64::MAX);
        read_exact_at(&self.file, buf, offset)
            .map_err(|e| Error::io(IoContext::Read { offset, len }, e))
    }
}

impl BlockTarget for FileTarget {
    fn write_at(&self, offset: u64, buf: &[u8]) -> Result<()> {
        check_range(offset, buf.len(), self.len.load(Ordering::Acquire))?;
        if buf.is_empty() {
            return Ok(());
        }
        let len = u64::try_from(buf.len()).unwrap_or(u64::MAX);
        write_all_at(&self.file, buf, offset)
            .map_err(|e| Error::io(IoContext::Write { offset, len }, e))
    }

    fn set_len(&self, len: u64) -> Result<()> {
        self.file.set_len(len).map_err(|e| {
            Error::io(
                IoContext::Path {
                    op: "resizing",
                    path: self.path.clone(),
                },
                e,
            )
        })?;
        self.len.store(len, Ordering::Release);
        Ok(())
    }

    fn flush(&self) -> Result<()> {
        self.file.sync_data().map_err(|e| {
            Error::io(
                IoContext::Path {
                    op: "flushing",
                    path: self.path.clone(),
                },
                e,
            )
        })
    }
}

/// Writes all of `buf` at `offset`, or fails.
#[cfg(unix)]
fn write_all_at(file: &File, buf: &[u8], offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(buf, offset)
}

/// Writes all of `buf` at `offset`, or fails.
///
/// `seek_write` also moves the handle's cursor; nothing here uses the cursor.
#[cfg(windows)]
fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    // Every successful pass shortens `buf` by at least one byte; a 0-byte
    // write ends the loop with an error.
    while !buf.is_empty() {
        match file.seek_write(buf, offset) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "the file accepted no bytes",
                ));
            }
            Ok(n) => {
                let advanced = u64::try_from(n).ok();
                match (buf.get(n..), advanced.and_then(|a| offset.checked_add(a))) {
                    (Some(rest), Some(next)) => {
                        buf = rest;
                        offset = next;
                    }
                    _ => return Err(io::Error::other("write accepted more bytes than given")),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Positional writes are only implemented for Unix and Windows hosts.
#[cfg(not(any(unix, windows)))]
fn write_all_at(_file: &File, _buf: &[u8], _offset: u64) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_set_len_cuts_and_grows_the_file() {
        let tmp = temp_file(&pattern(10_000));
        let t = FileTarget::open(&tmp.0).unwrap();
        t.set_len(4_000).unwrap();
        assert_eq!(t.len(), 4_000);
        assert_eq!(std::fs::metadata(&tmp.0).unwrap().len(), 4_000);
        t.set_len(6_000).unwrap();
        t.write_at(5_990, &[7; 10]).unwrap();
        let mut buf = [1u8; 10];
        t.read_at(4_000, &mut buf).unwrap();
        assert_eq!(buf, [0; 10]);
        assert!(t.write_at(5_995, &[1; 10]).is_err());
    }

    #[test]
    fn target_write_read_back_and_never_grows() {
        let data = pattern(10_000);
        let tmp = temp_file(&data);
        let t = FileTarget::open(&tmp.0).unwrap();
        assert_eq!(t.len(), 10_000);
        assert_eq!(t.path(), tmp.0.as_path());
        t.write_at(100, &[1, 2, 3, 4]).unwrap();
        t.write_at(9_996, &[9, 9, 9, 9]).unwrap();
        t.write_at(10_000, &[]).unwrap();
        t.flush().unwrap();
        let mut buf = [0u8; 4];
        t.read_at(100, &mut buf).unwrap();
        assert_eq!(buf, [1, 2, 3, 4]);
        t.read_at(9_996, &mut buf).unwrap();
        assert_eq!(buf, [9, 9, 9, 9]);
        for (offset, len) in [
            (9_997u64, 4usize),
            (10_000, 1),
            (10_001, 0),
            (u64::MAX, 1),
            (u64::MAX - 1, 2),
        ] {
            let err = t.write_at(offset, &vec![0xEEu8; len]).unwrap_err();
            assert!(matches!(err, Error::OutOfBounds { .. }), "{err:?}");
        }
        drop(t);
        let on_disk = std::fs::read(&tmp.0).unwrap();
        assert_eq!(on_disk.len(), 10_000);
        assert_eq!(&on_disk[100..104], &[1, 2, 3, 4]);
        assert_eq!(&on_disk[9_996..], &[9, 9, 9, 9]);
        assert_eq!(&on_disk[..100], &data[..100]);
        assert_eq!(&on_disk[104..9_996], &data[104..9_996]);
    }

    #[test]
    fn target_does_not_create_or_open_directories() {
        let path = temp_path();
        let err = FileTarget::open(&path).err().unwrap();
        match err {
            Error::Io { source, .. } => assert_eq!(source.kind(), io::ErrorKind::NotFound),
            other => panic!("expected NotFound, got {other:?}"),
        }
        assert!(!path.exists());
        assert!(FileTarget::open(&std::env::temp_dir()).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn target_opened_twice_for_write_fails_on_windows() {
        let tmp = temp_file(&pattern(1000));
        let first = FileTarget::open(&tmp.0).unwrap();
        assert!(FileTarget::open(&tmp.0).is_err());
        // Readers are still allowed.
        let reader = FileSource::open(&tmp.0).unwrap();
        first.write_at(0, &[0x5A]).unwrap();
        let mut b = [0u8; 1];
        reader.read_at(0, &mut b).unwrap();
        assert_eq!(b, [0x5A]);
        drop(first);
        assert!(FileTarget::open(&tmp.0).is_ok());
    }

    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// A unique path under the system temp directory.
    fn temp_path() -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        std::env::temp_dir().join(format!(
            "disk-atlas-file-test-{}-{n}.bin",
            std::process::id()
        ))
    }

    /// Removes the file when dropped, so a failing assertion still cleans up.
    struct TempFile(PathBuf);

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn temp_file(bytes: &[u8]) -> TempFile {
        let path = temp_path();
        std::fs::write(&path, bytes).unwrap();
        TempFile(path)
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 7 + i / 251) as u8).collect()
    }

    #[test]
    fn reads_ranges_back() {
        let data = pattern(200_000);
        let tmp = temp_file(&data);
        let src = FileSource::open(&tmp.0).unwrap();
        assert_eq!(src.len(), data.len() as u64);
        assert_eq!(src.sector_size(), 512);
        assert_eq!(src.path(), tmp.0.as_path());
        for (offset, len) in [
            (0usize, 0usize),
            (0, 1),
            (0, 512),
            (511, 2),
            (65_535, 70_000),
            (199_999, 1),
            (200_000, 0),
            (0, 200_000),
            (12_345, 54_321),
        ] {
            let mut buf = vec![0u8; len];
            src.read_at(offset as u64, &mut buf).unwrap();
            assert!(buf == data[offset..offset + len], "{offset} {len}");
        }
        let mut buf = vec![0u8; 4096];
        src.read_bulk(1000, &mut buf).unwrap();
        assert!(buf == data[1000..5096]);
    }

    #[test]
    fn concurrent_reads() {
        let data = pattern(300_000);
        let tmp = temp_file(&data);
        let src = FileSource::open(&tmp.0).unwrap();
        std::thread::scope(|scope| {
            for t in 0..4usize {
                let (src, data) = (&src, &data);
                scope.spawn(move || {
                    for i in 0..50usize {
                        let offset = (t * 70_001 + i * 3_001) % 250_000;
                        let mut buf = vec![0u8; 4_000 + i];
                        src.read_at(offset as u64, &mut buf).unwrap();
                        assert!(buf == data[offset..offset + buf.len()]);
                    }
                });
            }
        });
    }

    #[test]
    fn out_of_bounds_fails() {
        let tmp = temp_file(&pattern(1000));
        let src = FileSource::open(&tmp.0).unwrap();
        for (offset, len) in [
            (1000u64, 1usize),
            (1001, 0),
            (999, 2),
            (0, 1001),
            (u64::MAX, 1),
        ] {
            let mut buf = vec![0xAAu8; len];
            let err = src.read_at(offset, &mut buf).unwrap_err();
            assert!(matches!(err, Error::OutOfBounds { .. }), "{err:?}");
            assert!(buf.iter().all(|&b| b == 0xAA));
        }
    }

    #[test]
    fn empty_file() {
        let tmp = temp_file(&[]);
        let src = FileSource::open(&tmp.0).unwrap();
        assert!(src.is_empty());
        src.read_at(0, &mut []).unwrap();
        assert!(src.read_at(0, &mut [0u8; 1]).is_err());
    }

    #[test]
    fn missing_path_fails() {
        let path = temp_path();
        let err = FileSource::open(&path).err().unwrap();
        match err {
            Error::Io {
                context: IoContext::Path { op, path: p },
                source,
            } => {
                assert_eq!(op, "opening");
                assert_eq!(p, path);
                assert_eq!(source.kind(), io::ErrorKind::NotFound);
            }
            other => panic!("expected Io opening error, got {other:?}"),
        }
    }

    #[test]
    fn directory_fails() {
        let dir = std::env::temp_dir();
        let err = FileSource::open(&dir).err().unwrap();
        match err {
            Error::Io {
                context: IoContext::Path { op, .. },
                source,
            } => {
                assert_eq!(op, "opening");
                assert_eq!(source.kind(), io::ErrorKind::IsADirectory);
            }
            other => panic!("expected Io opening error, got {other:?}"),
        }
    }

    #[test]
    fn shrunk_file_fails_instead_of_short_read() {
        let tmp = temp_file(&pattern(10_000));
        let src = FileSource::open(&tmp.0).unwrap();
        std::fs::write(&tmp.0, pattern(100)).unwrap();
        let mut buf = vec![0u8; 1000];
        let err = src.read_at(5000, &mut buf).unwrap_err();
        assert!(matches!(err, Error::Io { .. }), "{err:?}");
        let mut buf = vec![0u8; 1000];
        let err = src.read_at(0, &mut buf).unwrap_err();
        match err {
            Error::Io { context, source } => {
                assert_eq!(
                    context,
                    IoContext::Read {
                        offset: 0,
                        len: 1000
                    }
                );
                assert_eq!(source.kind(), io::ErrorKind::UnexpectedEof);
            }
            other => panic!("expected UnexpectedEof, got {other:?}"),
        }
    }
}
