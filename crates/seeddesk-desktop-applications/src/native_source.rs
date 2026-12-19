//! Worker-only native preparation from an exact broker receipt; shape/hash checks never
//! authenticate callers or inputs—recheck registry, recipe, custody, live image, and expiry at
//! adoption/use.
//! Retaining File prevents inode reuse (not writes to the image), and no preparation path grants
//! relaunch authority.

use anyhow::{ensure, Result};
use seeddesk_core::{
    desktop_protocol::{
        validate_application_spec, validate_executable_expiry, validate_prepared_executables,
        ApplicationSource, ApplicationSpec, ExecutableLeaseRef, ExecutableRequestId,
        ExecutableSourceIdentity, PreparedExecutable, PreparedExecutableState,
        MAX_PREPARED_EXECUTABLE_BYTES,
    },
    launch_image::{fingerprint_trusted_file, ImageFingerprint},
};
use serde::Serialize;
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};

const MAX_SPEC_BYTES: usize = 256 * 1024;

pub struct PreparedRegisteredImage {
    _file: File,
    image: ImageFingerprint,
}

impl PreparedRegisteredImage {
    pub fn image(&self) -> &ImageFingerprint {
        &self.image
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn file(&self) -> &File {
        &self._file
    }
}

/// On an existing IO worker, pin and fingerprint the exact prepared native
/// image. All time and expected identities come from the parent's pending work,
/// never from the receipt's own assertions. Parent retains the broker lease.
pub fn prepare_registered_image(
    spec: &ApplicationSpec,
    receipt: &PreparedExecutable,
    expected_request: ExecutableRequestId,
    expected_lease: &ExecutableLeaseRef,
    now_monotonic_micros: u64,
) -> Result<PreparedRegisteredImage> {
    bounded_json(spec, MAX_SPEC_BYTES)?;
    bounded_json(receipt, MAX_PREPARED_EXECUTABLE_BYTES)?;
    validate_application_spec(spec)
        .map_err(|_| anyhow::anyhow!("invalid registered source specification"))?;
    validate_prepared_executables(std::slice::from_ref(receipt))
        .map_err(|_| anyhow::anyhow!("invalid registered source receipt"))?;
    validate_executable_expiry(receipt.expires_monotonic_micros, now_monotonic_micros)
        .map_err(|_| anyhow::anyhow!("registered source receipt deadline refused"))?;
    ensure!(
        matches!(&spec.source, ApplicationSource::Bundled { .. }),
        "registered source must use a bundled native image"
    );
    ensure!(
        receipt.application_id == spec.id
            && receipt.request == expected_request
            && &receipt.reference == expected_lease,
        "registered source receipt identity differs"
    );
    let PreparedExecutableState::Prepared { path } = &receipt.result else {
        anyhow::bail!("registered source receipt is not prepared");
    };
    // The exact authenticated broker receipt and parent image custody, not a
    // caller path or this helper, establish trust for fingerprint_trusted_file.
    let inspect_path = || -> Result<()> {
        let metadata = fs::symlink_metadata(path)
            .map_err(|_| anyhow::anyhow!("registered source path inspection failed"))?;
        match_source(&metadata, &receipt.source)
    };
    inspect_path()?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| anyhow::anyhow!("registered source image open failed"))?;
    let inspect_file = || -> Result<()> {
        let metadata = file
            .metadata()
            .map_err(|_| anyhow::anyhow!("registered source file inspection failed"))?;
        match_source(&metadata, &receipt.source)
    };
    inspect_file()?;
    // Shared implementation owns native ELF shape, the 128 MiB limit, bounded
    // 64 KiB reads, SHA256 byte revision and pre/post metadata consistency.
    let image = fingerprint_trusted_file(&file)
        .map_err(|_| anyhow::anyhow!("registered source native image fingerprint refused"))?;
    inspect_file()?;
    inspect_path()?;
    ensure!(
        image.device == receipt.source.device && image.inode == receipt.source.inode,
        "registered source image identity differs"
    );
    Ok(PreparedRegisteredImage { _file: file, image })
}

fn match_source(metadata: &Metadata, source: &ExecutableSourceIdentity) -> Result<()> {
    ensure!(
        metadata.is_file()
            && metadata.mode() & 0o111 != 0
            && metadata.dev() == source.device
            && metadata.ino() == source.inode,
        "registered source file differs from receipt"
    );
    Ok(())
}

pub struct BoundedBytes {
    pub bytes: Vec<u8>,
    limit: usize,
}

impl BoundedBytes {
    pub fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
        }
    }
}

impl Write for BoundedBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self
            .bytes
            .len()
            .checked_add(bytes.len())
            .is_none_or(|size| size > self.limit)
        {
            return Err(io::Error::other("registered source recipe is too large"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn bounded_json(value: &impl Serialize, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = BoundedBytes::new(limit);
    serde_json::to_writer(&mut bytes, value)
        .map_err(|_| anyhow::anyhow!("registered source input is invalid or too large"))?;
    Ok(bytes.bytes)
}
