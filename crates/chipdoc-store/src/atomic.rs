use crate::StoreError;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

struct TempDirGuard {
    path: PathBuf,
    armed: bool,
}

impl TempDirGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Validates and normalizes a device identifier so it can never traverse outside the store root.
pub fn sanitize_device_id(raw: &str) -> Result<String, StoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
    {
        return Err(StoreError::Validation(format!("invalid device_id '{raw}'")));
    }
    let slug: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if slug.is_empty() || slug.trim_matches('_').is_empty() {
        return Err(StoreError::Validation(format!(
            "device_id '{raw}' collapsed to empty slug"
        )));
    }
    Ok(slug)
}

/// Generates a unique temp file path in `parent_dir` for same-volume atomic rename.
pub fn unique_temp_path(parent_dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    parent_dir.join(format!(".{stem}.{}.{seq}.{ext}.tmp", std::process::id()))
}

/// Atomically writes `bytes` to `target` via same-directory temp file, `sync_all`, and rename.
pub fn atomic_write_file(target: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let parent = target.parent().ok_or_else(|| {
        StoreError::Validation(format!(
            "target path '{}' has no parent dir",
            target.display()
        ))
    })?;
    fs::create_dir_all(parent).map_err(|source| StoreError::Io {
        path: parent.display().to_string(),
        source,
    })?;

    let stem = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let tmp_path = unique_temp_path(parent, stem, "part");
    let mut guard = TempFileGuard::new(tmp_path.clone());

    let mut file = File::create(&tmp_path).map_err(|source| StoreError::Io {
        path: tmp_path.display().to_string(),
        source,
    })?;
    file.write_all(bytes).map_err(|source| StoreError::Io {
        path: tmp_path.display().to_string(),
        source,
    })?;
    file.sync_all().map_err(|source| StoreError::Io {
        path: tmp_path.display().to_string(),
        source,
    })?;
    drop(file);

    replace_file_atomic(&tmp_path, target)?;
    guard.disarm();
    Ok(())
}

/// Atomically replaces `target` with `tmp_path` on the same filesystem.
pub fn replace_file_atomic(tmp_path: &Path, target: &Path) -> Result<(), StoreError> {
    match fs::rename(tmp_path, target) {
        Ok(()) => Ok(()),
        Err(first_err) => {
            if cfg!(windows) && target.exists() {
                let backup = unique_temp_path(
                    target.parent().unwrap_or_else(|| Path::new(".")),
                    "bak",
                    "old",
                );
                let _ = fs::remove_file(&backup);
                fs::rename(target, &backup).map_err(|source| StoreError::Io {
                    path: target.display().to_string(),
                    source,
                })?;
                if let Err(err) = fs::rename(tmp_path, target) {
                    let _ = fs::rename(&backup, target);
                    return Err(StoreError::Io {
                        path: target.display().to_string(),
                        source: err,
                    });
                }
                let _ = fs::remove_file(&backup);
                Ok(())
            } else {
                Err(StoreError::Io {
                    path: target.display().to_string(),
                    source: first_err,
                })
            }
        }
    }
}

/// Atomically swaps a staged directory into `target_dir` with rollback on rename failure.
pub fn atomic_swap_dir(staging_dir: &Path, target_dir: &Path) -> Result<(), StoreError> {
    let parent = target_dir.parent().ok_or_else(|| {
        StoreError::Validation(format!(
            "target dir '{}' has no parent dir",
            target_dir.display()
        ))
    })?;
    fs::create_dir_all(parent).map_err(|source| StoreError::Io {
        path: parent.display().to_string(),
        source,
    })?;
    let mut stage_guard = TempDirGuard::new(staging_dir.to_path_buf());

    if !target_dir.exists() {
        fs::rename(staging_dir, target_dir).map_err(|source| StoreError::Io {
            path: target_dir.display().to_string(),
            source,
        })?;
        stage_guard.disarm();
        return Ok(());
    }

    let backup_dir = unique_temp_path(parent, "swap-backup", "dir");
    let _ = fs::remove_dir_all(&backup_dir);
    fs::rename(target_dir, &backup_dir).map_err(|source| StoreError::Io {
        path: target_dir.display().to_string(),
        source,
    })?;
    if let Err(err) = fs::rename(staging_dir, target_dir) {
        let _ = fs::rename(&backup_dir, target_dir);
        return Err(StoreError::Io {
            path: target_dir.display().to_string(),
            source: err,
        });
    }
    stage_guard.disarm();
    let _ = fs::remove_dir_all(&backup_dir);
    Ok(())
}
