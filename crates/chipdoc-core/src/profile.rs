use crate::cleaner::assemble_text_lines;
use crate::emitter::BundleIndexes;
use crate::error::{ChipdocError, Result};
use crate::model::{DocMetadata, RawPageData, TocEntry};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn default_min_bitfield_cols() -> usize {
    4
}

fn default_toc_level() -> usize {
    0
}

/// Calibration lifecycle status of a converted Agent Documentation Bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CalibrationStatus {
    #[default]
    Uncalibrated,
    NeedsCalibration,
    AutoVerified,
    AgentCalibrated,
}

impl CalibrationStatus {
    /// Returns true if the bundle is already verified or calibrated (`AutoVerified` or `AgentCalibrated`).
    pub fn is_calibrated(self) -> bool {
        matches!(self, Self::AutoVerified | Self::AgentCalibrated)
    }

    /// Returns a compact status tag for CLI and hook output.
    pub fn as_tag(self) -> &'static str {
        match self {
            Self::AgentCalibrated => "calibrated",
            Self::AutoVerified => "auto_verified",
            Self::NeedsCalibration => "needs_calibration",
            Self::Uncalibrated => "uncalibrated",
        }
    }
}

/// Bit numbering order in visual register bit-box diagrams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BitOrder {
    #[default]
    Descending32,
    Ascending32,
    Descending64,
}

/// Explicit column indices for register bitfield description tables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitfieldColumnMap {
    pub bits_col: usize,
    pub field_col: usize,
    pub access_col: Option<usize>,
    pub reset_col: Option<usize>,
    pub desc_col: usize,
    #[serde(default = "default_min_bitfield_cols")]
    pub min_cols: usize,
}

impl Default for BitfieldColumnMap {
    fn default() -> Self {
        Self {
            bits_col: 0,
            field_col: 1,
            access_col: Some(2),
            reset_col: Some(3),
            desc_col: 4,
            min_cols: 4,
        }
    }
}

/// Margin ratios, boilerplate literals, and navigation column overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LayoutProfile {
    pub top_margin_ratio: Option<f32>,
    pub bottom_margin_ratio: Option<f32>,
    #[serde(default)]
    pub boilerplate_literals: Vec<String>,
    #[serde(default)]
    pub nav_column_headers: Vec<String>,
    #[serde(default)]
    pub strict_table_grid: bool,
}

/// Register heading, offset/reset line, bitfield table schema, and bit-box overrides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RegisterProfile {
    #[serde(default)]
    pub heading_regexes: Vec<String>,
    #[serde(default)]
    pub offset_line_regexes: Vec<String>,
    #[serde(default)]
    pub reset_line_regexes: Vec<String>,
    pub bitfield_columns: Option<BitfieldColumnMap>,
    #[serde(default)]
    pub bit_order: BitOrder,
    #[serde(default)]
    pub access_tokens: Vec<String>,
}

/// Manual section seed for PDFs lacking bookmarks or internal TOC links.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualTocSeed {
    pub title: String,
    pub start_page: usize,
    #[serde(default = "default_toc_level")]
    pub level: usize,
}

impl Default for ManualTocSeed {
    fn default() -> Self {
        Self {
            title: String::new(),
            start_page: 1,
            level: 0,
        }
    }
}

/// Section sharding and chapter heading overrides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ShardingProfile {
    pub heading_regex: Option<String>,
    #[serde(default)]
    pub manual_sections: Vec<ManualTocSeed>,
}

/// Declarative document extraction profile persisted in `output/<stem>/profile.json`
/// and `.chipdoc/profiles/<vendor_signature>.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DocProfile {
    #[serde(default)]
    pub vendor_signature: Option<String>,
    #[serde(default)]
    pub layout: LayoutProfile,
    #[serde(default)]
    pub registers: RegisterProfile,
    #[serde(default)]
    pub aliases: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub sharding: ShardingProfile,
}

/// Cached PDFium extraction IR (`raw_ir.json`) enabling `<150ms` re-calibration of Stages 2-8
/// without re-opening or re-parsing the binary PDF.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedRawIr {
    pub metadata: DocMetadata,
    pub toc: Vec<TocEntry>,
    pub raw_pages: Vec<RawPageData>,
}

