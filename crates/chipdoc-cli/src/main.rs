use anyhow::{Context, Result};
use chipdoc_contracts::{
    device_bundle_json_schema, merge_sources, query_response_json_schema, DeviceBundle, MergeInput,
    SCHEMA_VERSION,
};
use chipdoc_pdf::extract_pdf_device;
use chipdoc_store::{
    compute_blake3_file, default_store_root, run_storage_benchmark, sanitize_device_id,
    DeviceStore, JsonTsvStore, SqliteStore, StorageBackend,
};
use chipdoc_svd::parse_svd_xml;
use clap::{Parser, Subcommand, ValueEnum};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum BackendArg {
    Sqlite,
    JsonTsv,
}

impl From<BackendArg> for StorageBackend {
    fn from(value: BackendArg) -> Self {
        match value {
            BackendArg::Sqlite => Self::Sqlite,
            BackendArg::JsonTsv => Self::JsonTsv,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "chipdoc",
    version,
    about = "SVD-first and PDFium-verified hardware silicon truth CLI (out-of-tree store, zero telemetry)"
)]
struct Cli {
    /// Out-of-tree storage root directory (defaults to OS local app data or CHIPDOC_STORE_DIR).
    #[arg(long, global = true)]
    store_dir: Option<PathBuf>,

    /// Storage backend selection (`sqlite` or `json-tsv`).
    #[arg(long, global = true, value_enum, default_value_t = BackendArg::Sqlite)]
    backend: BackendArg,

    /// Optional directory containing pdfium.dll, libpdfium.so, or libpdfium.dylib.
    #[arg(long, global = true)]
    pdfium_dir: Option<PathBuf>,

    /// Emit strict schema-versioned JSON output.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Ingest a CMSIS-SVD XML file and/or one or more PDF manuals into the out-of-tree store.
    #[command(visible_alias = "ensure")]
    Ingest {
        #[arg(long)]
        device: Option<String>,
        #[arg(long)]
        svd: Option<PathBuf>,
        #[arg(long)]
        pdf: Vec<PathBuf>,
        #[arg(long)]
        force: bool,
    },

    /// List all indexed devices, BLAKE3 hashes, counts, and calibration verdicts.
    Status,

    /// Query registers by name, peripheral.reg, field, hex offset/address, or on_write semantics.
    Reg {
        #[arg(default_value = "")]
        query: String,
        #[arg(long)]
        device: Option<String>,
        #[arg(long)]
        on_write: Option<String>,
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
    },

    /// Query pin-mux alternate-function rows by pin name, signal, or peripheral.
    #[command(visible_alias = "mux")]
    Pin {
        #[arg(default_value = "")]
        query: String,
        #[arg(long)]
        device: Option<String>,
        #[arg(short, long, default_value_t = 25)]
        limit: usize,
    },

    /// Query extracted datasheet tables by caption, category, or column header.
    Table {
        #[arg(default_value = "")]
        query: String,
        #[arg(long)]
        device: Option<String>,
        #[arg(long)]
        category: Option<String>,
        #[arg(long)]
        row_filter: Option<String>,
        #[arg(long)]
        show: bool,
        #[arg(short, long, default_value_t = 15)]
        limit: usize,
    },

    /// Query electrical characteristic parameters.
    Electrical {
        #[arg(default_value = "")]
        query: String,
        #[arg(long)]
        device: Option<String>,
        #[arg(short, long, default_value_t = 25)]
        limit: usize,
    },

    /// Query silicon errata advisories and hardware cautions.
    Errata {
        #[arg(default_value = "")]
        query: String,
        #[arg(long)]
        device: Option<String>,
        #[arg(short, long, default_value_t = 25)]
        limit: usize,
    },

    /// Full-text 1-turn search across registers, pins, electrical rows, tables, and errata.
    Search {
        query: String,
        #[arg(long)]
        device: Option<String>,
        #[arg(short, long)]
        kind: Option<String>,
        #[arg(short, long, default_value_t = 25)]
        limit: usize,
    },

    /// Show the SVD-vs-PDF and register-density calibration oracle report for a device.
    #[command(visible_alias = "calibrate")]
    Verify { device: String },

    /// Benchmark SQLite (FTS5 + STRICT) vs schema-versioned JSON+TSV across ingested devices.
    BenchStore {
        #[arg(long, default_value_t = 50)]
        iterations: usize,
    },

