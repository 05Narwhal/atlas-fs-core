// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Verify after write (Y5 A2): the write contract's read-back check.
//!
//! A writer that is not proven on real devices is not trusted to have written what it was
//! given. The caller wraps the source it hands to [`FileSystemWrite::create_file`] in a
//! [`Tee`], which fingerprints the bytes as they stream by (the source is read once, nothing
//! is staged), then, **after the volume committed**, reads the node back with [`read_back`]
//! and compares the two [`Fingerprint`]s with [`Fingerprint::check`]. A difference is
//! [`Error::VerifyFailed`]: the job stops, names the file, and leaves the file where it is.
//!
//! [`VerifyPolicy`] says when the check runs: [`VerifyPolicy::Auto`] for every writer whose
//! write cells are not proven on real devices, [`VerifyPolicy::Always`] for every writer.
//!
//! The fingerprint is 64 bits from the standard library's SipHash and the byte count. It
//! detects what a faulty writer or device does (a wrong block, a short write, a stale
//! extent), not an adversary.
//!
//! [`FileSystemWrite::create_file`]: crate::fs::FileSystemWrite::create_file

use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;
use std::io::Read;

use crate::error::{Error, Result};
use crate::fs::{FileSystem, NodeId, Stream};

/// When a write is read back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VerifyPolicy {
    /// Every writer that is not proven on real devices (today every one but NTFS on Windows).
    #[default]
    Auto,
    /// Every writer, proven or not (the setting that forces it everywhere).
    Always,
}

impl VerifyPolicy {
    /// True when a write to a volume whose writer has `proven_on_real_devices` is read back.
    pub const fn required(self, proven_on_real_devices: bool) -> bool {
        match self {
            Self::Always => true,
            Self::Auto => !proven_on_real_devices,
        }
    }
}

/// The length and a 64-bit hash of a stream of bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fingerprint {
    /// Bytes seen.
    pub len: u64,
    /// Hash of them.
    pub hash: u64,
}

impl Fingerprint {
    /// Fails with [`Error::VerifyFailed`] naming `name` unless `read` is this fingerprint.
    pub fn check(&self, read: &Self, name: &str) -> Result<()> {
        if self.len != read.len {
            return Err(Error::VerifyFailed {
                name: name.to_owned(),
                reason: format!("{} bytes were written, {} read back", self.len, read.len).into(),
            });
        }
        if self.hash != read.hash {
            return Err(Error::VerifyFailed {
                name: name.to_owned(),
                reason: "the bytes read back differ from the bytes written".into(),
            });
        }
        Ok(())
    }
}

/// Builds a [`Fingerprint`] from the bytes given to [`Fingerprinter::update`].
#[derive(Default)]
pub struct Fingerprinter {
    hasher: DefaultHasher,
    len: u64,
}

impl Fingerprinter {
    /// A fingerprinter that has seen nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `bytes`.
    pub fn update(&mut self, bytes: &[u8]) {
        self.hasher.write(bytes);
        self.len = self
            .len
            .saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
    }

    /// The fingerprint of everything added.
    pub fn finish(&self) -> Fingerprint {
        Fingerprint {
            len: self.len,
            hash: self.hasher.finish(),
        }
    }
}

/// A reader that fingerprints what passes through it.
pub struct Tee<'a, R: Read + ?Sized> {
    inner: &'a mut R,
    prints: &'a mut Fingerprinter,
}

impl<'a, R: Read + ?Sized> Tee<'a, R> {
    /// Wraps `inner`; every byte read is added to `prints`.
    pub fn new(inner: &'a mut R, prints: &'a mut Fingerprinter) -> Self {
        Self { inner, prints }
    }
}

impl<R: Read + ?Sized> Read for Tee<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if let Some(read) = buf.get(..n) {
            self.prints.update(read);
        }
        Ok(n)
    }
}

/// Bytes read back at a time.
const CHUNK: usize = 1 << 20;

/// Reads the data stream of `node` in full and fingerprints it. `name` is for the error.
pub fn read_back(fs: &dyn FileSystem, node: NodeId, name: &str) -> Result<Fingerprint> {
    let source = fs
        .open(node, Stream::Data)
        .map_err(|e| Error::VerifyFailed {
            name: name.to_owned(),
            reason: format!("could not be opened to read back: {e}").into(),
        })?;
    let total = source.len();
    let mut prints = Fingerprinter::new();
    let mut buf = vec![0u8; usize::try_from(total.min(CHUNK as u64)).unwrap_or(CHUNK)];
    let mut at = 0u64;
    while at < total {
        let want =
            usize::try_from(total.saturating_sub(at)).map_or(buf.len(), |n| n.min(buf.len()));
        let Some(slice) = buf.get_mut(..want) else {
            break;
        };
        source
            .read_bulk(at, slice)
            .map_err(|e| Error::VerifyFailed {
                name: name.to_owned(),
                reason: format!("read back failed at byte {at}: {e}").into(),
            })?;
        prints.update(slice);
        at = at.saturating_add(u64::try_from(want).unwrap_or(0));
    }
    Ok(prints.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tee_fingerprints_what_it_passes_and_check_names_the_file() {
        let body: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let mut prints = Fingerprinter::new();
        let mut copy = Vec::new();
        Tee::new(&mut &body[..], &mut prints)
            .read_to_end(&mut copy)
            .unwrap();
        assert_eq!(copy, body);
        let written = prints.finish();
        assert_eq!(written.len, 100_000);

        let mut again = Fingerprinter::new();
        again.update(&body[..40_000]);
        again.update(&body[40_000..]);
        written.check(&again.finish(), "a.bin").unwrap();

        // One flipped byte, and a short file, are both refused with the name.
        let mut bad = body.clone();
        bad[77_777] ^= 1;
        let mut flipped = Fingerprinter::new();
        flipped.update(&bad);
        let e = written.check(&flipped.finish(), "a.bin").unwrap_err();
        assert!(
            matches!(&e, Error::VerifyFailed { name, .. } if name == "a.bin"),
            "{e}"
        );
        let mut short = Fingerprinter::new();
        short.update(&body[..99_999]);
        assert!(written.check(&short.finish(), "a.bin").is_err());
    }

    #[test]
    fn policy_is_on_unless_proven_and_always_forces_it() {
        assert!(VerifyPolicy::Auto.required(false));
        assert!(!VerifyPolicy::Auto.required(true));
        assert!(VerifyPolicy::Always.required(true));
    }
}