/// Compact diagnostic probe emitted when a newly converted PDF needs 1-time agent calibration.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CalibrationProbe {
    pub doc_stem: String,
    pub bundle_dir: String,
    pub vendor_signature: String,
    pub status: CalibrationStatus,
    pub reasons: Vec<String>,
    pub sample_margin_lines: Vec<String>,
    pub sample_register_candidates: Vec<String>,
    pub sample_table_headers: Vec<String>,
    pub unindexed_bitfield_tables: Vec<String>,
    pub detected_peripherals: Vec<String>,
    pub suggested_cli_command: String,
}

impl CalibrationProbe {
    /// Formats a compact (~800 tokens max) diagnostic summary with a ready-to-run `chipdoc calibrate` command.
    pub fn format_compact(&self) -> String {
        let mut out = String::new();
        let status_tag = match self.status {
            CalibrationStatus::NeedsCalibration | CalibrationStatus::Uncalibrated => {
                "CALIBRATION NEEDED"
            }
            CalibrationStatus::AutoVerified => "AUTO-VERIFIED",
            CalibrationStatus::AgentCalibrated => "CALIBRATED",
        };
        out.push_str(&format!(
            "[{status_tag}] Bundle `{}` (vendor_sig=`{}`)\n",
            self.bundle_dir, self.vendor_signature
        ));
        for reason in &self.reasons {
            out.push_str(&format!("  - Reason: {reason}\n"));
        }
        if !self.sample_register_candidates.is_empty() {
            out.push_str(&format!(
                "  - Sample register/offset lines: {}\n",
                self.sample_register_candidates.join(" || ")
            ));
        }
        if !self.unindexed_bitfield_tables.is_empty() {
            out.push_str(&format!(
                "  - Unindexed bitfield table headers: {}\n",
                self.unindexed_bitfield_tables.join(" || ")
            ));
        } else if !self.sample_table_headers.is_empty() {
            out.push_str(&format!(
                "  - Sample table headers: {}\n",
                self.sample_table_headers.join(" || ")
            ));
        }
        if !self.detected_peripherals.is_empty() {
            out.push_str(&format!(
                "  - Detected peripherals: {}\n",
                self.detected_peripherals.join(", ")
            ));
        }
        if !self.sample_margin_lines.is_empty() {
            out.push_str(&format!(
                "  - Sample margin lines: {}\n",
                self.sample_margin_lines.join(" || ")
            ));
        }
        if self.status == CalibrationStatus::NeedsCalibration {
            out.push_str(&format!(
                "  => Run ONCE to calibrate (<150ms from cached IR, never asked again):\n     {}\n     (or `chipdoc calibrate {} --accept-defaults` if current extraction is sufficient)\n",
                self.suggested_cli_command, self.bundle_dir
            ));
        } else {
            out.push_str(&format!(
                "  => Bundle is already verified ({status_tag}). Optional re-calibration (<150ms from cached IR):\n     {}\n",
                self.suggested_cli_command
            ));
        }
        out
    }
}

/// Saves `raw_ir.json` inside `bundle_dir`.
pub fn save_raw_ir(bundle_dir: &Path, ir: &CachedRawIr) -> Result<PathBuf> {
    let path = bundle_dir.join("raw_ir.json");
    let json = serde_json::to_string(ir)?;
    fs::write(&path, json.as_bytes()).map_err(|source| ChipdocError::Io {
        path: path.clone(),
        source,
    })?;
    Ok(path)
}

/// Loads `raw_ir.json` from `bundle_dir`.
pub fn load_raw_ir(bundle_dir: &Path) -> Result<CachedRawIr> {
    let path = bundle_dir.join("raw_ir.json");
    let content = fs::read_to_string(&path).map_err(|source| ChipdocError::Io {
        path: path.clone(),
        source,
    })?;
    let ir: CachedRawIr = serde_json::from_str(&content)?;
    Ok(ir)
}

/// Removes `raw_ir.json` from `bundle_dir` once agent calibration is complete.
pub fn remove_raw_ir(bundle_dir: &Path) {
    let path = bundle_dir.join("raw_ir.json");
    let _ = fs::remove_file(path);
}

