use crate::StoreError;
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// Computes the full-file streaming BLAKE3 hex digest (64 lowercase hex chars) and byte length.
pub fn compute_blake3_file(path: &Path) -> Result<(String, u64), StoreError> {
    let mut file = File::open(path).map_err(|source| StoreError::Io {
        path: path.display().to_string(),
        source,
    })?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(|source| StoreError::Io {
            path: path.display().to_string(),
            source,
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    Ok((hasher.finalize().to_hex().to_string(), total))
}
