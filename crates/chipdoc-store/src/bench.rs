use crate::{DeviceStore, JsonTsvStore, SqliteStore, StoreError};
use chipdoc_contracts::DeviceBundle;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Instant;

/// Latency percentiles measured in microseconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LatencyStats {
    pub iterations: usize,
    pub median_us: u64,
    pub p95_us: u64,
    pub max_us: u64,
}

/// Measured benchmark metrics for one storage backend across the target device corpus.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendBenchmarkMetrics {
    pub backend: String,
    pub cold_store_write_ms: f64,
    pub incremental_sync_check_us: u64,
    pub disk_footprint_bytes: u64,
    pub reg_by_name: LatencyStats,
    pub reg_by_hex: LatencyStats,
    pub reg_on_write_woclr: LatencyStats,
    pub pin_lookup: LatencyStats,
    pub electrical_lookup: LatencyStats,
    pub full_text_search: LatencyStats,
}

/// Head-to-head comparison report produced by `run_storage_benchmark`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageBenchmarkReport {
    pub device_count: usize,
    pub total_registers: usize,
    pub total_fields: usize,
    pub sqlite: BackendBenchmarkMetrics,
    pub json_tsv: BackendBenchmarkMetrics,
    pub winner: String,
    pub rationale: String,
}

fn summarize_samples(mut samples_us: Vec<u64>) -> LatencyStats {
    if samples_us.is_empty() {
        return LatencyStats {
            iterations: 0,
            median_us: 0,
            p95_us: 0,
            max_us: 0,
        };
    }
    samples_us.sort_unstable();
    let n = samples_us.len();
    let median_us = samples_us[n / 2];
    let p95_idx = ((n - 1) * 95) / 100;
    let p95_us = samples_us[p95_idx];
    let max_us = samples_us[n - 1];
    LatencyStats {
        iterations: n,
        median_us,
        p95_us,
        max_us,
    }
}

fn bench_backend<S: DeviceStore>(
    store: &S,
    bundles: &[DeviceBundle],
    iterations: usize,
) -> Result<BackendBenchmarkMetrics, StoreError> {
    let write_start = Instant::now();
    for bundle in bundles {
        store.put_bundle(bundle)?;
    }
    let cold_store_write_ms = write_start.elapsed().as_secs_f64() * 1000.0;

    let sync_start = Instant::now();
    for bundle in bundles {
        let expected: Vec<(String, String)> = bundle
            .artifacts
            .iter()
            .map(|a| (a.file_name.clone(), a.blake3_hex.clone()))
            .collect();
        let _ = store.is_up_to_date(&bundle.device_id, &expected)?;
    }
    let incremental_sync_check_us = sync_start.elapsed().as_micros() as u64;

    let disk_footprint_bytes = store.disk_footprint_bytes(None)?;

    let mut s_name = Vec::with_capacity(iterations);
    let mut s_hex = Vec::with_capacity(iterations);
    let mut s_woclr = Vec::with_capacity(iterations);
    let mut s_pin = Vec::with_capacity(iterations);
    let mut s_elec = Vec::with_capacity(iterations);
    let mut s_fts = Vec::with_capacity(iterations);

    let sample_reg = bundles
        .iter()
        .flat_map(|b| b.peripherals.iter().flat_map(|p| p.registers.iter()))
        .find(|r| r.name.contains("ICR"))
        .or_else(|| {
            bundles
                .iter()
                .flat_map(|b| b.peripherals.iter().flat_map(|p| p.registers.iter()))
                .find(|r| !r.fields.is_empty())
        });
    let reg_name_q = if sample_reg.is_some_and(|r| r.name.contains("ICR")) {
        "ICR"
    } else {
        sample_reg.map(|r| r.name.as_str()).unwrap_or("CR")
    };
    let reg_hex_q = if bundles
        .iter()
        .flat_map(|b| b.peripherals.iter().flat_map(|p| p.registers.iter()))
        .any(|r| r.offset == 0x41c)
    {
        "0x41c".to_owned()
    } else {
        sample_reg
            .map(|r| format!("0x{:x}", r.offset))
            .unwrap_or_else(|| "0x0".to_owned())
    };

    for _ in 0..iterations {
        let t0 = Instant::now();
        let _ = store.query_registers(None, reg_name_q, None, 10)?;
        s_name.push(t0.elapsed().as_micros() as u64);

        let t1 = Instant::now();
        let _ = store.query_registers(None, &reg_hex_q, None, 10)?;
        s_hex.push(t1.elapsed().as_micros() as u64);

        let t2 = Instant::now();
        let _ = store.query_registers(None, "", Some("woclr"), 20)?;
        s_woclr.push(t2.elapsed().as_micros() as u64);

        let t3 = Instant::now();
        let _ = store.query_pins(None, "PA0", 20)?;
        s_pin.push(t3.elapsed().as_micros() as u64);

        let t4 = Instant::now();
        let _ = store.query_electrical(None, "VDD", 20)?;
        s_elec.push(t4.elapsed().as_micros() as u64);

        let t5 = Instant::now();
        let _ = store.search(None, "interrupt", None, 20)?;
        s_fts.push(t5.elapsed().as_micros() as u64);
    }

    Ok(BackendBenchmarkMetrics {
        backend: store.backend().as_str().to_owned(),
        cold_store_write_ms,
        incremental_sync_check_us,
        disk_footprint_bytes,
        reg_by_name: summarize_samples(s_name),
        reg_by_hex: summarize_samples(s_hex),
        reg_on_write_woclr: summarize_samples(s_woclr),
        pin_lookup: summarize_samples(s_pin),
        electrical_lookup: summarize_samples(s_elec),
        full_text_search: summarize_samples(s_fts),
    })
}

