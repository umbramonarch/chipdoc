pub mod atomic;
pub mod bench;
pub mod fingerprint;
pub mod json_tsv_store;
pub mod query;
pub mod sqlite_store;

pub use atomic::{atomic_swap_dir, atomic_write_file, sanitize_device_id};
pub use bench::{
    run_storage_benchmark, BackendBenchmarkMetrics, LatencyStats, StorageBenchmarkReport,
};
pub use fingerprint::compute_blake3_file;
pub use json_tsv_store::JsonTsvStore;
pub use query::{
    DeviceSummary, ElectricalQueryResult, ErrataQueryResult, PinQueryResult, RegisterQueryResult,
    SearchHit, TableQueryResult,
};
pub use sqlite_store::SqliteStore;

use chipdoc_contracts::DeviceBundle;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Storage backend selection for `chipdoc` v2 prototype comparison and CLI queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StorageBackend {
    Sqlite,
    JsonTsv,
}

impl StorageBackend {
    /// Returns the CLI/wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::JsonTsv => "json-tsv",
        }
    }
}

/// Typed errors returned by `chipdoc-store`.
#[derive(Debug, Error)]
pub enum StoreError {
    /// IO failure during hashing, atomic staging, or directory operations.
    #[error("IO error on '{path}': {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    /// SQLite engine error.
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// JSON serialization or deserialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// Path validation or store integrity error.
    #[error("store validation error: {0}")]
    Validation(String),
    /// Requested device does not exist in the out-of-tree store.
    #[error("device '{0}' not found in store")]
    NotFound(String),
}

/// Resolves the out-of-tree store root directory without ever writing inside a git repo by default.
pub fn default_store_root() -> PathBuf {
    if let Ok(env_root) = std::env::var("CHIPDOC_STORE_DIR") {
        if !env_root.trim().is_empty() {
            return PathBuf::from(env_root);
        }
    }
    #[cfg(windows)]
    {
        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            if !local_app.trim().is_empty() {
                return PathBuf::from(local_app)
                    .join("chipdoc")
                    .join("store")
                    .join("v2");
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            if !home.trim().is_empty() {
                return PathBuf::from(home)
                    .join("Library")
                    .join("Caches")
                    .join("chipdoc")
                    .join("store")
                    .join("v2");
            }
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("chipdoc").join("store").join("v2");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home)
                .join(".cache")
                .join("chipdoc")
                .join("store")
                .join("v2");
        }
    }
    std::env::temp_dir().join("chipdoc-store-v2")
}

/// Shared trait implemented by both out-of-tree storage backends (`SqliteStore` and `JsonTsvStore`).
pub trait DeviceStore {
    /// Returns the backend discriminator.
    fn backend(&self) -> StorageBackend;
    /// Root path for this backend.
    fn root(&self) -> &Path;
    /// Atomically persists a `DeviceBundle`.
    fn put_bundle(&self, bundle: &DeviceBundle) -> Result<(), StoreError>;
    /// Loads a full `DeviceBundle` by device identifier.
    fn get_bundle(&self, device_id: &str) -> Result<DeviceBundle, StoreError>;
    /// Checks whether the stored device matches the exact ordered list of `(file_name, blake3_hex)` fingerprints.
    fn is_up_to_date(
        &self,
        device_id: &str,
        expected_hashes: &[(String, String)],
    ) -> Result<bool, StoreError>;
    /// Lists summary metadata for all indexed devices.
    fn list_devices(&self) -> Result<Vec<DeviceSummary>, StoreError>;
    /// Queries registers by name, alias, field name, peripheral.reg, hex offset/address, or `on_write` filter.
    fn query_registers(
        &self,
        device_filter: Option<&str>,
        query: &str,
        on_write_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<RegisterQueryResult>, StoreError>;
    /// Queries pin-mux rows by pin name, alternate-function signal, or peripheral name.
    fn query_pins(
        &self,
        device_filter: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<PinQueryResult>, StoreError>;
    /// Queries tables by caption, category, or column header.
    fn query_tables(
        &self,
        device_filter: Option<&str>,
        query: &str,
        category_filter: Option<&str>,
        row_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<TableQueryResult>, StoreError>;
    /// Queries electrical characteristic rows.
    fn query_electrical(
        &self,
        device_filter: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<ElectricalQueryResult>, StoreError>;
    /// Queries silicon errata and caution items.
    fn query_errata(
        &self,
        device_filter: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<ErrataQueryResult>, StoreError>;
    /// Runs 1-turn full-text search across registers, pins, electrical specs, tables, and errata.
    fn search(
        &self,
        device_filter: Option<&str>,
        query: &str,
        kind_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SearchHit>, StoreError>;
    /// Computes exact on-disk size in bytes occupied by this backend's stored device artifacts.
    fn disk_footprint_bytes(&self, device_id: Option<&str>) -> Result<u64, StoreError>;
}

/// Computes total byte size of a file or directory recursively.
pub fn dir_size_bytes(path: &Path) -> Result<u64, StoreError> {
    if !path.exists() {
        return Ok(0);
    }
    if path.is_file() {
        return Ok(std::fs::metadata(path)
            .map_err(|source| StoreError::Io {
                path: path.display().to_string(),
                source,
            })?
            .len());
    }
    let mut total = 0u64;
    for entry_res in std::fs::read_dir(path).map_err(|source| StoreError::Io {
        path: path.display().to_string(),
        source,
    })? {
        let entry = entry_res.map_err(|source| StoreError::Io {
            path: path.display().to_string(),
            source,
        })?;
        total = total.saturating_add(dir_size_bytes(&entry.path())?);
    }
    Ok(total)
}
