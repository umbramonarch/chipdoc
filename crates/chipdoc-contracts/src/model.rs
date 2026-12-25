use regex::Regex;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Canonical schema version for all persisted and emitted `chipdoc` v2 contracts.
pub const SCHEMA_VERSION: u32 = 2;

/// Typed errors returned by `chipdoc-contracts`.
#[derive(Debug, Error)]
pub enum ContractError {
    /// Failed to compile a regular expression pattern.
    #[error("invalid regex pattern '{pattern}': {message}")]
    Regex { pattern: String, message: String },
    /// JSON serialization or deserialization failure.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// Validation failure on a contract payload.
    #[error("contract validation error: {0}")]
    Validation(String),
}

/// Compiles a regex without panicking.
pub fn compile_regex(pattern: &str) -> Result<Regex, ContractError> {
    Regex::new(pattern).map_err(|err| ContractError::Regex {
        pattern: pattern.to_owned(),
        message: err.to_string(),
    })
}

/// Provenance indicating which input layer authored a hardware fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataSource {
    /// Authoritative definition came from CMSIS-SVD XML.
    Svd,
    /// Definition came exclusively from PDFium datasheet or TRM extraction.
    Pdf,
    /// Definition was anchored in CMSIS-SVD and enriched or verified against PDFium extraction.
    Merged,
}

impl DataSource {
    /// Returns the lowercase wire label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Svd => "svd",
            Self::Pdf => "pdf",
            Self::Merged => "merged",
        }
    }
}

/// SystemRDL / CMSIS-SVD compatible software access permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum SwAccess {
    /// Read-only.
    Ro,
    /// Read-write.
    Rw,
    /// Write-only.
    Wo,
    /// Write-once.
    W1,
    /// Read and write-once.
    Rw1,
}

impl SwAccess {
    /// Returns the canonical uppercase string representation.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ro => "RO",
            Self::Rw => "RW",
            Self::Wo => "WO",
            Self::W1 => "W1",
            Self::Rw1 => "RW1",
        }
    }
}

/// SystemRDL 2.0 `onwrite` hardware side-effect semantics.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum OnWrite {
    /// Standard write with no clear/set/toggle side effect.
    #[default]
    None,
    /// Write-1-to-clear (`W1C` / `oneToClear`).
    Woclr,
    /// Write-1-to-set (`W1S` / `oneToSet`).
    Woset,
    /// Write-1-to-toggle (`W1T` / `oneToToggle`).
    Wot,
}

impl OnWrite {
    /// Returns the canonical lowercase SystemRDL token.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Woclr => "woclr",
            Self::Woset => "woset",
            Self::Wot => "wot",
        }
    }
}

/// Parses CMSIS-SVD or datasheet access tokens plus optional `modifiedWriteValues`
/// and description text into explicit `(SwAccess, OnWrite)` semantics.
pub fn parse_access_semantics(
    raw_access: Option<&str>,
    raw_modified_write: Option<&str>,
    description: Option<&str>,
) -> (SwAccess, OnWrite) {
    let mut on_write = parse_modified_write_token(raw_modified_write);
    let access_clean = raw_access
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .replace([' ', '-', '_'], "");

    let sw_access = match access_clean.as_str() {
        "readonly" | "ro" | "r" | "rc" | "rcw0" | "rs" | "r0" | "r/o" => SwAccess::Ro,
        "writeonly" | "wo" | "w" | "w/o" => SwAccess::Wo,
        "writeonce" | "w1" => SwAccess::W1,
        "readwriteonce" | "rw1" | "r/w1" => SwAccess::Rw1,
        "w1c" | "rw1c" | "r/w1c" | "rcw1" | "rcw1c" | "woclr" | "rw0c" | "w0c" => {
            if on_write == OnWrite::None {
                on_write = OnWrite::Woclr;
            }
            if access_clean == "w1c" || access_clean == "woclr" {
                SwAccess::Wo
            } else {
                SwAccess::Rw
            }
        }
        "w1s" | "rw1s" | "r/w1s" | "woset" | "rw0s" | "w0s" => {
            if on_write == OnWrite::None {
                on_write = OnWrite::Woset;
            }
            if access_clean == "w1s" || access_clean == "woset" {
                SwAccess::Wo
            } else {
                SwAccess::Rw
            }
        }
        "w1t" | "rw1t" | "r/w1t" | "wot" => {
            if on_write == OnWrite::None {
                on_write = OnWrite::Wot;
            }
            if access_clean == "w1t" || access_clean == "wot" {
                SwAccess::Wo
            } else {
                SwAccess::Rw
            }
        }
        "readwrite" | "rw" | "r/w" | "rws" | "rwc" => SwAccess::Rw,
        other => infer_access_from_fallback(other, &mut on_write),
    };

    if on_write == OnWrite::None && sw_access != SwAccess::Ro {
        if let Some(desc) = description {
            on_write = infer_on_write_from_description(desc);
        }
    }

    (sw_access, on_write)
}

