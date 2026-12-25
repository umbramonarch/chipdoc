use crate::model::{
    DataSource, DeviceBundle, DocumentKind, ElectricalParamRow, ErrataItemSpec, ExtractedTableSpec,
    FieldSpec, OnWrite, PeripheralSpec, PinSpec, RegisterSpec, SectionOutlineSpec, SourceArtifact,
    SvdPdfDiscrepancy, SwAccess, SCHEMA_VERSION,
};
use crate::oracle::{evaluate_calibration_oracle, OracleSignals};
use std::collections::{BTreeMap, BTreeSet};

/// Parsed CMSIS-SVD device data ready to merge with PDF extraction.
#[derive(Debug, Clone)]
pub struct SvdDeviceData {
    pub device_name: String,
    pub vendor: Option<String>,
    pub artifact: SourceArtifact,
    pub peripherals: Vec<PeripheralSpec>,
}

/// Parsed PDFium extraction data for one PDF document.
#[derive(Debug, Clone)]
pub struct PdfDeviceData {
    pub artifact: SourceArtifact,
    pub doc_kind: DocumentKind,
    pub registers: Vec<RegisterSpec>,
    pub pins: Vec<PinSpec>,
    pub electrical_params: Vec<ElectricalParamRow>,
    pub tables: Vec<ExtractedTableSpec>,
    pub errata: Vec<ErrataItemSpec>,
    pub sections: Vec<SectionOutlineSpec>,
    pub visual_bitboxes_detected: usize,
    pub register_clue_lines: usize,
    pub register_summary_rows: usize,
}

/// Inputs passed to [`merge_sources`].
#[derive(Debug, Clone)]
pub struct MergeInput {
    pub device_id: String,
    pub svd: Option<SvdDeviceData>,
    pub pdfs: Vec<PdfDeviceData>,
}

/// Normalizes a hex literal (`0x4000.4000`, `400h`, `0X400`) to a lowercase canonical hex string without `0x`.
pub fn normalize_hex_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim().replace(['.', '_', ' '], "");
    let body = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .or_else(|| trimmed.strip_suffix('h'))
        .or_else(|| trimmed.strip_suffix('H'))?;
    if body.is_empty() || !body.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let parsed = u64::from_str_radix(body, 16).ok()?;
    Some(format!("{parsed:x}"))
}

/// Normalizes a hardware symbol key for vendor-neutral matching (`GPIOx_MODER` -> `MODER`, `GPIO.ICR` -> `GPIOICR`).
pub fn normalize_symbol_key(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_uppercase());
        }
    }
    out
}

fn strip_peripheral_prefix(reg_key: &str, periph_key: &str) -> String {
    let stripped = reg_key
        .strip_prefix(periph_key)
        .filter(|rest| !rest.is_empty())
        .unwrap_or(reg_key);
    let trimmed = stripped.strip_prefix('X').filter(|rest| !rest.is_empty());
    trimmed.unwrap_or(stripped).to_owned()
}

fn normalized_periph_family(periph: &str) -> String {
    let upper = normalize_symbol_key(periph);
    let stripped = upper.trim_end_matches(|c: char| c.is_ascii_digit());
    if stripped.len() == 5
        && stripped.starts_with("GPIO")
        && stripped.ends_with(|c: char| c.is_ascii_uppercase())
    {
        return String::from("GPIO");
    }
    if stripped.len() >= 2 {
        stripped.to_owned()
    } else {
        upper
    }
}

fn normalized_register_candidates(
    periph: &str,
    group_name: Option<&str>,
    reg_name: &str,
    aliases: &[String],
) -> Vec<String> {
    let p_key = normalize_symbol_key(periph);
    let p_fam = normalized_periph_family(periph);
    let g_key = group_name.map(normalize_symbol_key);
    let mut keys = BTreeSet::new();

    for candidate in std::iter::once(reg_name).chain(aliases.iter().map(String::as_str)) {
        let cleaned = candidate
            .replace("GPIOx_", "")
            .replace("TIMx_", "")
            .replace("USARTx_", "")
            .replace("SPIx_", "")
            .replace("I2Cx_", "")
            .replace("DMAx_", "");
        let k = normalize_symbol_key(&cleaned);
        if k.is_empty() {
            continue;
        }
        keys.insert(k.clone());
        let p_stripped = strip_peripheral_prefix(&k, &p_key);
        keys.insert(p_stripped.clone());
        let f_stripped = strip_peripheral_prefix(&k, &p_fam);
        keys.insert(f_stripped.clone());
        if p_fam == "TIMER" || p_fam == "WTIMER" {
            keys.insert(strip_peripheral_prefix(&k, "GPTM"));
        }
        if p_fam == "WATCHDOG" {
            keys.insert(strip_peripheral_prefix(&k, "WDT"));
        }
        if let Some(ref gk) = g_key {
            if !gk.is_empty() {
                keys.insert(strip_peripheral_prefix(&k, gk));
            }
        }
    }

    keys.into_iter().collect()
}