/// Saves `calibration_probe.json` inside `bundle_dir`.
pub fn save_calibration_probe(bundle_dir: &Path, probe: &CalibrationProbe) -> Result<PathBuf> {
    let path = bundle_dir.join("calibration_probe.json");
    let json = serde_json::to_string_pretty(probe)?;
    fs::write(&path, json.as_bytes()).map_err(|source| ChipdocError::Io {
        path: path.clone(),
        source,
    })?;
    Ok(path)
}

/// Loads `calibration_probe.json` from `bundle_dir` if present.
pub fn load_calibration_probe(bundle_dir: &Path) -> Option<CalibrationProbe> {
    let path = bundle_dir.join("calibration_probe.json");
    let content = fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}

/// Infers a vendor/layout signature slug from PDF metadata and margin text.
pub fn infer_vendor_signature(meta: &DocMetadata, raw_pages: &[RawPageData]) -> String {
    let mut combined = String::new();
    for field in [
        meta.author.as_deref(),
        meta.creator.as_deref(),
        meta.producer.as_deref(),
        meta.title.as_deref(),
        meta.keywords.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        combined.push_str(field);
        combined.push(' ');
    }
    for page in raw_pages.iter().take(4) {
        let top = page.height * 0.12;
        let bot = page.height * 0.88;
        for sp in &page.spans {
            if sp.bbox.y1 <= top || sp.bbox.y0 >= bot {
                combined.push_str(&sp.text);
                combined.push(' ');
            }
        }
    }

    let low = combined.to_ascii_lowercase();
    for (needle, sig) in [
        ("texas instruments", "ti"),
        ("www.ti.com", "ti"),
        ("slau", "ti"),
        ("slas", "ti"),
        ("stmicroelectronics", "stm"),
        ("rm0", "stm"),
        ("nordic semiconductor", "nordic"),
        ("nrf5", "nordic"),
        ("espressif", "espressif"),
        ("esp32", "espressif"),
        ("raspberry pi", "rpi"),
        ("rp2040", "rpi"),
        ("rp2350", "rpi"),
        ("microchip", "microchip"),
        ("nxp", "nxp"),
        ("renesas", "renesas"),
        ("infineon", "infineon"),
        ("silicon labs", "silabs"),
    ] {
        if low.contains(needle) {
            return sig.to_string();
        }
    }

    if let Some(author) = meta.author.as_deref() {
        let slug: String = author
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .collect();
        let trimmed = slug.trim_matches('_');
        if trimmed.len() >= 2 {
            return trimmed.chars().take(24).collect();
        }
    }

    "generic_pdf".to_string()
}

fn workspace_profiles_dir_from_output_root(output_root: &Path) -> PathBuf {
    let default_parent = output_root
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut curr = Some(default_parent);
    while let Some(dir) = curr {
        let check = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        if check.join(".git").exists()
            || check.join("Cargo.toml").exists()
            || check.join(".chipdoc").exists()
        {
            return check.join(".chipdoc").join("profiles");
        }
        curr = dir.parent().filter(|p| !p.as_os_str().is_empty());
    }
    default_parent.join(".chipdoc").join("profiles")
}

/// Discovers an existing `DocProfile` from `<output_root>/<doc_stem>/profile.json`
/// or `<workspace>/.chipdoc/profiles/<vendor_sig>.json`.
pub fn discover_profile_for_document(
    output_root: &Path,
    doc_stem: &str,
    vendor_sig: &str,
) -> (DocProfile, Option<String>) {
    let bundle_profile_path = output_root.join(doc_stem).join("profile.json");
    if let Ok(content) = fs::read_to_string(&bundle_profile_path) {
        if let Ok(profile) = serde_json::from_str::<DocProfile>(&content) {
            return (profile, Some("bundle:profile.json".to_string()));
        }
    }

    let ws_profile_path =
        workspace_profiles_dir_from_output_root(output_root).join(format!("{vendor_sig}.json"));
    if let Ok(content) = fs::read_to_string(&ws_profile_path) {
        if let Ok(profile) = serde_json::from_str::<DocProfile>(&content) {
            return (
                profile,
                Some(format!("workspace:.chipdoc/profiles/{vendor_sig}.json")),
            );
        }
    }

    (DocProfile::default(), None)
}