    /// Export JSON Schema (Draft 2020-12) for DeviceBundle or query response envelopes.
    Schema {
        #[arg(long, default_value = "bundle")]
        target: String,
    },
}

#[derive(Debug, Serialize)]
struct QueryEnvelope<T: Serialize> {
    schema_version: u32,
    backend: &'static str,
    query: String,
    elapsed_us: u64,
    count: usize,
    results: Vec<T>,
}

fn emit_json<T: Serialize>(value: &T) -> Result<()> {
    let text = serde_json::to_string_pretty(value)?;
    println!("{text}");
    Ok(())
}

fn open_store(store_root: &Path, backend: StorageBackend) -> Box<dyn DeviceStore> {
    match backend {
        StorageBackend::Sqlite => Box::new(SqliteStore::new(store_root)),
        StorageBackend::JsonTsv => Box::new(JsonTsvStore::new(store_root)),
    }
}

fn infer_device_id(explicit: Option<&str>, svd: Option<&Path>, pdfs: &[PathBuf]) -> Result<String> {
    if let Some(raw) = explicit {
        return sanitize_device_id(raw).map_err(Into::into);
    }
    let stem = svd
        .and_then(|p| p.file_stem())
        .or_else(|| pdfs.first().and_then(|p| p.file_stem()))
        .and_then(|s| s.to_str())
        .context("provide --device, --svd, or at least one --pdf")?;
    let cleaned = stem
        .trim_end_matches("_datasheet")
        .trim_end_matches("_trm")
        .trim_end_matches("_userguide");
    sanitize_device_id(cleaned).map_err(Into::into)
}

fn handle_ingest(
    store: &dyn DeviceStore,
    device_opt: Option<&str>,
    svd_path: Option<&Path>,
    pdfs: &[PathBuf],
    force: bool,
    pdfium_dir: Option<&Path>,
    as_json: bool,
) -> Result<()> {
    if svd_path.is_none() && pdfs.is_empty() {
        anyhow::bail!("ingest requires --svd and/or at least one --pdf");
    }
    let start = Instant::now();
    let device_id = infer_device_id(device_opt, svd_path, pdfs)?;

    let mut expected_hashes = Vec::new();
    if let Some(sp) = svd_path {
        let (hash, _) = compute_blake3_file(sp)?;
        let fname = sp
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("device.svd")
            .to_owned();
        expected_hashes.push((fname, hash));
    }
    let mut pdf_hashes = Vec::with_capacity(pdfs.len());
    for pp in pdfs {
        let (hash, sz) = compute_blake3_file(pp)?;
        let fname = pp
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("manual.pdf")
            .to_owned();
        expected_hashes.push((fname, hash.clone()));
        pdf_hashes.push((hash, sz));
    }

    if !force && store.is_up_to_date(&device_id, &expected_hashes)? {
        let existing = store.get_bundle(&device_id)?;
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        if as_json {
            emit_json(&serde_json::json!({
                "schema_version": SCHEMA_VERSION,
                "backend": store.backend().as_str(),
                "cache_hit": true,
                "elapsed_ms": elapsed_ms,
                "device_id": device_id,
                "calibration": existing.calibration,
            }))?;
        } else {
            println!(
                "[cached] {} ({}) score={}/100 verdict={} in {:.1}ms",
                device_id,
                store.backend().as_str(),
                existing.calibration.score,
                existing.calibration.verdict.as_str(),
                elapsed_ms
            );
        }
        return Ok(());
    }

    let svd_data = match svd_path {
        Some(sp) => {
            let (hash, sz) = compute_blake3_file(sp)?;
            let xml = fs::read_to_string(sp)
                .with_context(|| format!("failed reading SVD '{}'", sp.display()))?;
            let fname = sp
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("device.svd");
            Some(parse_svd_xml(&xml, fname, hash, sz)?)
        }
        None => None,
    };

    let mut pdf_data = Vec::with_capacity(pdfs.len());
    for (pp, (hash, sz)) in pdfs.iter().zip(pdf_hashes) {
        pdf_data.push(extract_pdf_device(pp, hash, sz, pdfium_dir)?);
    }

    let bundle = merge_sources(MergeInput {
        device_id: device_id.clone(),
        svd: svd_data,
        pdfs: pdf_data,
    });
    store.put_bundle(&bundle)?;
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;

    if as_json {
        emit_json(&serde_json::json!({
            "schema_version": SCHEMA_VERSION,
            "backend": store.backend().as_str(),
            "cache_hit": false,
            "elapsed_ms": elapsed_ms,
            "device_id": device_id,
            "calibration": bundle.calibration,
        }))?;
    } else {
        let m = &bundle.calibration.metrics;
        println!(
            "[ingested] {} ({}) regs={} (svd={}, pdf={}, merged={}) pins={} elec={} errata={} woclr={} score={}/100 verdict={} in {:.1}ms",
            device_id,
            store.backend().as_str(),
            m.total_registers,
            m.svd_registers,
            m.pdf_registers,
            m.merged_registers,
            m.pins_extracted,
            m.electrical_rows,
            m.errata_items,
            m.woclr_fields,
            bundle.calibration.score,
            bundle.calibration.verdict.as_str(),
            elapsed_ms
        );
        for reason in &bundle.calibration.reasons {
            println!("  [oracle] {reason}");
        }
    }
    Ok(())
}

fn run_query_envelope<T: Serialize, F>(
    store: &dyn DeviceStore,
    query: &str,
    f: F,
) -> Result<QueryEnvelope<T>>
where
    F: FnOnce() -> Result<Vec<T>, chipdoc_store::StoreError>,
{
    let start = Instant::now();
    let results = f()?;
    let elapsed_us = start.elapsed().as_micros() as u64;
    Ok(QueryEnvelope {
        schema_version: SCHEMA_VERSION,
        backend: store.backend().as_str(),
        query: query.to_owned(),
        elapsed_us,
        count: results.len(),
        results,
    })
}

fn dispatch_query_command(store: &dyn DeviceStore, command: Commands, as_json: bool) -> Result<()> {
    match command {
        Commands::Reg {
            query,
            device,
            on_write,
            limit,
        } => {
            let env = run_query_envelope(store, &query, || {
                store.query_registers(device.as_deref(), &query, on_write.as_deref(), limit)
            })?;
            if as_json {
                emit_json(&env)?;
            } else {
                for r in &env.results {
                    let page_s = r
                        .pdf_page
                        .map(|p| format!("p.{p}"))
                        .unwrap_or_else(|| "-".to_owned());
                    let abs_s = r
                        .abs_addr
                        .map(|a| format!("0x{a:08x}"))
                        .unwrap_or_else(|| "-".to_owned());
                    println!(
                        "[{}] {}.{} off=0x{:x} abs={} {} on_write={} src={} {} errata={:?} ({} fields)",
                        r.device_id,
                        r.peripheral,
                        r.register,
                        r.offset,
                        abs_s,
                        r.sw_access.as_str(),
                        r.on_write.as_str(),
                        r.source.as_str(),
                        page_s,
                        r.errata_refs,
                        r.fields.len()
                    );
                }
            }
            Ok(())
        }
        Commands::Pin {
            query,
            device,
            limit,
        } => {
            let env = run_query_envelope(store, &query, || {
                store.query_pins(device.as_deref(), &query, limit)
            })?;
            if as_json {
                emit_json(&env)?;
            } else {
                for p in &env.results {
                    let afs: Vec<String> = p
                        .pin
                        .alt_functions
                        .iter()
                        .map(|af| format!("{}:{}", af.mux_slot, af.signal_name))
                        .collect();
                    println!(
                        "[{}] {} (pkg={:?}, type={}, p.{}) -> {}",
                        p.device_id,
                        p.pin.pin_name,
                        p.pin.package_pins,
                        p.pin.pin_type,
                        p.pin.pdf_page,
                        afs.join(", ")
                    );
                }
            }
            Ok(())
        }
        Commands::Table {
            query,
            device,
            category,
            row_filter,
            show,
            limit,
        } => {
            let env = run_query_envelope(store, &query, || {
                store.query_tables(
                    device.as_deref(),
                    &query,
                    category.as_deref(),
                    row_filter.as_deref(),
                    limit,
                )
            })?;
            if as_json {
                emit_json(&env)?;
            } else {
                for t in &env.results {
                    println!(
                        "[{}] {} {} (pp. {}-{}, {} rows)",
                        t.device_id,
                        t.table.id,
                        t.table.caption,
                        t.table.page_start,
                        t.table.page_end,
                        t.table.rows.len()
                    );
                    if show {
                        println!("  | {} |", t.table.headers.join(" | "));
                        for row in t.table.rows.iter().take(20) {
                            println!("  | {} |", row.join(" | "));
                        }
                    }
                }
            }
            Ok(())
        }
        Commands::Electrical {
            query,
            device,
            limit,
        } => {
            let env = run_query_envelope(store, &query, || {
                store.query_electrical(device.as_deref(), &query, limit)
            })?;
            if as_json {
                emit_json(&env)?;
            } else {
                for e in &env.results {
                    println!(
                        "[{}] {} {} | min={} typ={} max={} {} (p.{})",
                        e.device_id,
                        e.row.symbol.as_deref().unwrap_or("-"),
                        e.row.parameter,
                        e.row.min.as_deref().unwrap_or("-"),
                        e.row.typ.as_deref().unwrap_or("-"),
                        e.row.max.as_deref().unwrap_or("-"),
                        e.row.unit.as_deref().unwrap_or(""),
                        e.row.pdf_page
                    );
                }
            }
            Ok(())
        }
        Commands::Errata {
            query,
            device,
            limit,
        } => {
            let env = run_query_envelope(store, &query, || {
                store.query_errata(device.as_deref(), &query, limit)
            })?;
            if as_json {
                emit_json(&env)?;
            } else {
                for e in &env.results {
                    println!(
                        "[{}] {} [{}] {} (p.{})",
                        e.device_id,
                        e.item.errata_id,
                        e.item.severity,
                        e.item.title,
                        e.item.pdf_page
                    );
                }
            }
            Ok(())
        }
        Commands::Search {
            query,
            device,
            kind,
            limit,
        } => {
            let env = run_query_envelope(store, &query, || {
                store.search(device.as_deref(), &query, kind.as_deref(), limit)
            })?;
            if as_json {
                emit_json(&env)?;
            } else {
                for h in &env.results {
                    println!(
                        "[{}] ({}) {} — {}",
                        h.device_id, h.kind, h.symbol, h.summary
                    );
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn handle_status(store: &dyn DeviceStore, store_root: &Path, as_json: bool) -> Result<()> {
    let devices = store.list_devices()?;
    if as_json {
        emit_json(&serde_json::json!({
            "schema_version": SCHEMA_VERSION,
            "backend": store.backend().as_str(),
            "store_root": store_root,
            "devices": devices,
        }))
    } else {
        println!(
            "=== chipdoc v2 store ({}, {}) ===",
            store.backend().as_str(),
            store_root.display()
        );
        for d in &devices {
            println!(
                "  {:<18} svd={} regs={:<5} fields={:<6} pins={:<4} elec={:<4} errata={:<3} woclr={:<4} score={:>3}/100 [{}]",
                d.device_id,
                d.has_svd,
                d.registers,
                d.fields,
                d.pins,
                d.electrical_rows,
                d.errata,
                d.woclr_fields,
                d.score,
                d.verdict.as_str(),
            );
        }
        Ok(())
    }
}

fn handle_verify(store: &dyn DeviceStore, device: &str, as_json: bool) -> Result<()> {
    let bundle = store.get_bundle(device)?;
    if as_json {
        emit_json(&bundle.calibration)
    } else {
        println!(
            "=== Oracle {} : score={}/100 verdict={} ===",
            device,
            bundle.calibration.score,
            bundle.calibration.verdict.as_str()
        );
        for reason in &bundle.calibration.reasons {
            println!("  - {reason}");
        }
        for d in bundle.calibration.discrepancies.iter().take(15) {
            println!(
                "  [diff] {}.{} {}: svd={} pdf={} (p.{:?})",
                d.peripheral, d.register, d.kind, d.svd_value, d.pdf_value, d.pdf_page
            );
        }
        Ok(())
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let store_root = cli.store_dir.unwrap_or_else(default_store_root);
    let backend: StorageBackend = cli.backend.into();
    let store = open_store(&store_root, backend);

    match cli.command {
        Commands::Ingest {
            device,
            svd,
            pdf,
            force,
        } => handle_ingest(
            store.as_ref(),
            device.as_deref(),
            svd.as_deref(),
            &pdf,
            force,
            cli.pdfium_dir.as_deref(),
            cli.json,
        ),
        Commands::Status => handle_status(store.as_ref(), &store_root, cli.json),
        Commands::Verify { device } => handle_verify(store.as_ref(), &device, cli.json),
        Commands::BenchStore { iterations } => {
            let devices = store.list_devices()?;
            let mut bundles: Vec<DeviceBundle> = Vec::with_capacity(devices.len());
            for dev in &devices {
                bundles.push(store.get_bundle(&dev.device_id)?);
            }
            let report = run_storage_benchmark(&store_root, &bundles, iterations)?;
            if cli.json {
                emit_json(&report)
            } else {
                println!(
                    "Benchmark ({} devices, {} regs, {} fields) winner={} — {}",
                    report.device_count,
                    report.total_registers,
                    report.total_fields,
                    report.winner,
                    report.rationale
                );
                Ok(())
            }
        }
        Commands::Schema { target } => {
            let schema = match target.as_str() {
                "query" => query_response_json_schema(),
                _ => device_bundle_json_schema(),
            };
            emit_json(&schema)
        }
        other => dispatch_query_command(store.as_ref(), other, cli.json),
    }
}