fn pdf_matches_svd_reg(
    svd_periph: &str,
    svd_group: Option<&str>,
    svd_reg: &RegisterSpec,
    pdf_reg: &RegisterSpec,
) -> bool {
    let svd_fam = normalized_periph_family(svd_periph);
    let svd_g = svd_group.map(normalized_periph_family);
    let pdf_fam = normalized_periph_family(&pdf_reg.peripheral);
    let periph_compatible = pdf_fam == "SYS"
        || pdf_fam == "GENERIC"
        || svd_fam == pdf_fam
        || svd_fam.starts_with(&pdf_fam)
        || pdf_fam.starts_with(&svd_fam)
        || (pdf_fam == "TIMER" && svd_fam.ends_with("TIMER"))
        || svd_g
            .as_deref()
            .is_some_and(|g| g == pdf_fam || g.starts_with(&pdf_fam) || pdf_fam.starts_with(g));

    if !periph_compatible {
        return false;
    }

    let svd_names =
        normalized_register_candidates(svd_periph, svd_group, &svd_reg.name, &svd_reg.aliases);
    let pdf_names =
        normalized_register_candidates(&pdf_reg.peripheral, None, &pdf_reg.name, &pdf_reg.aliases);

    if svd_names.iter().any(|s| pdf_names.contains(s)) {
        return true;
    }

    let svd_full = normalize_symbol_key(&format!("{svd_fam}{}", svd_reg.name));
    let pdf_full = normalize_symbol_key(&format!("{pdf_fam}{}", pdf_reg.name));
    let pdf_raw = normalize_symbol_key(&pdf_reg.name);
    if svd_full == pdf_raw || svd_full == pdf_full {
        return true;
    }

    false
}

fn merge_field_from_pdf(svd_field: &mut FieldSpec, pdf_field: &FieldSpec) {
    svd_field.source = DataSource::Merged;
    if svd_field.pdf_page.is_none() {
        svd_field.pdf_page = pdf_field.pdf_page;
    }
    if svd_field.description.trim().is_empty() && !pdf_field.description.trim().is_empty() {
        svd_field.description = pdf_field.description.clone();
    }
    if svd_field.on_write == OnWrite::None && pdf_field.on_write != OnWrite::None {
        svd_field.on_write = pdf_field.on_write;
    }
}

fn merge_register_pair(
    svd_periph: &str,
    svd_reg: &mut RegisterSpec,
    pdf_reg: &RegisterSpec,
    discrepancies: &mut Vec<SvdPdfDiscrepancy>,
) {
    let first_merge = svd_reg.source != DataSource::Merged;
    svd_reg.source = DataSource::Merged;
    if svd_reg.pdf_page.is_none() {
        svd_reg.pdf_page = pdf_reg.pdf_page;
    }
    if svd_reg.description.trim().is_empty() && !pdf_reg.description.trim().is_empty() {
        svd_reg.description = pdf_reg.description.clone();
    }
    if svd_reg.on_write == OnWrite::None && pdf_reg.on_write != OnWrite::None {
        svd_reg.on_write = pdf_reg.on_write;
    }

    if first_merge && pdf_reg.offset != 0 && pdf_reg.offset != svd_reg.offset {
        discrepancies.push(SvdPdfDiscrepancy {
            peripheral: svd_periph.to_owned(),
            register: svd_reg.name.clone(),
            kind: "offset_mismatch".to_owned(),
            svd_value: format!("0x{:x}", svd_reg.offset),
            pdf_value: format!("0x{:x}", pdf_reg.offset),
            pdf_page: pdf_reg.pdf_page,
        });
    }

    if first_merge {
        if let (Some(svd_rst), Some(pdf_rst)) = (svd_reg.reset_value, pdf_reg.reset_value) {
            if svd_rst != pdf_rst {
                discrepancies.push(SvdPdfDiscrepancy {
                    peripheral: svd_periph.to_owned(),
                    register: svd_reg.name.clone(),
                    kind: "reset_mismatch".to_owned(),
                    svd_value: format!("0x{svd_rst:x}"),
                    pdf_value: format!("0x{pdf_rst:x}"),
                    pdf_page: pdf_reg.pdf_page,
                });
            }
        }
    }

    for pdf_field in &pdf_reg.fields {
        let pdf_fkey = normalize_symbol_key(&pdf_field.name);
        if let Some(svd_field) = svd_reg.fields.iter_mut().find(|f| {
            normalize_symbol_key(&f.name) == pdf_fkey
                || (f.lsb == pdf_field.lsb && f.msb == pdf_field.msb)
        }) {
            merge_field_from_pdf(svd_field, pdf_field);
        }
    }

    if svd_reg.on_write == OnWrite::None
        && svd_reg.fields.iter().any(|f| f.on_write == OnWrite::Woclr)
    {
        svd_reg.on_write = OnWrite::Woclr;
    }
    if svd_reg.sw_access == SwAccess::Ro
        && svd_reg.fields.iter().any(|f| f.sw_access != SwAccess::Ro)
    {
        svd_reg.sw_access = SwAccess::Rw;
    }
}