/// Saves `DocProfile` to `<bundle_dir>/profile.json` and, when non-default rules or aliases are present,
/// to `<workspace>/.chipdoc/profiles/<vendor_sig>.json`.
pub fn save_profile_to_bundle_and_workspace(
    bundle_dir: &Path,
    profile: &DocProfile,
    vendor_sig: &str,
) -> Result<()> {
    let mut prof = profile.clone();
    if prof.vendor_signature.is_none() && !vendor_sig.is_empty() {
        prof.vendor_signature = Some(vendor_sig.to_string());
    }
    let json = serde_json::to_string_pretty(&prof)?;

    let bundle_profile_path = bundle_dir.join("profile.json");
    fs::write(&bundle_profile_path, json.as_bytes()).map_err(|source| ChipdocError::Io {
        path: bundle_profile_path,
        source,
    })?;

    let has_non_default_content = prof.layout != LayoutProfile::default()
        || prof.registers != RegisterProfile::default()
        || prof.sharding != ShardingProfile::default()
        || !prof.aliases.is_empty();

    if has_non_default_content && !vendor_sig.is_empty() && vendor_sig != "generic_pdf" {
        if let Some(output_root) = bundle_dir.parent() {
            let profiles_dir = workspace_profiles_dir_from_output_root(output_root);
            let _ = fs::create_dir_all(&profiles_dir);
            let ws_path = profiles_dir.join(format!("{vendor_sig}.json"));
            let _ = fs::write(ws_path, json.as_bytes());
        }
    }

    Ok(())
}

/// Default vendor-neutral hardware concept aliases (`I2C`, `SPI`, `UART`, `PIN`, `CLOCK`, `DMA`, `TIMER`, `WATCHDOG`, `FLASH`, `ADC`).
pub fn default_hardware_aliases() -> BTreeMap<String, Vec<String>> {
    let mut map = BTreeMap::new();
    let defaults: &[(&str, &[&str])] = &[
        (
            "I2C",
            &["I2C", "TWI", "TWIM", "TWIS", "SERCOM", "I2C0", "I2C1"],
        ),
        (
            "SPI",
            &["SPI", "SPIM", "SPIS", "QSPI", "OCTOSPI", "SERCOM", "SSI"],
        ),
        (
            "UART",
            &[
                "UART", "USART", "LPUART", "UARTE", "LEUART", "SERCOM", "SCI",
            ],
        ),
        (
            "PIN",
            &[
                "IOMUX", "GPIO", "PINMUX", "PORT", "PSEL", "AFIO", "IO_BANK0",
            ],
        ),
        (
            "CLOCK",
            &[
                "RCC", "SYSCTL", "CCM", "CS", "CLOCK", "PMC", "GCLK", "MCLK", "OSCCTRL",
            ],
        ),
        (
            "DMA",
            &["DMA", "DMAMUX", "GPDMA", "BDMA", "LDMA", "EASYDMA", "DMAC"],
        ),
        (
            "TIMER",
            &[
                "TIM", "TIMA", "TIMG", "TIMER", "RTC", "SYSTICK", "PWM", "TCC", "GPTM",
            ],
        ),
        ("WATCHDOG", &["WDT", "IWDG", "WWDG", "WWDT", "IWDT"]),
        ("FLASH", &["FLASH", "NVM", "NVMCTRL", "NVMC", "FMC"]),
        ("ADC", &["ADC", "SAADC", "VREF", "COMP"]),
    ];
    for &(k, targets) in defaults {
        map.insert(
            k.to_string(),
            targets.iter().map(|s| (*s).to_string()).collect(),
        );
    }
    map
}