fn infer_access_from_fallback(access_clean: &str, on_write: &mut OnWrite) -> SwAccess {
    if access_clean.contains("w1c")
        || access_clean.contains("woclr")
        || access_clean.contains("rcw1")
    {
        if *on_write == OnWrite::None {
            *on_write = OnWrite::Woclr;
        }
        return if access_clean.starts_with('r') {
            SwAccess::Rw
        } else {
            SwAccess::Wo
        };
    }
    if access_clean.contains("w1s") || access_clean.contains("woset") {
        if *on_write == OnWrite::None {
            *on_write = OnWrite::Woset;
        }
        return if access_clean.starts_with('r') {
            SwAccess::Rw
        } else {
            SwAccess::Wo
        };
    }
    if access_clean.contains("w1t") || access_clean.contains("wot") {
        if *on_write == OnWrite::None {
            *on_write = OnWrite::Wot;
        }
        return if access_clean.starts_with('r') {
            SwAccess::Rw
        } else {
            SwAccess::Wo
        };
    }
    if access_clean.starts_with("ro") || access_clean.contains("readonly") {
        return SwAccess::Ro;
    }
    if access_clean.starts_with("wo") || access_clean.contains("writeonly") {
        return SwAccess::Wo;
    }
    SwAccess::Rw
}

fn parse_modified_write_token(raw: Option<&str>) -> OnWrite {
    let clean = raw
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .replace([' ', '-', '_'], "");
    match clean.as_str() {
        "onetoclear" | "woclr" | "w1c" | "zerotoclear" => OnWrite::Woclr,
        "onetoset" | "woset" | "w1s" => OnWrite::Woset,
        "onetotoggle" | "wot" | "w1t" => OnWrite::Wot,
        _ => OnWrite::None,
    }
}

fn infer_on_write_from_description(desc: &str) -> OnWrite {
    let low = desc.to_ascii_lowercase();
    if low.contains("writing 1 clears")
        || low.contains("writing a 1 to") && (low.contains("clears") || low.contains("clear the"))
        || low.contains("cleared by writing 1")
        || low.contains("cleared by writing a 1")
        || low.contains("write 1 to clear")
        || low.contains("write-1-to-clear")
        || low.contains("rc_w1")
    {
        return OnWrite::Woclr;
    }
    if low.contains("writing 1 sets")
        || low.contains("write 1 to set")
        || low.contains("write-1-to-set")
    {
        return OnWrite::Woset;
    }
    if low.contains("writing 1 toggles")
        || low.contains("write 1 to toggle")
        || low.contains("write-1-to-toggle")
    {
        return OnWrite::Wot;
    }
    OnWrite::None
}

/// Kind of source file ingested into a device bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Svd,
    Pdf,
}

/// Classification of an ingested PDF manual.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentKind {
    Trm,
    Datasheet,
    SensorDatasheet,
    Errata,
    UserGuide,
}

/// Provenance record for an ingested SVD or PDF file using full-file BLAKE3 hashing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceArtifact {
    pub kind: ArtifactKind,
    pub doc_kind: Option<DocumentKind>,
    pub file_name: String,
    pub blake3_hex: String,
    pub size_bytes: u64,
    pub page_count: Option<usize>,
}

/// An enumerated value encoding for a register bitfield.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnumValueSpec {
    pub name: String,
    pub value: u64,
    pub description: String,
}

/// A single register bitfield in SystemRDL / CMSIS-SVD normalized form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldSpec {
    pub name: String,
    pub lsb: u8,
    pub msb: u8,
    pub sw_access: SwAccess,
    pub on_write: OnWrite,
    pub reset_value: Option<u64>,
    pub description: String,
    pub source: DataSource,
    pub pdf_page: Option<usize>,
    pub enumerated_values: Vec<EnumValueSpec>,
    pub errata_refs: Vec<String>,
}

/// A hardware register belonging to a peripheral.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterSpec {
    pub peripheral: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub offset: u64,
    pub abs_addr: Option<u64>,
    pub width_bits: u16,
    pub reset_value: Option<u64>,
    pub sw_access: SwAccess,
    pub on_write: OnWrite,
    pub description: String,
    pub source: DataSource,
    pub pdf_page: Option<usize>,
    pub errata_refs: Vec<String>,
    pub fields: Vec<FieldSpec>,
}

/// A microcontroller or sensor peripheral block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeripheralSpec {
    pub name: String,
    pub group_name: Option<String>,
    pub base_addr: u64,
    pub description: String,
    pub source: DataSource,
    pub pdf_page: Option<usize>,
    pub errata_refs: Vec<String>,
    pub registers: Vec<RegisterSpec>,
}