fn group_pdf_registers_into_peripherals(pdf_regs: Vec<RegisterSpec>) -> Vec<PeripheralSpec> {
    let mut grouped: BTreeMap<String, Vec<RegisterSpec>> = BTreeMap::new();
    for reg in pdf_regs {
        let key = if reg.peripheral.trim().is_empty() {
            "DEVICE".to_owned()
        } else {
            reg.peripheral.clone()
        };
        grouped.entry(key).or_default().push(reg);
    }
    grouped
        .into_iter()
        .map(|(name, mut regs)| {
            regs.sort_by_key(|r| (r.offset, r.name.clone()));
            let pdf_page = regs.iter().filter_map(|r| r.pdf_page).min();
            PeripheralSpec {
                name,
                group_name: None,
                base_addr: 0,
                description: String::new(),
                source: DataSource::Pdf,
                pdf_page,
                errata_refs: Vec::new(),
                registers: regs,
            }
        })
        .collect()
}

fn attach_errata_refs(
    peripherals: &mut [PeripheralSpec],
    pins: &mut [PinSpec],
    errata: &[ErrataItemSpec],
) {
    if errata.is_empty() {
        return;
    }
    for item in errata {
        let affected_periphs: Vec<String> = item
            .affected_peripherals
            .iter()
            .map(|p| normalize_symbol_key(p))
            .filter(|s| !s.is_empty())
            .collect();
        let affected_regs: Vec<String> = item
            .affected_registers
            .iter()
            .map(|r| normalize_symbol_key(r))
            .filter(|s| !s.is_empty())
            .collect();

        for periph in peripherals.iter_mut() {
            let p_key = normalize_symbol_key(&periph.name);
            let p_fam = normalized_periph_family(&periph.name);
            let periph_hit = affected_periphs
                .iter()
                .any(|ap| ap == &p_key || ap == &p_fam);
            if periph_hit && !periph.errata_refs.contains(&item.errata_id) {
                periph.errata_refs.push(item.errata_id.clone());
            }

            for reg in &mut periph.registers {
                let r_key = normalize_symbol_key(&reg.name);
                let reg_hit = affected_regs
                    .iter()
                    .any(|ar| ar == &r_key || r_key.ends_with(ar));
                if (periph_hit || reg_hit) && !reg.errata_refs.contains(&item.errata_id) {
                    reg.errata_refs.push(item.errata_id.clone());
                }
                if reg_hit {
                    for field in &mut reg.fields {
                        if !field.errata_refs.contains(&item.errata_id) {
                            field.errata_refs.push(item.errata_id.clone());
                        }
                    }
                }
            }
        }

        for pin in pins.iter_mut() {
            let pin_key = normalize_symbol_key(&pin.pin_name);
            let pin_hit = affected_regs.iter().any(|ar| ar == &pin_key);
            if pin_hit && !pin.errata_refs.contains(&item.errata_id) {
                pin.errata_refs.push(item.errata_id.clone());
            }
        }
    }
}

