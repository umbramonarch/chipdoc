use crate::model::{
    CalibrationMetrics, CalibrationReport, CalibrationVerdict, DataSource, ElectricalParamRow,
    ErrataItemSpec, ExtractedTableSpec, OnWrite, PeripheralSpec, PinSpec, SvdPdfDiscrepancy,
};

/// Auxiliary extraction signals passed into the calibration oracle.
#[derive(Debug, Clone, Default)]
pub struct OracleSignals {
    pub has_svd: bool,
    pub has_trm_pdf: bool,
    pub is_sensor_datasheet: bool,
    pub total_pdf_pages: usize,
    pub svd_registers: usize,
    pub pdf_registers: usize,
    pub visual_bitboxes_detected: usize,
    pub register_clue_lines: usize,
    pub register_summary_rows: usize,
}

fn is_synthetic_header_table(table: &ExtractedTableSpec) -> bool {
    table
        .headers
        .iter()
        .filter(|h| {
            h.strip_prefix("Col ")
                .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
        })
        .count()
        >= 2
}

fn collect_calibration_metrics(
    peripherals: &[PeripheralSpec],
    pins: &[PinSpec],
    electrical_params: &[ElectricalParamRow],
    tables: &[ExtractedTableSpec],
    errata: &[ErrataItemSpec],
    discrepancy_count: usize,
    signals: &OracleSignals,
) -> (CalibrationMetrics, usize, usize, usize, usize, usize) {
    let mut total_registers = 0usize;
    let mut merged_registers = 0usize;
    let mut total_fields = 0usize;
    let mut registers_with_pdf_page = 0usize;
    let mut invalid_field_ranges = 0usize;
    let mut empty_registers = 0usize;
    let mut woclr_fields = 0usize;

    for periph in peripherals {
        for reg in &periph.registers {
            total_registers += 1;
            if reg.source == DataSource::Merged {
                merged_registers += 1;
            }
            if reg.pdf_page.is_some() {
                registers_with_pdf_page += 1;
            }
            if reg.fields.is_empty() {
                empty_registers += 1;
            }
            for field in &reg.fields {
                total_fields += 1;
                if field.on_write == OnWrite::Woclr {
                    woclr_fields += 1;
                }
                if field.lsb > field.msb || u16::from(field.msb) >= reg.width_bits.max(1) {
                    invalid_field_ranges += 1;
                }
            }
        }
    }

    let effective_pdf_regs = if signals.has_svd {
        signals.pdf_registers
    } else {
        total_registers
    };
    let registers_per_page = if signals.total_pdf_pages > 0 {
        effective_pdf_regs as f64 / signals.total_pdf_pages as f64
    } else {
        0.0
    };
    let synthetic_header_tables = tables
        .iter()
        .filter(|t| is_synthetic_header_table(t))
        .count();

    let metrics = CalibrationMetrics {
        has_svd: signals.has_svd,
        pdf_pages: signals.total_pdf_pages,
        svd_registers: signals.svd_registers,
        pdf_registers: effective_pdf_regs,
        merged_registers,
        total_registers,
        total_fields,
        registers_with_pdf_page,
        registers_per_page,
        visual_bitboxes_detected: signals.visual_bitboxes_detected,
        register_clue_lines: signals.register_clue_lines,
        register_summary_rows: signals.register_summary_rows,
        tables_extracted: tables.len(),
        synthetic_header_tables,
        pins_extracted: pins.len(),
        electrical_rows: electrical_params.len(),
        errata_items: errata.len(),
        discrepancy_count,
        invalid_field_ranges,
        empty_registers,
        woclr_fields,
    };

    (
        metrics,
        effective_pdf_regs,
        merged_registers,
        synthetic_header_tables,
        invalid_field_ranges,
        empty_registers,
    )
}