/// Merges `default_hardware_aliases()` with custom `profile.aliases` (putting profile aliases first).
pub fn merged_aliases(profile: &DocProfile) -> BTreeMap<String, Vec<String>> {
    let mut merged = default_hardware_aliases();
    for (k, vals) in &profile.aliases {
        let key = k.trim().to_ascii_uppercase();
        if key.is_empty() {
            continue;
        }
        let mut combined: Vec<String> = Vec::new();
        for v in vals {
            let vt = v.trim();
            if !vt.is_empty() && !combined.iter().any(|x| x.eq_ignore_ascii_case(vt)) {
                combined.push(vt.to_string());
            }
        }
        if let Some(existing) = merged.get(&key) {
            for e in existing {
                if !combined.iter().any(|x| x.eq_ignore_ascii_case(e)) {
                    combined.push(e.clone());
                }
            }
        }
        merged.insert(key, combined);
    }
    merged
}

/// Loads `index/aliases.tsv` from a bundle directory (falling back to `default_hardware_aliases()`).
pub fn load_bundle_aliases(bundle_dir: &Path) -> BTreeMap<String, Vec<String>> {
    let aliases_tsv = bundle_dir.join("index").join("aliases.tsv");
    let Ok(content) = fs::read_to_string(&aliases_tsv) else {
        return default_hardware_aliases();
    };
    let mut map = BTreeMap::new();
    for line in content.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 2 {
            continue;
        }
        let alias = cols[0].trim().to_ascii_uppercase();
        let targets: Vec<String> = cols[1]
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if !alias.is_empty() && !targets.is_empty() {
            map.insert(alias, targets);
        }
    }
    if map.is_empty() {
        default_hardware_aliases()
    } else {
        map
    }
}

/// Expands a query string using `index/aliases.tsv` across the given bundles.
/// Always includes the original query first, followed by any mapped target symbols.
pub fn expand_query_with_aliases(bundles: &[PathBuf], raw_query: &str) -> Vec<String> {
    let q_trim = raw_query.trim();
    if q_trim.is_empty() {
        return vec![String::new()];
    }
    let mut expanded = vec![q_trim.to_string()];
    let q_upper = q_trim.to_ascii_uppercase();

    for bdir in bundles {
        let aliases = load_bundle_aliases(bdir);
        if let Some(targets) = aliases.get(&q_upper) {
            for t in targets {
                if !expanded.iter().any(|x| x.eq_ignore_ascii_case(t)) {
                    expanded.push(t.clone());
                }
            }
        }
    }
    expanded
}