/// Benchmarks SQLite (FTS5 + normalized `STRICT` tables) against schema-versioned JSON+TSV
/// on the provided device bundles using isolated directories under `bench_root`.
pub fn run_storage_benchmark(
    bench_root: &Path,
    bundles: &[DeviceBundle],
    iterations: usize,
) -> Result<StorageBenchmarkReport, StoreError> {
    let iters = iterations.max(1);
    let sqlite_root = bench_root.join("bench_sqlite");
    let json_root = bench_root.join("bench_json_tsv");
    let _ = std::fs::remove_dir_all(&sqlite_root);
    let _ = std::fs::remove_dir_all(&json_root);

    let sqlite_store = SqliteStore::new(&sqlite_root);
    let json_store = JsonTsvStore::new(&json_root);

    let sqlite = bench_backend(&sqlite_store, bundles, iters)?;
    let json_tsv = bench_backend(&json_store, bundles, iters)?;

    let total_registers: usize = bundles
        .iter()
        .map(|b| b.calibration.metrics.total_registers)
        .sum();
    let total_fields: usize = bundles
        .iter()
        .map(|b| b.calibration.metrics.total_fields)
        .sum();

    let sqlite_query_sum = sqlite.reg_by_name.median_us
        + sqlite.reg_by_hex.median_us
        + sqlite.reg_on_write_woclr.median_us
        + sqlite.pin_lookup.median_us
        + sqlite.electrical_lookup.median_us
        + sqlite.full_text_search.median_us;
    let json_query_sum = json_tsv.reg_by_name.median_us
        + json_tsv.reg_by_hex.median_us
        + json_tsv.reg_on_write_woclr.median_us
        + json_tsv.pin_lookup.median_us
        + json_tsv.electrical_lookup.median_us
        + json_tsv.full_text_search.median_us;

    let (winner, rationale) = if sqlite_query_sum <= json_query_sum {
        (
            "sqlite".to_owned(),
            format!(
                "SQLite FTS5 median query sum {sqlite_query_sum} us vs JSON+TSV {json_query_sum} us ({:.2}x faster); disk {} B vs {} B",
                json_query_sum as f64 / sqlite_query_sum.max(1) as f64,
                sqlite.disk_footprint_bytes,
                json_tsv.disk_footprint_bytes
            ),
        )
    } else {
        (
            "json-tsv".to_owned(),
            format!(
                "JSON+TSV median query sum {json_query_sum} us vs SQLite {sqlite_query_sum} us ({:.2}x faster); disk {} B vs {} B",
                sqlite_query_sum as f64 / json_query_sum.max(1) as f64,
                json_tsv.disk_footprint_bytes,
                sqlite.disk_footprint_bytes
            ),
        )
    };

    let _ = std::fs::remove_dir_all(&sqlite_root);
    let _ = std::fs::remove_dir_all(&json_root);

    Ok(StorageBenchmarkReport {
        device_count: bundles.len(),
        total_registers,
        total_fields,
        sqlite,
        json_tsv,
        winner,
        rationale,
    })
}
