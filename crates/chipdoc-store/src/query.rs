use chipdoc_contracts::{
    CalibrationVerdict, DataSource, ElectricalParamRow, ErrataItemSpec, ExtractedTableSpec,
    FieldSpec, OnWrite, PinSpec, SwAccess, TableCategory,
};
use serde::{Deserialize, Serialize};

/// Compact summary row returned by `status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceSummary {
    pub device_id: String,
    pub device_name: String,
    pub vendor: Option<String>,
    pub has_svd: bool,
    pub verdict: CalibrationVerdict,
    pub score: u8,
    pub peripherals: usize,
    pub registers: usize,
    pub fields: usize,
    pub pins: usize,
    pub electrical_rows: usize,
    pub tables: usize,
    pub errata: usize,
    pub woclr_fields: usize,
    pub artifact_hashes: Vec<(String, String)>,
}

/// Register query hit returned in `--json` mode by both storage backends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterQueryResult {
    pub device_id: String,
    pub peripheral: String,
    pub base_addr: u64,
    pub register: String,
    pub offset: u64,
    pub abs_addr: Option<u64>,
    pub width_bits: u16,
    pub reset_value: Option<u64>,
    pub sw_access: SwAccess,
    pub on_write: OnWrite,
    pub source: DataSource,
    pub pdf_page: Option<usize>,
    pub description: String,
    pub errata_refs: Vec<String>,
    pub fields: Vec<FieldSpec>,
}

/// Pin-mux query hit returned in `--json` mode by both storage backends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinQueryResult {
    pub device_id: String,
    pub pin: PinSpec,
}

/// Table query hit returned in `--json` mode by both storage backends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TableQueryResult {
    pub device_id: String,
    pub table: ExtractedTableSpec,
}

/// Electrical characteristic query hit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ElectricalQueryResult {
    pub device_id: String,
    pub row: ElectricalParamRow,
}

/// Errata query hit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrataQueryResult {
    pub device_id: String,
    pub item: ErrataItemSpec,
}

/// Unified full-text search hit across all hardware entities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchHit {
    pub device_id: String,
    pub kind: String,
    pub symbol: String,
    pub summary: String,
    pub pdf_page: Option<usize>,
}

/// Parses a `TableCategory` filter token.
pub fn parse_table_category_filter(raw: &str) -> Option<TableCategory> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "pin_mux" | "pinmux" | "pin" => Some(TableCategory::PinMux),
        "electrical" | "elec" => Some(TableCategory::Electrical),
        "register_map" | "regmap" => Some(TableCategory::RegisterMap),
        "bitfield" => Some(TableCategory::Bitfield),
        "errata" => Some(TableCategory::Errata),
        "memory_map" | "memmap" => Some(TableCategory::MemoryMap),
        "general" => Some(TableCategory::General),
        _ => None,
    }
}

/// Splits comma-separated batch query tokens while preserving non-empty trimmed items.
pub fn split_batch_query(raw: &str) -> Vec<String> {
    let items: Vec<String> = raw
        .split(',')
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    if items.is_empty() {
        vec![raw.trim().to_owned()]
    } else {
        items
    }
}

/// Filters table rows by case-insensitive substring match.
pub fn filter_table_rows(table: &mut ExtractedTableSpec, row_filter: Option<&str>) {
    let Some(filter_raw) = row_filter.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    let terms: Vec<String> = filter_raw
        .split('|')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if terms.is_empty() {
        return;
    }
    table.rows.retain(|row| {
        let joined = row.join(" ").to_ascii_lowercase();
        terms.iter().any(|t| joined.contains(t))
    });
}