/// Evaluates whether the converted bundle is confident (`AutoVerified` / `AgentCalibrated`)
/// or requires a 1-time agent calibration pass (`NeedsCalibration`), producing a `CalibrationProbe`.
pub fn evaluate_calibration(
    meta: &DocMetadata,
    toc: &[TocEntry],
    raw_pages: &[RawPageData],
    indexes: &BundleIndexes,
    profile_source: Option<&str>,
    bundle_dir: &Path,
) -> (CalibrationStatus, Vec<String>, CalibrationProbe) {
    let vendor_signature = infer_vendor_signature(meta, raw_pages);
    let mut reasons = Vec::new();
    let mut sample_margin_lines = Vec::new();
    let mut sample_register_candidates = Vec::new();
    let mut sample_table_headers = Vec::new();
    let mut unindexed_bitfield_tables = Vec::new();
    let mut periph_set = BTreeSet::new();

    for sec in &indexes.sections {
        let p = crate::registers::infer_peripheral_name(&sec.title);
        if p != "SYS" {
            periph_set.insert(p);
        }
    }
    for r in &indexes.registers {
        if r.peripheral != "SYS" && !r.peripheral.is_empty() {
            periph_set.insert(r.peripheral.clone());
        }
    }

    for tb in &indexes.tables {
        let hdr = tb.headers.join(" | ");
        if sample_table_headers.len() < 6 && !sample_table_headers.contains(&hdr) {
            sample_table_headers.push(hdr.clone());
        }
        let low_headers: Vec<String> = tb.headers.iter().map(|h| h.to_ascii_lowercase()).collect();
        let has_bit_col = low_headers
            .iter()
            .any(|h| h.contains("bit") || h.contains("bits"));
        let has_field_col = low_headers
            .iter()
            .any(|h| h.contains("field") || h.contains("name") || h.contains("symbol"));
        let has_indexed_from_table = indexes
            .registers
            .iter()
            .any(|r| r.section_file == tb.section_file && r.page_number == tb.page_start);
        if has_bit_col
            && has_field_col
            && !has_indexed_from_table
            && unindexed_bitfield_tables.len() < 4
        {
            unindexed_bitfield_tables.push(format!(
                "{} (p. {}): [{}]",
                tb.caption.as_deref().unwrap_or(&tb.id),
                tb.page_start,
                hdr
            ));
        }
    }

    for page in raw_pages.iter().take(12) {
        let lines = assemble_text_lines(&page.spans, 2.5);
        for line in &lines {
            let t = line.text.trim();
            if sample_margin_lines.len() < 4
                && (line.bbox.y1 <= page.height * 0.12 || line.bbox.y0 >= page.height * 0.88)
                && t.len() >= 4
            {
                let entry = format!("p.{}: {}", page.page_number, t);
                if !sample_margin_lines.contains(&entry) {
                    sample_margin_lines.push(entry);
                }
            }
        }
    }

    collect_register_candidate_samples(raw_pages, indexes, &mut sample_register_candidates);
    let _ = toc;

    let has_register_clues =
        !sample_register_candidates.is_empty() || !unindexed_bitfield_tables.is_empty();

    if indexes.unique_registers_count == 0 && has_register_clues {
        reasons.push(
            "Register sections or offset/bitfield clues exist, but 0 register headings matched default patterns."
                .to_string(),
        );
    }
    if !unindexed_bitfield_tables.is_empty() && indexes.registers.is_empty() {
        reasons.push(
            "Bitfield-like tables were detected, but 0 bitfields were indexed (check column order or 3-column schema)."
                .to_string(),
        );
    }
    if indexes.unique_registers_count > 0 && indexes.registers.is_empty() {
        reasons.push(
            "Register headings were detected, but 0 bitfields were extracted from tables or prose."
                .to_string(),
        );
    }
    if meta.total_pages > 25
        && toc.is_empty()
        && indexes
            .sections
            .iter()
            .any(|s| s.title.starts_with("Pages "))
    {
        reasons.push(
            "Multi-page PDF has no bookmarks or internal TOC links; fell back to 25-page chunks."
                .to_string(),
        );
    }

    let status = if profile_source.is_some() {
        CalibrationStatus::AgentCalibrated
    } else if reasons.is_empty() {
        CalibrationStatus::AutoVerified
    } else {
        CalibrationStatus::NeedsCalibration
    };

    let bundle_dir_str = bundle_dir.display().to_string();
    let suggested_cli_command = format!(
        "chipdoc calibrate \"{}\" --profile-json '{{\"vendor_signature\":\"{}\",\"registers\":{{\"heading_regexes\":[],\"offset_line_regexes\":[]}},\"aliases\":{{}}}}'",
        bundle_dir_str, vendor_signature
    );

    let probe = CalibrationProbe {
        doc_stem: meta.doc_stem.clone(),
        bundle_dir: bundle_dir_str,
        vendor_signature,
        status,
        reasons: reasons.clone(),
        sample_margin_lines,
        sample_register_candidates,
        sample_table_headers,
        unindexed_bitfield_tables,
        detected_peripherals: periph_set.into_iter().collect(),
        suggested_cli_command,
    };

    (status, reasons, probe)
}