/// Electrical direction of a package pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinDirection {
    Input,
    Output,
    InOut,
    Power,
    Ground,
    Analog,
    Unknown,
}

/// A single alternate-function multiplexing option on a pin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinAltFuncSpec {
    pub mux_slot: String,
    pub signal_name: String,
    pub peripheral: Option<String>,
    pub direction: PinDirection,
    pub notes: String,
    pub pdf_page: usize,
}

/// A physical package pin and all its multiplexed alternate functions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinSpec {
    pub pin_name: String,
    pub package_pins: Vec<String>,
    pub pin_type: String,
    pub io_structure: Option<String>,
    pub iomux_reg: Option<String>,
    pub iomux_addr: Option<u64>,
    pub five_volt_tolerant: Option<bool>,
    pub alt_functions: Vec<PinAltFuncSpec>,
    pub pdf_page: usize,
    pub errata_refs: Vec<String>,
}

/// Semantic category for an extracted PDF table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableCategory {
    PinMux,
    Electrical,
    RegisterMap,
    Bitfield,
    Errata,
    MemoryMap,
    General,
}

/// A structured electrical characteristic parameter row extracted from a datasheet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ElectricalParamRow {
    pub section: String,
    pub symbol: Option<String>,
    pub parameter: String,
    pub condition: String,
    pub min: Option<String>,
    pub typ: Option<String>,
    pub max: Option<String>,
    pub unit: Option<String>,
    pub pdf_page: usize,
}

/// A reconstructed PDF table with page provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtractedTableSpec {
    pub id: String,
    pub caption: String,
    pub category: TableCategory,
    pub page_start: usize,
    pub page_end: usize,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// An errata advisory, compatibility deviation, or hardware caution extracted from PDFs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrataItemSpec {
    pub errata_id: String,
    pub title: String,
    pub severity: String,
    pub affected_peripherals: Vec<String>,
    pub affected_registers: Vec<String>,
    pub description: String,
    pub pdf_page: usize,
}

/// Minimal chapter/section bookmark entry for citation context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SectionOutlineSpec {
    pub level: usize,
    pub title: String,
    pub start_page: usize,
    pub end_page: usize,
}

/// Discrepancy detected when comparing CMSIS-SVD register truth against PDF extraction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SvdPdfDiscrepancy {
    pub peripheral: String,
    pub register: String,
    pub kind: String,
    pub svd_value: String,
    pub pdf_value: String,
    pub pdf_page: Option<usize>,
}

/// Verdict emitted by the fail-closed calibration oracle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalibrationVerdict {
    Verified,
    Degraded,
    FailedCalibration,
}

impl CalibrationVerdict {
    /// Returns the wire label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Degraded => "degraded",
            Self::FailedCalibration => "failed_calibration",
        }
    }
}

/// Quantitative metrics inspected by the calibration oracle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CalibrationMetrics {
    pub has_svd: bool,
    pub pdf_pages: usize,
    pub svd_registers: usize,
    pub pdf_registers: usize,
    pub merged_registers: usize,
    pub total_registers: usize,
    pub total_fields: usize,
    pub registers_with_pdf_page: usize,
    pub registers_per_page: f64,
    pub visual_bitboxes_detected: usize,
    pub register_clue_lines: usize,
    pub register_summary_rows: usize,
    pub tables_extracted: usize,
    pub synthetic_header_tables: usize,
    pub pins_extracted: usize,
    pub electrical_rows: usize,
    pub errata_items: usize,
    pub discrepancy_count: usize,
    pub invalid_field_ranges: usize,
    pub empty_registers: usize,
    pub woclr_fields: usize,
}

/// Full oracle output attached to every stored `DeviceBundle`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CalibrationReport {
    pub verdict: CalibrationVerdict,
    pub score: u8,
    pub metrics: CalibrationMetrics,
    pub discrepancies: Vec<SvdPdfDiscrepancy>,
    pub reasons: Vec<String>,
}

/// Top-level versioned hardware device bundle persisted in the out-of-tree store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceBundle {
    pub schema_version: u32,
    pub device_id: String,
    pub device_name: String,
    pub vendor: Option<String>,
    pub artifacts: Vec<SourceArtifact>,
    pub peripherals: Vec<PeripheralSpec>,
    pub pins: Vec<PinSpec>,
    pub electrical_params: Vec<ElectricalParamRow>,
    pub tables: Vec<ExtractedTableSpec>,
    pub errata: Vec<ErrataItemSpec>,
    pub sections: Vec<SectionOutlineSpec>,
    pub calibration: CalibrationReport,
}