/// Evaluates SVD-vs-PDF agreement, register density, bitbox coverage, table header health,
/// and bitfield integrity. Refuses false 100/100 scores whenever evidence diverges or is sparse.
pub fn evaluate_calibration_oracle(
    peripherals: &[PeripheralSpec],
    pins: &[PinSpec],
    electrical_params: &[ElectricalParamRow],
    tables: &[ExtractedTableSpec],
    errata: &[ErrataItemSpec],
    discrepancies: Vec<SvdPdfDiscrepancy>,
    signals: &OracleSignals,
) -> CalibrationReport {
    let (
        metrics,
        effective_pdf_regs,
        merged_registers,
        synthetic_header_tables,
        invalid_field_ranges,
        empty_registers,
    ) = collect_calibration_metrics(
        peripherals,
        pins,
        electrical_params,
        tables,
        errata,
        discrepancies.len(),
        signals,
    );
    let total_registers = metrics.total_registers;
    let registers_per_page = metrics.registers_per_page;

    let mut score: i32 = 100;
    let mut cap: i32 = 100;
    let mut reasons = Vec::new();
    let mut failed = false;

    if !discrepancies.is_empty() {
        let ratio = discrepancies.len() as f64 / signals.svd_registers.max(1) as f64;
        score -= (discrepancies.len() as i32 * 5).clamp(10, 40);
        cap = cap.min(85);
        reasons.push(format!(
            "SVD-vs-PDF discrepancies detected: {} ({:.1}% of SVD registers)",
            discrepancies.len(),
            ratio * 100.0
        ));
        if ratio > 0.05 {
            failed = true;
            cap = cap.min(60);
        }
    }

    if signals.has_svd
        && signals.has_trm_pdf
        && signals.total_pdf_pages >= 200
        && signals.svd_registers > 0
    {
        let match_ratio = merged_registers as f64 / signals.svd_registers as f64;
        if match_ratio < 0.50 {
            score -= 20;
            cap = cap.min(80);
            reasons.push(format!(
                "Low SVD-to-PDF citation match: {}/{} ({:.1}%) registers linked to PDF pages",
                merged_registers,
                signals.svd_registers,
                match_ratio * 100.0
            ));
        } else if match_ratio < 0.85 {
            score -= 6;
            cap = cap.min(94);
            reasons.push(format!(
                "Partial SVD-to-PDF citation match: {}/{} ({:.1}%) registers linked to PDF pages",
                merged_registers,
                signals.svd_registers,
                match_ratio * 100.0
            ));
        }
    }

    if !signals.has_svd
        && signals.total_pdf_pages >= 200
        && (signals.register_clue_lines > 0 || signals.visual_bitboxes_detected >= 10)
        && registers_per_page < 0.15
    {
        failed = true;
        score -= 65;
        cap = cap.min(35);
        reasons.push(format!(
            "PDF-only MCU manual density too low: {:.3} registers/page ({} regs across {} pages)",
            registers_per_page, effective_pdf_regs, signals.total_pdf_pages
        ));
    }

    if signals.visual_bitboxes_detected >= 10
        && effective_pdf_regs.saturating_mul(4) < signals.visual_bitboxes_detected
    {
        failed = true;
        score -= 60;
        cap = cap.min(40);
        reasons.push(format!(
            "Visual bitbox coverage deficit: {} bitboxes detected but only {} PDF registers extracted",
            signals.visual_bitboxes_detected, effective_pdf_regs
        ));
    }

    if (signals.register_clue_lines > 0 || signals.register_summary_rows > 0)
        && effective_pdf_regs < (signals.register_summary_rows / 2).max(1)
    {
        failed = true;
        score -= 65;
        cap = cap.min(35);
        reasons.push(format!(
            "Register clues present ({} clue lines, {} summary rows) but only {} PDF registers extracted",
            signals.register_clue_lines, signals.register_summary_rows, effective_pdf_regs
        ));
    }

    if signals.is_sensor_datasheet && !signals.has_svd && total_registers == 0 {
        failed = true;
        score -= 65;
        cap = cap.min(35);
        reasons.push("Sensor datasheet extracted 0 registers".to_owned());
    }

    if !tables.is_empty() && synthetic_header_tables * 100 > tables.len() * 15 {
        let penalty = if synthetic_header_tables * 100 > tables.len() * 40 {
            20
        } else {
            10
        };
        score -= penalty;
        cap = cap.min(89);
        reasons.push(format!(
            "Synthetic 'Col N' placeholder headers in {}/{} tables",
            synthetic_header_tables,
            tables.len()
        ));
    }

    if invalid_field_ranges > 0 {
        failed = true;
        score -= (invalid_field_ranges as i32 * 5).clamp(10, 40);
        cap = cap.min(60);
        reasons.push(format!(
            "Invalid bitfield ranges detected: {invalid_field_ranges}"
        ));
    }

    if total_registers > 0 && empty_registers * 100 > total_registers * 25 {
        score -= 10;
        cap = cap.min(89);
        reasons.push(format!(
            "Registers without parsed bitfields: {empty_registers}/{total_registers}"
        ));
    }

    if total_registers == 0 && !signals.has_svd && signals.total_pdf_pages > 0 {
        failed = true;
        cap = cap.min(35);
        score = score.min(35);
        if reasons.is_empty() {
            reasons.push("No registers extracted from PDF manual".to_owned());
        }
    }

    let final_score = score.min(cap).clamp(0, 100) as u8;
    let verdict = if failed || final_score < 60 {
        CalibrationVerdict::FailedCalibration
    } else if final_score < 90 || !reasons.is_empty() {
        CalibrationVerdict::Degraded
    } else {
        CalibrationVerdict::Verified
    };

    CalibrationReport {
        verdict,
        score: final_score,
        metrics,
        discrepancies,
        reasons,
    }
}