fn is_structural_register_clue_line(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || t.len() > 110 || t.contains(". . .") || t.contains("...") {
        return false;
    }
    static RE_CLUE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE_CLUE.get_or_init(|| {
        regex::Regex::new(
            r"(?x)
            ^(?i:(?:Address(?:\s+offset)?|Offset)\s*[:=]\s*(?:0x[0-9A-Fa-f]+|[0-9A-Fa-f]+h))
            | (?i:\(\s*Offset\s*[:=]\s*(?:0x[0-9A-Fa-f]+|[0-9A-Fa-f]+h))
            | ^(?i:(?:(?:System|Backup\s+domain|RTC\s+domain|POR)\s+)?Reset\s+value\s*[:=]\s*(?:0x|0b|[0-9A-Fa-f]+h))
            | ^\d+(?:\.\d+){1,5}\s+[A-Z][^\n]{2,80}\b(?:register|Register)\b
            | ^[A-Z][A-Z0-9_]{2,28}\s+Register$
            ",
        )
        .expect("valid regex")
    });
    re.is_match(t)
}

fn collect_register_candidate_samples(
    raw_pages: &[RawPageData],
    indexes: &BundleIndexes,
    out: &mut Vec<String>,
) {
    let mut priority_pages = BTreeSet::new();
    for tb in &indexes.tables {
        let low_h: Vec<String> = tb.headers.iter().map(|h| h.to_ascii_lowercase()).collect();
        if low_h.iter().any(|h| h.contains("bit"))
            && low_h
                .iter()
                .any(|h| h.contains("field") || h.contains("name") || h.contains("symbol"))
        {
            priority_pages.insert(tb.page_start);
        }
    }
    for sec in &indexes.sections {
        if sec.title.to_ascii_lowercase().contains("register") {
            for p in sec.start_page..=sec.end_page.min(sec.start_page + 4) {
                priority_pages.insert(p);
            }
        }
    }

    let mut ordered_pages: Vec<&RawPageData> = raw_pages
        .iter()
        .filter(|p| priority_pages.contains(&p.page_number))
        .collect();
    ordered_pages.extend(
        raw_pages
            .iter()
            .filter(|p| !priority_pages.contains(&p.page_number))
            .take(40),
    );

    for page in ordered_pages {
        if out.len() >= 6 {
            break;
        }
        let lines = assemble_text_lines(&page.spans, 2.5);
        let dot_leaders = lines
            .iter()
            .filter(|l| l.text.contains(". . .") || l.text.contains("..."))
            .count();
        if dot_leaders >= 4 {
            continue;
        }
        for line in &lines {
            let t = line.text.trim();
            if is_structural_register_clue_line(t) {
                let entry = format!("p.{}: {}", page.page_number, t);
                if !out.contains(&entry) {
                    out.push(entry);
                    if out.len() >= 6 {
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_doc_profile_serialization_and_defaults() {
        let def = DocProfile::default();
        assert_eq!(def.registers.bit_order, BitOrder::Descending32);
        assert!(def.registers.heading_regexes.is_empty());

        let json = r#"{
            "vendor_signature": "nordic",
            "registers": {
                "bit_order": "descending32",
                "access_tokens": ["RW", "RO", "W1C"]
            },
            "aliases": {
                "I2C": ["TWIM", "TWIS"]
            }
        }"#;
        let parsed: DocProfile = serde_json::from_str(json).expect("deserialize DocProfile");
        assert_eq!(parsed.vendor_signature.as_deref(), Some("nordic"));
        assert_eq!(parsed.registers.access_tokens, vec!["RW", "RO", "W1C"]);
        let merged = merged_aliases(&parsed);
        let i2c_targets = merged.get("I2C").expect("I2C alias");
        assert_eq!(i2c_targets[0], "TWIM");
        assert_eq!(i2c_targets[1], "TWIS");
    }

    #[test]
    fn test_calibration_probe_banner_status_tags() {
        let mut probe = CalibrationProbe {
            doc_stem: "stm32".to_string(),
            status: CalibrationStatus::AutoVerified,
            vendor_signature: "stm".to_string(),
            bundle_dir: "output/stm32".to_string(),
            reasons: Vec::new(),
            sample_register_candidates: Vec::new(),
            unindexed_bitfield_tables: Vec::new(),
            sample_table_headers: Vec::new(),
            sample_margin_lines: Vec::new(),
            detected_peripherals: Vec::new(),
            suggested_cli_command: "chipdoc calibrate output/stm32 --accept-defaults".to_string(),
        };
        assert!(probe.format_compact().starts_with("[AUTO-VERIFIED]"));
        probe.status = CalibrationStatus::AgentCalibrated;
        assert!(probe.format_compact().starts_with("[CALIBRATED]"));
        probe.status = CalibrationStatus::NeedsCalibration;
        assert!(probe.format_compact().starts_with("[CALIBRATION NEEDED]"));
    }
}
