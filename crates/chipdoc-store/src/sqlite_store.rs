use crate::atomic::{replace_file_atomic, sanitize_device_id, unique_temp_path};
use crate::query::{
    filter_table_rows, parse_table_category_filter, split_batch_query, DeviceSummary,
    ElectricalQueryResult, ErrataQueryResult, PinQueryResult, RegisterQueryResult, SearchHit,
    TableQueryResult,
};
use crate::{dir_size_bytes, DeviceStore, StorageBackend, StoreError};
use chipdoc_contracts::{
    normalize_hex_key, ArtifactKind, CalibrationReport, DeviceBundle, DocumentKind,
    ElectricalParamRow, ErrataItemSpec, ExtractedTableSpec, FieldSpec, PeripheralSpec, PinSpec,
    RegisterSpec, SectionOutlineSpec, SourceArtifact, SCHEMA_VERSION,
};
use rusqlite::{params, Connection};
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS devices (
    device_id TEXT PRIMARY KEY,
    schema_version INTEGER NOT NULL,
    device_name TEXT NOT NULL,
    vendor TEXT,
    has_svd INTEGER NOT NULL,
    verdict TEXT NOT NULL,
    score INTEGER NOT NULL,
    calibration_json TEXT NOT NULL,
    sections_json TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS artifacts (
    device_id TEXT NOT NULL,
    ord INTEGER NOT NULL,
    kind TEXT NOT NULL,
    doc_kind TEXT,
    file_name TEXT NOT NULL,
    blake3_hex TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    page_count INTEGER,
    PRIMARY KEY (device_id, ord)
) STRICT;

CREATE TABLE IF NOT EXISTS peripherals (
    ord INTEGER PRIMARY KEY,
    device_id TEXT NOT NULL,
    name TEXT NOT NULL,
    group_name TEXT,
    base_addr INTEGER NOT NULL,
    description TEXT NOT NULL,
    source TEXT NOT NULL,
    pdf_page INTEGER,
    errata_refs_json TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS registers (
    id INTEGER PRIMARY KEY,
    device_id TEXT NOT NULL,
    peripheral TEXT NOT NULL,
    base_addr INTEGER NOT NULL,
    reg_name TEXT NOT NULL,
    aliases_json TEXT NOT NULL,
    reg_offset INTEGER NOT NULL,
    abs_addr INTEGER,
    width_bits INTEGER NOT NULL,
    reset_value INTEGER,
    sw_access TEXT NOT NULL,
    on_write TEXT NOT NULL,
    source TEXT NOT NULL,
    pdf_page INTEGER,
    description TEXT NOT NULL,
    errata_refs_json TEXT NOT NULL,
    fields_json TEXT NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_reg_name ON registers(reg_name COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_reg_periph ON registers(peripheral COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_reg_offset ON registers(reg_offset);
CREATE INDEX IF NOT EXISTS idx_reg_abs ON registers(abs_addr);
CREATE INDEX IF NOT EXISTS idx_reg_onwrite ON registers(on_write);

CREATE TABLE IF NOT EXISTS fields (
    id INTEGER PRIMARY KEY,
    reg_id INTEGER NOT NULL,
    device_id TEXT NOT NULL,
    field_name TEXT NOT NULL,
    lsb INTEGER NOT NULL,
    msb INTEGER NOT NULL,
    sw_access TEXT NOT NULL,
    on_write TEXT NOT NULL,
    pdf_page INTEGER,
    description TEXT NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_field_reg_id ON fields(reg_id);
CREATE INDEX IF NOT EXISTS idx_field_name ON fields(field_name COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_field_onwrite ON fields(on_write);

CREATE TABLE IF NOT EXISTS pins (
    id INTEGER PRIMARY KEY,
    device_id TEXT NOT NULL,
    pin_name TEXT NOT NULL,
    pin_json TEXT NOT NULL,
    search_blob TEXT NOT NULL,
    pdf_page INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_pin_name ON pins(pin_name COLLATE NOCASE);

CREATE TABLE IF NOT EXISTS tables_store (
    id INTEGER PRIMARY KEY,
    device_id TEXT NOT NULL,
    table_id TEXT NOT NULL,
    caption TEXT NOT NULL,
    category TEXT NOT NULL,
    page_start INTEGER NOT NULL,
    page_end INTEGER NOT NULL,
    table_json TEXT NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_tbl_cat ON tables_store(category);

CREATE TABLE IF NOT EXISTS electrical (
    id INTEGER PRIMARY KEY,
    device_id TEXT NOT NULL,
    symbol TEXT,
    parameter TEXT NOT NULL,
    condition TEXT NOT NULL,
    row_json TEXT NOT NULL,
    pdf_page INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS errata (
    id INTEGER PRIMARY KEY,
    device_id TEXT NOT NULL,
    errata_id TEXT NOT NULL,
    title TEXT NOT NULL,
    description TEXT NOT NULL,
    item_json TEXT NOT NULL,
    pdf_page INTEGER NOT NULL
) STRICT;

CREATE VIRTUAL TABLE IF NOT EXISTS fts_docs USING fts5(
    device_id UNINDEXED,
    kind,
    symbol,
    body,
    pdf_page UNINDEXED,
    tokenize = 'unicode61 tokenchars ''_'''
);
";

/// Out-of-tree SQLite (FTS5 + normalized `STRICT` tables) backend storing one atomic `.sqlite3` file per device.
#[derive(Debug, Clone)]
pub struct SqliteStore {
    root: PathBuf,
}

impl SqliteStore {
    /// Creates a `SqliteStore` rooted at `<store_root>/sqlite`.
    pub fn new(store_root: &Path) -> Self {
        Self {
            root: store_root.join("sqlite"),
        }
    }

    fn db_path(&self, device_id: &str) -> Result<PathBuf, StoreError> {
        let safe = sanitize_device_id(device_id)?;
        Ok(self.root.join(format!("{safe}.sqlite3")))
    }

    fn open_ro(path: &Path) -> Result<Connection, StoreError> {
        Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(StoreError::from)
    }

    fn list_db_paths(
        &self,
        device_filter: Option<&str>,
    ) -> Result<Vec<(String, PathBuf)>, StoreError> {
        if let Some(dev) = device_filter {
            let safe = sanitize_device_id(dev)?;
            let path = self.root.join(format!("{safe}.sqlite3"));
            if !path.is_file() {
                return Err(StoreError::NotFound(safe));
            }
            return Ok(vec![(safe, path)]);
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
            if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("sqlite3") {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    out.push((stem.to_owned(), path));
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    fn populate_db(conn: &Connection, bundle: &DeviceBundle) -> Result<(), StoreError> {
        conn.execute_batch(SCHEMA_SQL)?;
        let tx = conn.unchecked_transaction()?;
        let calibration_json = serde_json::to_string(&bundle.calibration)?;
        let sections_json = serde_json::to_string(&bundle.sections)?;
        tx.execute(
            "INSERT INTO devices (device_id, schema_version, device_name, vendor, has_svd, verdict, score, calibration_json, sections_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                bundle.device_id,
                i64::from(SCHEMA_VERSION),
                bundle.device_name,
                bundle.vendor,
                i64::from(bundle.calibration.metrics.has_svd),
                bundle.calibration.verdict.as_str(),
                i64::from(bundle.calibration.score),
                calibration_json,
                sections_json,
            ],
        )?;

        for (ord, art) in bundle.artifacts.iter().enumerate() {
            let kind = match art.kind {
                ArtifactKind::Svd => "svd",
                ArtifactKind::Pdf => "pdf",
            };
            let doc_kind = match art.doc_kind {
                Some(dk) => serde_json::to_value(dk)?.as_str().map(str::to_owned),
                None => None,
            };
            tx.execute(
                "INSERT INTO artifacts (device_id, ord, kind, doc_kind, file_name, blake3_hex, size_bytes, page_count)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    bundle.device_id,
                    ord as i64,
                    kind,
                    doc_kind,
                    art.file_name,
                    art.blake3_hex,
                    art.size_bytes as i64,
                    art.page_count.map(|p| p as i64),
                ],
            )?;
        }

        Self::insert_peripherals_and_regs(&tx, bundle)?;
        Self::insert_aux_entities(&tx, bundle)?;
        tx.commit()?;
        Ok(())
    }

    fn insert_peripherals_and_regs(
        tx: &rusqlite::Transaction<'_>,
        bundle: &DeviceBundle,
    ) -> Result<(), StoreError> {
        let mut ins_periph = tx.prepare(
            "INSERT INTO peripherals (ord, device_id, name, group_name, base_addr, description, source, pdf_page, errata_refs_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?;
        let mut ins_reg = tx.prepare(
            "INSERT INTO registers (
                device_id, peripheral, base_addr, reg_name, aliases_json, reg_offset, abs_addr,
                width_bits, reset_value, sw_access, on_write, source, pdf_page, description,
                errata_refs_json, fields_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        )?;
        let mut ins_field = tx.prepare(
            "INSERT INTO fields (reg_id, device_id, field_name, lsb, msb, sw_access, on_write, pdf_page, description)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?;
        let mut ins_fts = tx.prepare(
            "INSERT INTO fts_docs (device_id, kind, symbol, body, pdf_page) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;

        for (pord, periph) in bundle.peripherals.iter().enumerate() {
            let p_errata = serde_json::to_string(&periph.errata_refs)?;
            ins_periph.execute(params![
                pord as i64,
                bundle.device_id,
                periph.name,
                periph.group_name,
                periph.base_addr as i64,
                periph.description,
                periph.source.as_str(),
                periph.pdf_page.map(|p| p as i64),
                p_errata,
            ])?;
            for reg in &periph.registers {
                let aliases_json = serde_json::to_string(&reg.aliases)?;
                let errata_json = serde_json::to_string(&reg.errata_refs)?;
                let fields_json = serde_json::to_string(&reg.fields)?;
                ins_reg.execute(params![
                    bundle.device_id,
                    periph.name,
                    periph.base_addr as i64,
                    reg.name,
                    aliases_json,
                    reg.offset as i64,
                    reg.abs_addr.map(|v| v as i64),
                    i64::from(reg.width_bits),
                    reg.reset_value.map(|v| v as i64),
                    reg.sw_access.as_str(),
                    reg.on_write.as_str(),
                    reg.source.as_str(),
                    reg.pdf_page.map(|p| p as i64),
                    reg.description,
                    errata_json,
                    fields_json,
                ])?;
                let reg_id = tx.last_insert_rowid();
                let mut fts_body = reg.description.clone();
                for f in &reg.fields {
                    ins_field.execute(params![
                        reg_id,
                        bundle.device_id,
                        f.name,
                        i64::from(f.lsb),
                        i64::from(f.msb),
                        f.sw_access.as_str(),
                        f.on_write.as_str(),
                        f.pdf_page.map(|p| p as i64),
                        f.description,
                    ])?;
                    fts_body.push(' ');
                    fts_body.push_str(&f.name);
                    fts_body.push(' ');
                    fts_body.push_str(&f.description);
                }
                ins_fts.execute(params![
                    bundle.device_id,
                    "register",
                    format!("{}.{}", periph.name, reg.name),
                    fts_body,
                    reg.pdf_page.map(|p| p as i64),
                ])?;
            }
        }
        Ok(())
    }

    fn insert_aux_entities(
        tx: &rusqlite::Transaction<'_>,
        bundle: &DeviceBundle,
    ) -> Result<(), StoreError> {
        let mut ins_fts = tx.prepare(
            "INSERT INTO fts_docs (device_id, kind, symbol, body, pdf_page) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        for pin in &bundle.pins {
            let pin_json = serde_json::to_string(pin)?;
            let mut blob = pin.pin_name.clone();
            for af in &pin.alt_functions {
                blob.push(' ');
                blob.push_str(&af.signal_name);
                if let Some(ref p) = af.peripheral {
                    blob.push(' ');
                    blob.push_str(p);
                }
            }
            tx.execute(
                "INSERT INTO pins (device_id, pin_name, pin_json, search_blob, pdf_page)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    bundle.device_id,
                    pin.pin_name,
                    pin_json,
                    blob,
                    pin.pdf_page as i64
                ],
            )?;
            ins_fts.execute(params![
                bundle.device_id,
                "pin",
                pin.pin_name,
                blob,
                Some(pin.pdf_page as i64),
            ])?;
        }

        for tb in &bundle.tables {
            let cat = serde_json::to_value(tb.category)?
                .as_str()
                .unwrap_or("general")
                .to_owned();
            let tb_json = serde_json::to_string(tb)?;
            tx.execute(
                "INSERT INTO tables_store (device_id, table_id, caption, category, page_start, page_end, table_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    bundle.device_id,
                    tb.id,
                    tb.caption,
                    cat,
                    tb.page_start as i64,
                    tb.page_end as i64,
                    tb_json,
                ],
            )?;
            ins_fts.execute(params![
                bundle.device_id,
                "table",
                tb.caption,
                tb.headers.join(" "),
                Some(tb.page_start as i64),
            ])?;
        }

        for row in &bundle.electrical_params {
            let row_json = serde_json::to_string(row)?;
            tx.execute(
                "INSERT INTO electrical (device_id, symbol, parameter, condition, row_json, pdf_page)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    bundle.device_id,
                    row.symbol,
                    row.parameter,
                    row.condition,
                    row_json,
                    row.pdf_page as i64,
                ],
            )?;
            ins_fts.execute(params![
                bundle.device_id,
                "electrical",
                row.symbol.as_deref().unwrap_or(&row.parameter),
                format!("{} {}", row.parameter, row.condition),
                Some(row.pdf_page as i64),
            ])?;
        }

        for item in &bundle.errata {
            let item_json = serde_json::to_string(item)?;
            tx.execute(
                "INSERT INTO errata (device_id, errata_id, title, description, item_json, pdf_page)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    bundle.device_id,
                    item.errata_id,
                    item.title,
                    item.description,
                    item_json,
                    item.pdf_page as i64,
                ],
            )?;
            ins_fts.execute(params![
                bundle.device_id,
                "errata",
                item.errata_id,
                format!("{} {}", item.title, item.description),
                Some(item.pdf_page as i64),
            ])?;
        }
        Ok(())
    }

    fn load_peripherals(conn: &Connection) -> Result<Vec<PeripheralSpec>, StoreError> {
        let mut p_stmt = conn.prepare(
            "SELECT name, group_name, base_addr, description, source, pdf_page, errata_refs_json
             FROM peripherals ORDER BY ord ASC",
        )?;
        let mut peripherals = Vec::new();
        let mut index_by_name: HashMap<String, usize> = HashMap::new();
        let p_rows = p_stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, String>(6)?,
            ))
        })?;
        for row in p_rows {
            let (name, group_name, base_addr, description, src_s, pdf_page, err_s) = row?;
            let errata_refs: Vec<String> = serde_json::from_str(&err_s)?;
            index_by_name.insert(name.clone(), peripherals.len());
            peripherals.push(PeripheralSpec {
                name,
                group_name,
                base_addr: base_addr as u64,
                description,
                source: parse_source_str(&src_s),
                pdf_page: pdf_page.map(|p| p as usize),
                errata_refs,
                registers: Vec::new(),
            });
        }

        let mut r_stmt = conn.prepare(
            "SELECT peripheral, reg_name, aliases_json, reg_offset, abs_addr, width_bits,
                    reset_value, sw_access, on_write, source, pdf_page, description,
                    errata_refs_json, fields_json
             FROM registers ORDER BY id ASC",
        )?;
        let r_rows = r_stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
                r.get::<_, Option<i64>>(10)?,
                r.get::<_, String>(11)?,
                r.get::<_, String>(12)?,
                r.get::<_, String>(13)?,
            ))
        })?;
        for row in r_rows {
            let (
                peripheral,
                name,
                aliases_s,
                offset,
                abs_addr,
                width_bits,
                reset_value,
                sw_s,
                ow_s,
                src_s,
                pdf_page,
                description,
                err_s,
                fields_s,
            ) = row?;
            let reg = RegisterSpec {
                peripheral: peripheral.clone(),
                name,
                aliases: serde_json::from_str(&aliases_s)?,
                offset: offset as u64,
                abs_addr: abs_addr.map(|v| v as u64),
                width_bits: width_bits as u16,
                reset_value: reset_value.map(|v| v as u64),
                sw_access: parse_sw_access_str(&sw_s),
                on_write: parse_on_write_str(&ow_s),
                description,
                source: parse_source_str(&src_s),
                pdf_page: pdf_page.map(|p| p as usize),
                errata_refs: serde_json::from_str(&err_s)?,
                fields: serde_json::from_str(&fields_s)?,
            };
            if let Some(&idx) = index_by_name.get(&peripheral) {
                peripherals[idx].registers.push(reg);
            }
        }
        Ok(peripherals)
    }
}

fn parse_sw_access_str(s: &str) -> chipdoc_contracts::SwAccess {
    match s {
        "RO" => chipdoc_contracts::SwAccess::Ro,
        "WO" => chipdoc_contracts::SwAccess::Wo,
        "W1" => chipdoc_contracts::SwAccess::W1,
        "RW1" => chipdoc_contracts::SwAccess::Rw1,
        _ => chipdoc_contracts::SwAccess::Rw,
    }
}

fn parse_on_write_str(s: &str) -> chipdoc_contracts::OnWrite {
    match s {
        "woclr" => chipdoc_contracts::OnWrite::Woclr,
        "woset" => chipdoc_contracts::OnWrite::Woset,
        "wot" => chipdoc_contracts::OnWrite::Wot,
        _ => chipdoc_contracts::OnWrite::None,
    }
}

fn parse_source_str(s: &str) -> chipdoc_contracts::DataSource {
    match s {
        "svd" => chipdoc_contracts::DataSource::Svd,
        "merged" => chipdoc_contracts::DataSource::Merged,
        _ => chipdoc_contracts::DataSource::Pdf,
    }
}

fn parse_verdict_str(s: &str) -> chipdoc_contracts::CalibrationVerdict {
    match s {
        "verified" => chipdoc_contracts::CalibrationVerdict::Verified,
        "degraded" => chipdoc_contracts::CalibrationVerdict::Degraded,
        _ => chipdoc_contracts::CalibrationVerdict::FailedCalibration,
    }
}

fn parse_doc_kind_str(s: &str) -> Option<DocumentKind> {
    serde_json::from_value(serde_json::Value::String(s.to_owned())).ok()
}

fn read_json_column<T: serde::de::DeserializeOwned>(
    conn: &Connection,
    sql: &str,
) -> Result<Vec<T>, StoreError> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for item in rows {
        out.push(serde_json::from_str(&item?)?);
    }
    Ok(out)
}

type RawRegisterRow = (
    String,
    String,
    i64,
    String,
    i64,
    Option<i64>,
    i64,
    Option<i64>,
    String,
    String,
    String,
    Option<i64>,
    String,
    String,
    String,
);

fn map_register_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawRegisterRow> {
    Ok((
        r.get::<_, String>(0)?,
        r.get::<_, String>(1)?,
        r.get::<_, i64>(2)?,
        r.get::<_, String>(3)?,
        r.get::<_, i64>(4)?,
        r.get::<_, Option<i64>>(5)?,
        r.get::<_, i64>(6)?,
        r.get::<_, Option<i64>>(7)?,
        r.get::<_, String>(8)?,
        r.get::<_, String>(9)?,
        r.get::<_, String>(10)?,
        r.get::<_, Option<i64>>(11)?,
        r.get::<_, String>(12)?,
        r.get::<_, String>(13)?,
        r.get::<_, String>(14)?,
    ))
}

fn collect_reg_query_rows<I>(
    mapped: I,
    seen: &mut BTreeSet<(String, String, String, u64)>,
    results: &mut Vec<RegisterQueryResult>,
    limit: usize,
) -> Result<(), StoreError>
where
    I: IntoIterator<Item = rusqlite::Result<RawRegisterRow>>,
{
    for row in mapped {
        let (
            device_id,
            peripheral,
            base_addr,
            register,
            offset,
            abs_addr,
            width_bits,
            reset_value,
            sw_s,
            ow_s,
            src_s,
            pdf_page,
            description,
            err_s,
            fields_s,
        ) = row?;
        if !seen.insert((
            device_id.clone(),
            peripheral.clone(),
            register.clone(),
            offset as u64,
        )) {
            continue;
        }
        let errata_refs: Vec<String> = serde_json::from_str(&err_s)?;
        let fields: Vec<FieldSpec> = serde_json::from_str(&fields_s)?;
        results.push(RegisterQueryResult {
            device_id,
            peripheral,
            base_addr: base_addr as u64,
            register,
            offset: offset as u64,
            abs_addr: abs_addr.map(|v| v as u64),
            width_bits: width_bits as u16,
            reset_value: reset_value.map(|v| v as u64),
            sw_access: parse_sw_access_str(&sw_s),
            on_write: parse_on_write_str(&ow_s),
            source: parse_source_str(&src_s),
            pdf_page: pdf_page.map(|p| p as usize),
            description,
            errata_refs,
            fields,
        });
        if results.len() >= limit {
            break;
        }
    }
    Ok(())
}

impl DeviceStore for SqliteStore {
    fn backend(&self) -> StorageBackend {
        StorageBackend::Sqlite
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn put_bundle(&self, bundle: &DeviceBundle) -> Result<(), StoreError> {
        let target = self.db_path(&bundle.device_id)?;
        fs::create_dir_all(&self.root).map_err(|source| StoreError::Io {
            path: self.root.display().to_string(),
            source,
        })?;
        let tmp_path = unique_temp_path(&self.root, &bundle.device_id, "sqlite3");
        let _ = fs::remove_file(&tmp_path);

        let result = (|| -> Result<(), StoreError> {
            let conn = Connection::open(&tmp_path)?;
            conn.pragma_update(None, "journal_mode", "OFF")?;
            conn.pragma_update(None, "synchronous", "OFF")?;
            Self::populate_db(&conn, bundle)?;
            let integrity: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
            if integrity != "ok" {
                return Err(StoreError::Validation(format!(
                    "SQLite integrity check failed: {integrity}"
                )));
            }
            drop(conn);

            let f = OpenOptions::new()
                .write(true)
                .open(&tmp_path)
                .map_err(|source| StoreError::Io {
                    path: tmp_path.display().to_string(),
                    source,
                })?;
            f.sync_all().map_err(|source| StoreError::Io {
                path: tmp_path.display().to_string(),
                source,
            })?;
            drop(f);
            replace_file_atomic(&tmp_path, &target)?;
            Ok(())
        })();

        if result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        result
    }

    fn get_bundle(&self, device_id: &str) -> Result<DeviceBundle, StoreError> {
        let path = self.db_path(device_id)?;
        if !path.is_file() {
            return Err(StoreError::NotFound(device_id.to_owned()));
        }
        let conn = Self::open_ro(&path)?;
        let (dev_id, schema_ver, device_name, vendor, cal_s, sec_s): (
            String,
            i64,
            String,
            Option<String>,
            String,
            String,
        ) = conn.query_row(
            "SELECT device_id, schema_version, device_name, vendor, calibration_json, sections_json FROM devices LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )?;
        let mut a_stmt = conn.prepare(
            "SELECT kind, doc_kind, file_name, blake3_hex, size_bytes, page_count FROM artifacts ORDER BY ord ASC",
        )?;
        let artifacts: Vec<SourceArtifact> = a_stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                ))
            })?
            .map(|res| {
                let (k, dk, file_name, blake3_hex, size_bytes, page_count) = res?;
                Ok(SourceArtifact {
                    kind: if k == "svd" {
                        ArtifactKind::Svd
                    } else {
                        ArtifactKind::Pdf
                    },
                    doc_kind: dk.as_deref().and_then(parse_doc_kind_str),
                    file_name,
                    blake3_hex,
                    size_bytes: size_bytes.max(0) as u64,
                    page_count: page_count.map(|p| p.max(0) as usize),
                })
            })
            .collect::<Result<Vec<_>, StoreError>>()?;

        let peripherals = Self::load_peripherals(&conn)?;
        let pins: Vec<PinSpec> =
            read_json_column(&conn, "SELECT pin_json FROM pins ORDER BY id ASC")?;
        let electrical_params: Vec<ElectricalParamRow> =
            read_json_column(&conn, "SELECT row_json FROM electrical ORDER BY id ASC")?;
        let tables: Vec<ExtractedTableSpec> =
            read_json_column(&conn, "SELECT table_json FROM tables_store ORDER BY id ASC")?;
        let errata: Vec<ErrataItemSpec> =
            read_json_column(&conn, "SELECT item_json FROM errata ORDER BY id ASC")?;
        let calibration: CalibrationReport = serde_json::from_str(&cal_s)?;
        let sections: Vec<SectionOutlineSpec> = serde_json::from_str(&sec_s)?;

        Ok(DeviceBundle {
            schema_version: schema_ver as u32,
            device_id: dev_id,
            device_name,
            vendor,
            artifacts,
            peripherals,
            pins,
            electrical_params,
            tables,
            errata,
            sections,
            calibration,
        })
    }

    fn is_up_to_date(
        &self,
        device_id: &str,
        expected_hashes: &[(String, String)],
    ) -> Result<bool, StoreError> {
        let path = self.db_path(device_id)?;
        if !path.is_file() {
            return Ok(false);
        }
        let conn = match Self::open_ro(&path) {
            Ok(c) => c,
            Err(_) => return Ok(false),
        };
        let ver: Result<i64, _> =
            conn.query_row("SELECT schema_version FROM devices LIMIT 1", [], |r| {
                r.get(0)
            });
        if ver.ok() != Some(i64::from(SCHEMA_VERSION)) {
            return Ok(false);
        }
        let mut stmt =
            conn.prepare("SELECT file_name, blake3_hex FROM artifacts ORDER BY ord ASC")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut actual = Vec::new();
        for item in rows {
            actual.push(item?);
        }
        Ok(actual == expected_hashes)
    }

    fn list_devices(&self) -> Result<Vec<DeviceSummary>, StoreError> {
        let dbs = self.list_db_paths(None)?;
        let mut out = Vec::with_capacity(dbs.len());
        for (_, path) in dbs {
            let conn = Self::open_ro(&path)?;
            let (device_id, device_name, vendor, has_svd_i, verdict_s, score_i): (
                String,
                String,
                Option<String>,
                i64,
                String,
                i64,
            ) = conn.query_row(
                "SELECT device_id, device_name, vendor, has_svd, verdict, score FROM devices LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )?;
            let registers: i64 =
                conn.query_row("SELECT COUNT(*) FROM registers", [], |r| r.get(0))?;
            let fields: i64 = conn.query_row("SELECT COUNT(*) FROM fields", [], |r| r.get(0))?;
            let woclr_fields: i64 = conn.query_row(
                "SELECT COUNT(*) FROM fields WHERE on_write = 'woclr'",
                [],
                |r| r.get(0),
            )?;
            let pins: i64 = conn.query_row("SELECT COUNT(*) FROM pins", [], |r| r.get(0))?;
            let electrical_rows: i64 =
                conn.query_row("SELECT COUNT(*) FROM electrical", [], |r| r.get(0))?;
            let tables: i64 =
                conn.query_row("SELECT COUNT(*) FROM tables_store", [], |r| r.get(0))?;
            let errata: i64 = conn.query_row("SELECT COUNT(*) FROM errata", [], |r| r.get(0))?;
            let peripherals: i64 =
                conn.query_row("SELECT COUNT(*) FROM peripherals", [], |r| r.get(0))?;
            let mut stmt =
                conn.prepare("SELECT file_name, blake3_hex FROM artifacts ORDER BY ord ASC")?;
            let artifact_hashes: Vec<(String, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            out.push(DeviceSummary {
                device_id,
                device_name,
                vendor,
                has_svd: has_svd_i != 0,
                verdict: parse_verdict_str(&verdict_s),
                score: score_i.clamp(0, 100) as u8,
                peripherals: peripherals.max(0) as usize,
                registers: registers.max(0) as usize,
                fields: fields.max(0) as usize,
                pins: pins.max(0) as usize,
                electrical_rows: electrical_rows.max(0) as usize,
                tables: tables.max(0) as usize,
                errata: errata.max(0) as usize,
                woclr_fields: woclr_fields.max(0) as usize,
                artifact_hashes,
            });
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
        let dbs = self.list_db_paths(device_filter)?;
        let terms = split_batch_query(query);
        let ow_norm = on_write_filter
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let mut results = Vec::new();
        let mut seen = BTreeSet::new();

        for (_, path) in dbs {
            let conn = Self::open_ro(&path)?;
            for term in &terms {
                let remaining = limit.saturating_sub(results.len());
                if remaining == 0 {
                    return Ok(results);
                }
                let hex_num =
                    normalize_hex_key(term).and_then(|h| u64::from_str_radix(&h, 16).ok());
                if !term.is_empty() {
                    if let Some(addr_val) = hex_num {
                        let sql = "SELECT r.device_id, r.peripheral, r.base_addr, r.reg_name,
                                r.reg_offset, r.abs_addr, r.width_bits, r.reset_value,
                                r.sw_access, r.on_write, r.source, r.pdf_page, r.description,
                                r.errata_refs_json, r.fields_json
                            FROM registers r
                            WHERE (r.reg_offset = ?1 OR r.abs_addr = ?1)
                              AND (?2 IS NULL OR r.on_write = ?2
                                OR r.id IN (SELECT f.reg_id FROM fields f WHERE f.on_write = ?2))
                            ORDER BY r.peripheral, r.reg_offset
                            LIMIT ?3";
                        let mut stmt = conn.prepare(sql)?;
                        let mapped = stmt.query_map(
                            params![addr_val as i64, ow_norm, remaining as i64],
                            map_register_row,
                        )?;
                        collect_reg_query_rows(mapped, &mut seen, &mut results, limit)?;
                        continue;
                    }
                }
                if term.is_empty() {
                    if let Some(ref ow) = ow_norm {
                        let sql = "SELECT r.device_id, r.peripheral, r.base_addr, r.reg_name,
                                r.reg_offset, r.abs_addr, r.width_bits, r.reset_value,
                                r.sw_access, r.on_write, r.source, r.pdf_page, r.description,
                                r.errata_refs_json, r.fields_json
                            FROM registers r
                            WHERE r.on_write = ?1
                               OR r.id IN (SELECT f.reg_id FROM fields f WHERE f.on_write = ?1)
                            ORDER BY r.peripheral, r.reg_offset
                            LIMIT ?2";
                        let mut stmt = conn.prepare(sql)?;
                        let mapped =
                            stmt.query_map(params![ow, remaining as i64], map_register_row)?;
                        collect_reg_query_rows(mapped, &mut seen, &mut results, limit)?;
                        continue;
                    }
                }
                let like_pat = format!("%{term}%");
                let sql = "SELECT r.device_id, r.peripheral, r.base_addr, r.reg_name,
                        r.reg_offset, r.abs_addr, r.width_bits, r.reset_value,
                        r.sw_access, r.on_write, r.source, r.pdf_page, r.description,
                        r.errata_refs_json, r.fields_json
                    FROM registers r
                    WHERE (?1 = '' OR r.reg_name LIKE ?2 OR r.peripheral LIKE ?2
                        OR (r.peripheral || '.' || r.reg_name) LIKE ?2
                        OR (r.peripheral || '_' || r.reg_name) LIKE ?2
                        OR r.aliases_json LIKE ?2
                        OR r.id IN (SELECT f.reg_id FROM fields f WHERE f.field_name LIKE ?2))
                    AND (?3 IS NULL OR r.on_write = ?3
                        OR r.id IN (SELECT f.reg_id FROM fields f WHERE f.on_write = ?3))
                    ORDER BY r.peripheral, r.reg_offset
                    LIMIT ?4";
                let mut stmt = conn.prepare(sql)?;
                let mapped = stmt.query_map(
                    params![term, like_pat, ow_norm, remaining as i64],
                    map_register_row,
                )?;
                collect_reg_query_rows(mapped, &mut seen, &mut results, limit)?;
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
        let dbs = self.list_db_paths(device_filter)?;
        let pat = format!("%{}%", query.trim());
        let mut results = Vec::new();
        for (_, path) in dbs {
            let conn = Self::open_ro(&path)?;
            let mut stmt = conn.prepare(
                "SELECT device_id, pin_json FROM pins
                 WHERE (?1 = '' OR pin_name LIKE ?2 OR search_blob LIKE ?2)
                 ORDER BY pin_name
                 LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![query.trim(), pat, limit as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for item in rows {
                let (device_id, json_s) = item?;
                let pin: PinSpec = serde_json::from_str(&json_s)?;
                results.push(PinQueryResult { device_id, pin });
                if results.len() >= limit {
                    return Ok(results);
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
        let dbs = self.list_db_paths(device_filter)?;
        let pat = format!("%{}%", query.trim());
        let cat_opt = category_filter
            .and_then(parse_table_category_filter)
            .and_then(|c| serde_json::to_value(c).ok())
            .and_then(|v| v.as_str().map(str::to_owned));
        let mut results = Vec::new();
        for (_, path) in dbs {
            let conn = Self::open_ro(&path)?;
            let mut stmt = conn.prepare(
                "SELECT device_id, table_json FROM tables_store
                 WHERE (?1 = '' OR caption LIKE ?2 OR table_id LIKE ?2 OR table_json LIKE ?2)
                   AND (?3 IS NULL OR category = ?3)
                 ORDER BY page_start, id
                 LIMIT ?4",
            )?;
            let rows = stmt.query_map(params![query.trim(), pat, cat_opt, limit as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for item in rows {
                let (device_id, json_s) = item?;
                let mut table: ExtractedTableSpec = serde_json::from_str(&json_s)?;
                filter_table_rows(&mut table, row_filter);
                results.push(TableQueryResult { device_id, table });
                if results.len() >= limit {
                    return Ok(results);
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
        let dbs = self.list_db_paths(device_filter)?;
        let pat = format!("%{}%", query.trim());
        let mut results = Vec::new();
        for (_, path) in dbs {
            let conn = Self::open_ro(&path)?;
            let mut stmt = conn.prepare(
                "SELECT device_id, row_json FROM electrical
                 WHERE (?1 = '' OR symbol LIKE ?2 OR parameter LIKE ?2 OR condition LIKE ?2)
                 ORDER BY pdf_page, id
                 LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![query.trim(), pat, limit as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for item in rows {
                let (device_id, json_s) = item?;
                let row: ElectricalParamRow = serde_json::from_str(&json_s)?;
                results.push(ElectricalQueryResult { device_id, row });
                if results.len() >= limit {
                    return Ok(results);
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
        let dbs = self.list_db_paths(device_filter)?;
        let pat = format!("%{}%", query.trim());
        let mut results = Vec::new();
        for (_, path) in dbs {
            let conn = Self::open_ro(&path)?;
            let mut stmt = conn.prepare(
                "SELECT device_id, item_json FROM errata
                 WHERE (?1 = '' OR errata_id LIKE ?2 OR title LIKE ?2 OR description LIKE ?2)
                 ORDER BY pdf_page, id
                 LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![query.trim(), pat, limit as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for item in rows {
                let (device_id, json_s) = item?;
                let err_item: ErrataItemSpec = serde_json::from_str(&json_s)?;
                results.push(ErrataQueryResult {
                    device_id,
                    item: err_item,
                });
                if results.len() >= limit {
                    return Ok(results);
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
        let dbs = self.list_db_paths(device_filter)?;
        let q_sanitized = format!("\"{}\"", query.trim().replace('"', " "));
        let k_opt = kind_filter
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s != "all");
        let mut results = Vec::new();
        for (_, path) in dbs {
            let conn = Self::open_ro(&path)?;
            let mut stmt = conn.prepare(
                "SELECT device_id, kind, symbol, body, pdf_page FROM fts_docs
                 WHERE fts_docs MATCH ?1 AND (?2 IS NULL OR kind = ?2)
                 ORDER BY rank
                 LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![q_sanitized, k_opt, limit as i64], |r| {
                Ok(SearchHit {
                    device_id: r.get(0)?,
                    kind: r.get(1)?,
                    symbol: r.get(2)?,
                    summary: r.get::<_, String>(3)?.chars().take(160).collect(),
                    pdf_page: r.get::<_, Option<i64>>(4)?.map(|p| p as usize),
                })
            })?;
            for item in rows {
                results.push(item?);
                if results.len() >= limit {
                    return Ok(results);
                }
            }
        }
        Ok(results)
    }

    fn disk_footprint_bytes(&self, device_id: Option<&str>) -> Result<u64, StoreError> {
        if let Some(dev) = device_id {
            let path = self.db_path(dev)?;
            return dir_size_bytes(&path);
        }
        dir_size_bytes(&self.root)
    }
}
