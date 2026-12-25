use crate::atomic::{atomic_swap_dir, atomic_write_file, sanitize_device_id, unique_temp_path};
use crate::query::{
    filter_table_rows, parse_table_category_filter, split_batch_query, DeviceSummary,
    ElectricalQueryResult, ErrataQueryResult, PinQueryResult, RegisterQueryResult, SearchHit,
    TableQueryResult,
};
use crate::{dir_size_bytes, DeviceStore, StorageBackend, StoreError};
use chipdoc_contracts::{
    normalize_hex_key, CalibrationReport, DeviceBundle, ElectricalParamRow, ErrataItemSpec,
    ExtractedTableSpec, PeripheralSpec, PinSpec, SectionOutlineSpec, SourceArtifact, TableCategory,
    SCHEMA_VERSION,
};
use memchr::memmem;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonManifest {
    schema_version: u32,
    summary: DeviceSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceMeta {
    schema_version: u32,
    device_id: String,
    device_name: String,
    vendor: Option<String>,
    artifacts: Vec<SourceArtifact>,
    sections: Vec<SectionOutlineSpec>,
    calibration: CalibrationReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TableIndexEntry {
    id: String,
    caption: String,
    category: TableCategory,
    page_start: usize,
    page_end: usize,
    headers: Vec<String>,
    row_count: usize,
}

/// Out-of-tree schema-versioned split JSON + TSV backend using atomic directory swaps and SIMD search.
#[derive(Debug, Clone)]
pub struct JsonTsvStore {
    root: PathBuf,
}

impl JsonTsvStore {
    /// Creates a `JsonTsvStore` rooted at `<store_root>/json_tsv`.
    pub fn new(store_root: &Path) -> Self {
        Self {
            root: store_root.join("json_tsv"),
        }
    }

    fn device_dir(&self, device_id: &str) -> Result<PathBuf, StoreError> {
        let safe = sanitize_device_id(device_id)?;
        Ok(self.root.join(safe))
    }

    fn list_device_dirs(
        &self,
        device_filter: Option<&str>,
    ) -> Result<Vec<(String, PathBuf)>, StoreError> {
        if let Some(dev) = device_filter {
            let safe = sanitize_device_id(dev)?;
            let dir = self.root.join(&safe);
            if !dir.join("manifest.json").is_file() {
                return Err(StoreError::NotFound(safe));
            }
            return Ok(vec![(safe, dir)]);
        }
        if !self.root.is_dir() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry_res in fs::read_dir(&self.root).map_err(|source| StoreError::Io {
            path: self.root.display().to_string(),
            source,
        })? {
            let entry = entry_res.map_err(|source| StoreError::Io {
                path: self.root.display().to_string(),
                source,
            })?;
            let path = entry.path();
            if path.is_dir() && path.join("manifest.json").is_file() {
                if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                    out.push((name.to_owned(), path));
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    fn read_json_file<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, StoreError> {
        let bytes = fs::read(path).map_err(|source| StoreError::Io {
            path: path.display().to_string(),
            source,
        })?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    fn render_registers_tsv(bundle: &DeviceBundle) -> String {
        let mut out = String::from(
            "peripheral\tregister\toffset\tabs_addr\tsw_access\ton_write\tsource\tpdf_page\tfields\n",
        );
        for p in &bundle.peripherals {
            for r in &p.registers {
                let fields = r
                    .fields
                    .iter()
                    .map(|f| {
                        format!(
                            "{}:{}[{}..{}]({})",
                            f.name,
                            f.sw_access.as_str(),
                            f.msb,
                            f.lsb,
                            f.on_write.as_str()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                let abs_s = r.abs_addr.map(|a| format!("0x{a:x}")).unwrap_or_default();
                let page_s = r.pdf_page.map(|pg| pg.to_string()).unwrap_or_default();
                out.push_str(&format!(
                    "{}\t{}\t0x{:x}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                    p.name,
                    r.name,
                    r.offset,
                    abs_s,
                    r.sw_access.as_str(),
                    r.on_write.as_str(),
                    r.source.as_str(),
                    page_s,
                    fields.replace(['\t', '\n'], " "),
                ));
            }
        }
        out
    }

    fn render_pins_tsv(bundle: &DeviceBundle) -> String {
        let mut out = String::from("pin_name\tpackage_pins\tpin_type\talt_functions\tpdf_page\n");
        for pin in &bundle.pins {
            let afs = pin
                .alt_functions
                .iter()
                .map(|af| format!("{}:{}", af.mux_slot, af.signal_name))
                .collect::<Vec<_>>()
                .join(",");
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\n",
                pin.pin_name,
                pin.package_pins.join(","),
                pin.pin_type.replace(['\t', '\n'], " "),
                afs.replace(['\t', '\n'], " "),
                pin.pdf_page,
            ));
        }
        out
    }

    fn render_electrical_tsv(bundle: &DeviceBundle) -> String {
        let mut out = String::from("symbol\tparameter\tcondition\tmin\ttyp\tmax\tunit\tpdf_page\n");
        for e in &bundle.electrical_params {
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                e.symbol.as_deref().unwrap_or(""),
                e.parameter.replace(['\t', '\n'], " "),
                e.condition.replace(['\t', '\n'], " "),
                e.min.as_deref().unwrap_or(""),
                e.typ.as_deref().unwrap_or(""),
                e.max.as_deref().unwrap_or(""),
                e.unit.as_deref().unwrap_or(""),
                e.pdf_page,
            ));
        }
        out
    }

    fn render_tables_tsv(bundle: &DeviceBundle) -> String {
        let mut out = String::from("id\tcaption\tpages\trows\theaders\n");
        for t in &bundle.tables {
            out.push_str(&format!(
                "{}\t{}\t{}-{}\t{}\t{}\n",
                t.id,
                t.caption.replace(['\t', '\n'], " "),
                t.page_start,
                t.page_end,
                t.rows.len(),
                t.headers.join(" | ").replace(['\t', '\n'], " "),
            ));
        }
        out
    }

    fn render_errata_tsv(bundle: &DeviceBundle) -> String {
        let mut out =
            String::from("errata_id\tseverity\ttitle\tperipherals\tregisters\tpdf_page\n");
        for e in &bundle.errata {
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\n",
                e.errata_id,
                e.severity,
                e.title.replace(['\t', '\n'], " "),
                e.affected_peripherals.join(","),
                e.affected_registers.join(","),
                e.pdf_page,
            ));
        }
        out
    }
}

fn summary_from_bundle(bundle: &DeviceBundle) -> DeviceSummary {
    let m = &bundle.calibration.metrics;
    DeviceSummary {
        device_id: bundle.device_id.clone(),
        device_name: bundle.device_name.clone(),
        vendor: bundle.vendor.clone(),
        has_svd: m.has_svd,
        verdict: bundle.calibration.verdict,
        score: bundle.calibration.score,
        peripherals: bundle.peripherals.len(),
        registers: m.total_registers,
        fields: m.total_fields,
        pins: m.pins_extracted,
        electrical_rows: m.electrical_rows,
        tables: m.tables_extracted,
        errata: m.errata_items,
        woclr_fields: m.woclr_fields,
        artifact_hashes: bundle
            .artifacts
            .iter()
            .map(|a| (a.file_name.clone(), a.blake3_hex.clone()))
            .collect(),
    }
}

fn safe_table_file_name(table_id: &str) -> String {
    let slug: String = table_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{slug}.json")
}

impl DeviceStore for JsonTsvStore {
    fn backend(&self) -> StorageBackend {
        StorageBackend::JsonTsv
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn put_bundle(&self, bundle: &DeviceBundle) -> Result<(), StoreError> {
        let target_dir = self.device_dir(&bundle.device_id)?;
        fs::create_dir_all(&self.root).map_err(|source| StoreError::Io {
            path: self.root.display().to_string(),
            source,
        })?;
        let staging_dir = unique_temp_path(&self.root, &bundle.device_id, "stage");
        let tables_dir = staging_dir.join("tables");
        fs::create_dir_all(&tables_dir).map_err(|source| StoreError::Io {
            path: tables_dir.display().to_string(),
            source,
        })?;

        let manifest = JsonManifest {
            schema_version: SCHEMA_VERSION,
            summary: summary_from_bundle(bundle),
        };
        let meta = DeviceMeta {
            schema_version: SCHEMA_VERSION,
            device_id: bundle.device_id.clone(),
            device_name: bundle.device_name.clone(),
            vendor: bundle.vendor.clone(),
            artifacts: bundle.artifacts.clone(),
            sections: bundle.sections.clone(),
            calibration: bundle.calibration.clone(),
        };
        let table_index: Vec<TableIndexEntry> = bundle
            .tables
            .iter()
            .map(|t| TableIndexEntry {
                id: t.id.clone(),
                caption: t.caption.clone(),
                category: t.category,
                page_start: t.page_start,
                page_end: t.page_end,
                headers: t.headers.clone(),
                row_count: t.rows.len(),
            })
            .collect();

        let write_staged = |path: &Path, bytes: &[u8]| -> Result<(), StoreError> {
            fs::write(path, bytes).map_err(|source| StoreError::Io {
                path: path.display().to_string(),
                source,
            })
        };

        write_staged(
            &staging_dir.join("device_meta.json"),
            &serde_json::to_vec(&meta)?,
        )?;
        write_staged(
            &staging_dir.join("peripherals.json"),
            &serde_json::to_vec(&bundle.peripherals)?,
        )?;
        write_staged(
            &staging_dir.join("pins.json"),
            &serde_json::to_vec(&bundle.pins)?,
        )?;
        write_staged(
            &staging_dir.join("electrical.json"),
            &serde_json::to_vec(&bundle.electrical_params)?,
        )?;
        write_staged(
            &staging_dir.join("errata.json"),
            &serde_json::to_vec(&bundle.errata)?,
        )?;
        write_staged(
            &staging_dir.join("tables_index.json"),
            &serde_json::to_vec(&table_index)?,
        )?;
        for tb in &bundle.tables {
            let fname = safe_table_file_name(&tb.id);
            write_staged(&tables_dir.join(fname), &serde_json::to_vec(tb)?)?;
        }
        write_staged(
            &staging_dir.join("registers.tsv"),
            Self::render_registers_tsv(bundle).as_bytes(),
        )?;
        write_staged(
            &staging_dir.join("pins.tsv"),
            Self::render_pins_tsv(bundle).as_bytes(),
        )?;
        write_staged(
            &staging_dir.join("electrical.tsv"),
            Self::render_electrical_tsv(bundle).as_bytes(),
        )?;
        write_staged(
            &staging_dir.join("tables.tsv"),
            Self::render_tables_tsv(bundle).as_bytes(),
        )?;
        write_staged(
            &staging_dir.join("errata.tsv"),
            Self::render_errata_tsv(bundle).as_bytes(),
        )?;
        atomic_write_file(
            &staging_dir.join("manifest.json"),
            &serde_json::to_vec(&manifest)?,
        )?;

        atomic_swap_dir(&staging_dir, &target_dir)
    }

    fn get_bundle(&self, device_id: &str) -> Result<DeviceBundle, StoreError> {
        let dir = self.device_dir(device_id)?;
        let meta_path = dir.join("device_meta.json");
        if !meta_path.is_file() {
            return Err(StoreError::NotFound(device_id.to_owned()));
        }
        let meta: DeviceMeta = Self::read_json_file(&meta_path)?;
        let peripherals: Vec<PeripheralSpec> = Self::read_json_file(&dir.join("peripherals.json"))?;
        let pins: Vec<PinSpec> = Self::read_json_file(&dir.join("pins.json"))?;
        let electrical_params: Vec<ElectricalParamRow> =
            Self::read_json_file(&dir.join("electrical.json"))?;
        let errata: Vec<ErrataItemSpec> = Self::read_json_file(&dir.join("errata.json"))?;
        let table_index: Vec<TableIndexEntry> =
            Self::read_json_file(&dir.join("tables_index.json"))?;
        let mut tables = Vec::with_capacity(table_index.len());
        for entry in &table_index {
            let fname = safe_table_file_name(&entry.id);
            let tb: ExtractedTableSpec = Self::read_json_file(&dir.join("tables").join(fname))?;
            tables.push(tb);
        }
        Ok(DeviceBundle {
            schema_version: meta.schema_version,
            device_id: meta.device_id,
            device_name: meta.device_name,
            vendor: meta.vendor,
            artifacts: meta.artifacts,
            peripherals,
            pins,
            electrical_params,
            tables,
            errata,
            sections: meta.sections,
            calibration: meta.calibration,
        })
    }

    fn is_up_to_date(
        &self,
        device_id: &str,
        expected_hashes: &[(String, String)],
    ) -> Result<bool, StoreError> {
        let dir = self.device_dir(device_id)?;
        let mpath = dir.join("manifest.json");
        if !mpath.is_file() {
            return Ok(false);
        }
        let raw = match fs::read(&mpath) {
            Ok(b) => b,
            Err(_) => return Ok(false),
        };
        let manifest: JsonManifest = match serde_json::from_slice(&raw) {
            Ok(m) => m,
            Err(_) => return Ok(false),
        };
        Ok(manifest.schema_version == SCHEMA_VERSION
            && manifest.summary.artifact_hashes == expected_hashes)
    }

    fn list_devices(&self) -> Result<Vec<DeviceSummary>, StoreError> {
        let dirs = self.list_device_dirs(None)?;
        let mut out = Vec::with_capacity(dirs.len());
        for (_, dir) in dirs {
            let manifest: JsonManifest = Self::read_json_file(&dir.join("manifest.json"))?;
            out.push(manifest.summary);
        }
        Ok(out)
    }

    fn query_registers(
        &self,
        device_filter: Option<&str>,
        query: &str,
        on_write_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<RegisterQueryResult>, StoreError> {
        let dirs = self.list_device_dirs(device_filter)?;
        let terms = split_batch_query(query);
        let ow_norm = on_write_filter
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let mut results = Vec::new();
        let mut seen = BTreeSet::new();

        for (dev_id, dir) in dirs {
            let peripherals: Vec<PeripheralSpec> =
                Self::read_json_file(&dir.join("peripherals.json"))?;
            for term in &terms {
                let t_low = term.to_ascii_lowercase();
                let hex_num =
                    normalize_hex_key(term).and_then(|h| u64::from_str_radix(&h, 16).ok());
                for periph in &peripherals {
                    for reg in &periph.registers {
                        if let Some(ref ow) = ow_norm {
                            let match_ow = reg.on_write.as_str() == ow
                                || reg.fields.iter().any(|f| f.on_write.as_str() == ow);
                            if !match_ow {
                                continue;
                            }
                        }
                        let qualified_dot =
                            format!("{}.{}", periph.name, reg.name).to_ascii_lowercase();
                        let qualified_u =
                            format!("{}_{}", periph.name, reg.name).to_ascii_lowercase();
                        let hit = t_low.is_empty()
                            || reg.name.to_ascii_lowercase().contains(&t_low)
                            || periph.name.to_ascii_lowercase().contains(&t_low)
                            || qualified_dot.contains(&t_low)
                            || qualified_u.contains(&t_low)
                            || reg
                                .aliases
                                .iter()
                                .any(|a| a.to_ascii_lowercase().contains(&t_low))
                            || reg
                                .fields
                                .iter()
                                .any(|f| f.name.to_ascii_lowercase().contains(&t_low))
                            || hex_num.is_some_and(|h| reg.offset == h || reg.abs_addr == Some(h));
                        if hit
                            && seen.insert((
                                dev_id.clone(),
                                periph.name.clone(),
                                reg.name.clone(),
                                reg.offset,
                            ))
                        {
                            results.push(RegisterQueryResult {
                                device_id: dev_id.clone(),
                                peripheral: periph.name.clone(),
                                base_addr: periph.base_addr,
                                register: reg.name.clone(),
                                offset: reg.offset,
                                abs_addr: reg.abs_addr,
                                width_bits: reg.width_bits,
                                reset_value: reg.reset_value,
                                sw_access: reg.sw_access,
                                on_write: reg.on_write,
                                source: reg.source,
                                pdf_page: reg.pdf_page,
                                description: reg.description.clone(),
                                errata_refs: reg.errata_refs.clone(),
                                fields: reg.fields.clone(),
                            });
                            if results.len() >= limit {
                                return Ok(results);
                            }
                        }
                    }
                }
            }
        }
        Ok(results)
    }

    fn query_pins(
        &self,
        device_filter: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<PinQueryResult>, StoreError> {
        let dirs = self.list_device_dirs(device_filter)?;
        let q_low = query.trim().to_ascii_lowercase();
        let mut results = Vec::new();
        for (dev_id, dir) in dirs {
            let pins: Vec<PinSpec> = Self::read_json_file(&dir.join("pins.json"))?;
            for pin in pins {
                let hit = q_low.is_empty()
                    || pin.pin_name.to_ascii_lowercase().contains(&q_low)
                    || pin.alt_functions.iter().any(|af| {
                        af.signal_name.to_ascii_lowercase().contains(&q_low)
                            || af
                                .peripheral
                                .as_deref()
                                .is_some_and(|p| p.to_ascii_lowercase().contains(&q_low))
                    });
                if hit {
                    results.push(PinQueryResult {
                        device_id: dev_id.clone(),
                        pin,
                    });
                    if results.len() >= limit {
                        return Ok(results);
                    }
                }
            }
        }
        Ok(results)
    }

    fn query_tables(
        &self,
        device_filter: Option<&str>,
        query: &str,
        category_filter: Option<&str>,
        row_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<TableQueryResult>, StoreError> {
        let dirs = self.list_device_dirs(device_filter)?;
        let q_low = query.trim().to_ascii_lowercase();
        let cat_opt = category_filter.and_then(parse_table_category_filter);
        let mut results = Vec::new();
        for (dev_id, dir) in dirs {
            let index: Vec<TableIndexEntry> = Self::read_json_file(&dir.join("tables_index.json"))?;
            for entry in index {
                if let Some(cat) = cat_opt {
                    if entry.category != cat {
                        continue;
                    }
                }
                let hit = q_low.is_empty()
                    || entry.caption.to_ascii_lowercase().contains(&q_low)
                    || entry.id.to_ascii_lowercase().contains(&q_low)
                    || entry
                        .headers
                        .iter()
                        .any(|h| h.to_ascii_lowercase().contains(&q_low));
                if hit {
                    let fname = safe_table_file_name(&entry.id);
                    let mut table: ExtractedTableSpec =
                        Self::read_json_file(&dir.join("tables").join(fname))?;
                    filter_table_rows(&mut table, row_filter);
                    results.push(TableQueryResult {
                        device_id: dev_id.clone(),
                        table,
                    });
                    if results.len() >= limit {
                        return Ok(results);
                    }
                }
            }
        }
        Ok(results)
    }

    fn query_electrical(
        &self,
        device_filter: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<ElectricalQueryResult>, StoreError> {
        let dirs = self.list_device_dirs(device_filter)?;
        let q_low = query.trim().to_ascii_lowercase();
        let mut results = Vec::new();
        for (dev_id, dir) in dirs {
            let rows: Vec<ElectricalParamRow> = Self::read_json_file(&dir.join("electrical.json"))?;
            for row in rows {
                let hit = q_low.is_empty()
                    || row
                        .symbol
                        .as_deref()
                        .is_some_and(|s| s.to_ascii_lowercase().contains(&q_low))
                    || row.parameter.to_ascii_lowercase().contains(&q_low)
                    || row.condition.to_ascii_lowercase().contains(&q_low);
                if hit {
                    results.push(ElectricalQueryResult {
                        device_id: dev_id.clone(),
                        row,
                    });
                    if results.len() >= limit {
                        return Ok(results);
                    }
                }
            }
        }
        Ok(results)
    }

    fn query_errata(
        &self,
        device_filter: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<ErrataQueryResult>, StoreError> {
        let dirs = self.list_device_dirs(device_filter)?;
        let q_low = query.trim().to_ascii_lowercase();
        let mut results = Vec::new();
        for (dev_id, dir) in dirs {
            let items: Vec<ErrataItemSpec> = Self::read_json_file(&dir.join("errata.json"))?;
            for item in items {
                let hit = q_low.is_empty()
                    || item.errata_id.to_ascii_lowercase().contains(&q_low)
                    || item.title.to_ascii_lowercase().contains(&q_low)
                    || item.description.to_ascii_lowercase().contains(&q_low);
                if hit {
                    results.push(ErrataQueryResult {
                        device_id: dev_id.clone(),
                        item,
                    });
                    if results.len() >= limit {
                        return Ok(results);
                    }
                }
            }
        }
        Ok(results)
    }

    fn search(
        &self,
        device_filter: Option<&str>,
        query: &str,
        kind_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SearchHit>, StoreError> {
        let dirs = self.list_device_dirs(device_filter)?;
        let needle_bytes = query.trim().to_ascii_lowercase().into_bytes();
        let finder = memmem::Finder::new(&needle_bytes);
        let k_opt = kind_filter
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s != "all");

        let per_dir: Vec<Vec<SearchHit>> = dirs
            .par_iter()
            .filter_map(|(dev_id, dir)| {
                let mut hits = Vec::new();
                let targets: &[(&str, &str)] = &[
                    ("register", "registers.tsv"),
                    ("pin", "pins.tsv"),
                    ("electrical", "electrical.tsv"),
                    ("table", "tables.tsv"),
                    ("errata", "errata.tsv"),
                ];
                for &(kind, fname) in targets {
                    if k_opt.as_deref().is_some_and(|kf| kf != kind) {
                        continue;
                    }
                    let Ok(text) = fs::read_to_string(dir.join(fname)) else {
                        continue;
                    };
                    for line in text.lines().skip(1) {
                        let low = line.to_ascii_lowercase();
                        if needle_bytes.is_empty() || finder.find(low.as_bytes()).is_some() {
                            let sym = line.split('\t').next().unwrap_or("").to_owned();
                            hits.push(SearchHit {
                                device_id: dev_id.clone(),
                                kind: kind.to_owned(),
                                symbol: sym,
                                summary: line.chars().take(160).collect(),
                                pdf_page: None,
                            });
                            if hits.len() >= limit {
                                return Some(hits);
                            }
                        }
                    }
                }
                Some(hits)
            })
            .collect();

        let mut merged = Vec::new();
        for batch in per_dir {
            for hit in batch {
                merged.push(hit);
                if merged.len() >= limit {
                    return Ok(merged);
                }
            }
        }
        Ok(merged)
    }

    fn disk_footprint_bytes(&self, device_id: Option<&str>) -> Result<u64, StoreError> {
        if let Some(dev) = device_id {
            let dir = self.device_dir(dev)?;
            return dir_size_bytes(&dir);
        }
        dir_size_bytes(&self.root)
    }
}