/// Deterministically merges an optional CMSIS-SVD device with zero or more extracted PDF documents,
/// links errata references, and computes the fail-closed calibration oracle report.
pub fn merge_sources(input: MergeInput) -> DeviceBundle {
    let mut artifacts = Vec::new();
    let mut all_pdf_regs = Vec::new();
    let mut pins = Vec::new();
    let mut electrical_params = Vec::new();
    let mut tables = Vec::new();
    let mut errata = Vec::new();
    let mut sections = Vec::new();
    let mut signals = OracleSignals::default();

    let (has_svd, device_name, vendor, mut peripherals, svd_reg_count) = match input.svd {
        Some(svd) => {
            artifacts.push(svd.artifact);
            let count: usize = svd.peripherals.iter().map(|p| p.registers.len()).sum();
            (true, svd.device_name, svd.vendor, svd.peripherals, count)
        }
        None => (false, input.device_id.clone(), None, Vec::new(), 0),
    };

    for pdf in input.pdfs {
        signals.total_pdf_pages += pdf.artifact.page_count.unwrap_or(0);
        if matches!(pdf.doc_kind, DocumentKind::Trm) {
            signals.has_trm_pdf = true;
        }
        if matches!(pdf.doc_kind, DocumentKind::SensorDatasheet) {
            signals.is_sensor_datasheet = true;
        }
        signals.visual_bitboxes_detected += pdf.visual_bitboxes_detected;
        signals.register_clue_lines += pdf.register_clue_lines;
        signals.register_summary_rows += pdf.register_summary_rows;
        artifacts.push(pdf.artifact);
        all_pdf_regs.extend(pdf.registers);
        pins.extend(pdf.pins);
        electrical_params.extend(pdf.electrical_params);
        tables.extend(pdf.tables);
        errata.extend(pdf.errata);
        sections.extend(pdf.sections);
    }

    let pdf_reg_count = all_pdf_regs.len();
    let mut discrepancies = Vec::new();

    if has_svd {
        let mut matched_pdf_indices = vec![false; all_pdf_regs.len()];
        for periph in &mut peripherals {
            let periph_pdf_page = merge_peripheral_registers(
                periph,
                &all_pdf_regs,
                &mut matched_pdf_indices,
                &mut discrepancies,
            );
            if periph_pdf_page.is_some() {
                periph.source = DataSource::Merged;
                periph.pdf_page = periph_pdf_page;
            }
        }

        let unmatched_pdf: Vec<RegisterSpec> = all_pdf_regs
            .into_iter()
            .enumerate()
            .filter_map(|(idx, reg)| (!matched_pdf_indices[idx]).then_some(reg))
            .collect();
        if !unmatched_pdf.is_empty() {
            let extra_periphs = group_pdf_registers_into_peripherals(unmatched_pdf);
            peripherals.extend(extra_periphs);
        }
    } else {
        peripherals = group_pdf_registers_into_peripherals(all_pdf_regs);
    }

    attach_errata_refs(&mut peripherals, &mut pins, &errata);

    signals.has_svd = has_svd;
    signals.svd_registers = svd_reg_count;
    signals.pdf_registers = pdf_reg_count;

    let calibration = evaluate_calibration_oracle(
        &peripherals,
        &pins,
        &electrical_params,
        &tables,
        &errata,
        discrepancies,
        &signals,
    );

    DeviceBundle {
        schema_version: SCHEMA_VERSION,
        device_id: input.device_id,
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
    }
}

fn merge_peripheral_registers(
    periph: &mut PeripheralSpec,
    all_pdf_regs: &[RegisterSpec],
    matched_pdf_indices: &mut [bool],
    discrepancies: &mut Vec<SvdPdfDiscrepancy>,
) -> Option<usize> {
    let p_name = periph.name.clone();
    let p_group = periph.group_name.clone();
    let mut claimed_in_periph = vec![false; all_pdf_regs.len()];
    let mut exact_matched = vec![false; periph.registers.len()];
    let mut periph_pdf_page: Option<usize> = None;

    for (r_idx, svd_reg) in periph.registers.iter_mut().enumerate() {
        for (idx, pdf_reg) in all_pdf_regs.iter().enumerate() {
            if pdf_reg.offset == svd_reg.offset
                && pdf_matches_svd_reg(&p_name, p_group.as_deref(), svd_reg, pdf_reg)
            {
                claimed_in_periph[idx] = true;
                exact_matched[r_idx] = true;
                matched_pdf_indices[idx] = true;
                merge_register_pair(&p_name, svd_reg, pdf_reg, discrepancies);
                if periph_pdf_page.is_none() {
                    periph_pdf_page = pdf_reg.pdf_page;
                }
            }
        }
    }

    for (r_idx, svd_reg) in periph.registers.iter_mut().enumerate() {
        if exact_matched[r_idx] {
            continue;
        }
        for (idx, pdf_reg) in all_pdf_regs.iter().enumerate() {
            if !claimed_in_periph[idx]
                && pdf_matches_svd_reg(&p_name, p_group.as_deref(), svd_reg, pdf_reg)
            {
                matched_pdf_indices[idx] = true;
                merge_register_pair(&p_name, svd_reg, pdf_reg, discrepancies);
                if periph_pdf_page.is_none() {
                    periph_pdf_page = pdf_reg.pdf_page;
                }
            }
        }
    }

    periph_pdf_page
}
