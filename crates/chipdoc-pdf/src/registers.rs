use crate::cleaner::assemble_text_lines;
use crate::model::{RawPageData, TextLine};
use crate::PdfExtractError;
use chipdoc_contracts::{
    compile_regex, normalize_hex_key, parse_access_semantics, DataSource, ExtractedTableSpec,
    FieldSpec, OnWrite, RegisterSpec, SectionOutlineSpec, SwAccess, TableCategory,
};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};

/// Counts visual register bit-box diagrams, structural register clue lines, and summary-map rows
/// so the calibration oracle refuses false 100/100 scores when extraction misses registers.
pub fn count_register_clues_and_bitboxes(
    pages: &[RawPageData],
    tables: &[ExtractedTableSpec],
) -> Result<(usize, usize, usize), PdfExtractError> {
    let re_bit_hdr = compile_regex(
        r"^(?:(?i:bits?)\s+)?(?:31\s+30\s+29\s+28|23\s+22\s+21\s+20|15\s+14\s+13\s+12|7\s+6\s+5\s+4(?:\s+3\s+2\s+1\s+0)?|0\s+1\s+2\s+3)",
    )?;
    let re_clue = compile_regex(
        r"(?i)(?:^offset\s*[:=]\s*(?:0x[0-9a-f.]+|[0-9a-f]+h)|^address\s+offset\s*[:=]\s*0x[0-9a-f.]+|^register\s+\d+\s*:|^\d+(?:\.\d+){1,5}\s+[A-Z0-9_]+\s*\(\s*offset\s*=|\bregister\s+0x[0-9a-f]{2}\b|\bregister\s*\([0-9a-f]{2}h\))",
    )?;

    let mut bitboxes = 0usize;
    let mut clue_lines = 0usize;
    for page in pages {
        let lines = assemble_text_lines(&page.spans, 2.5);
        let dot_leaders = lines.iter().filter(|l| l.text.contains("...")).count();
        if dot_leaders >= 5 {
            continue;
        }
        for line in &lines {
            if re_bit_hdr.is_match(&line.text) {
                bitboxes += 1;
            }
            if re_clue.is_match(&line.text) {
                clue_lines += 1;
            }
        }
    }

    let mut summary_rows = 0usize;
    for tb in tables {
        if tb.category == TableCategory::RegisterMap
            || (tb.headers.iter().any(|h| h.eq_ignore_ascii_case("bit7"))
                && tb.headers.iter().any(|h| h.eq_ignore_ascii_case("bit0")))
        {
            summary_rows += tb.rows.len();
        }
    }

    Ok((bitboxes, clue_lines, summary_rows))
}

/// Extracts registers and bitfields across all 4 vendor-neutral manual layouts:
/// TI/MSPM0 inline headings, STM32 headings with `Address offset:`, TI TM4C `Register N:` +
/// borderless field tables, Bosch 8-bit memory-map grids, and TI sensor transposed `D15..D0` tables.
pub fn extract_registers_from_pages(
    pages: &[RawPageData],
    tables: &[ExtractedTableSpec],
    sections: &[SectionOutlineSpec],
) -> Result<Vec<RegisterSpec>, PdfExtractError> {
    let mut registers = Vec::new();
    let mut seen_keys: BTreeSet<(String, String, u64)> = BTreeSet::new();

    extract_trm_and_tm4c_registers(pages, tables, sections, &mut registers, &mut seen_keys)?;
    extract_ti_trm_table_registers(tables, sections, &mut registers, &mut seen_keys)?;
    extract_ti_sensor_summary_registers(tables, &mut registers, &mut seen_keys)?;
    extract_sensor_grid_registers(tables, &mut registers, &mut seen_keys)?;
    extract_sensor_heading_registers(pages, tables, &mut registers, &mut seen_keys)?;

    Ok(registers)
}

fn push_unique_register(
    reg: RegisterSpec,
    out: &mut Vec<RegisterSpec>,
    seen: &mut BTreeSet<(String, String, u64)>,
) {
    let key = (
        reg.peripheral.to_ascii_uppercase(),
        reg.name.to_ascii_uppercase(),
        reg.offset,
    );
    if seen.insert(key) {
        out.push(reg);
    }
}

fn infer_peripheral_for_page(page: usize, sections: &[SectionOutlineSpec]) -> String {
    let mut best_level = usize::MAX;
    let mut best = String::from("SYS");
    for sec in sections {
        if sec.start_page <= page && page <= sec.end_page {
            if sec.title.starts_with("Register ")
                || sec.title.eq_ignore_ascii_case("Register Descriptions")
                || sec.title.eq_ignore_ascii_case("Register Map")
            {
                continue;
            }
            let candidate = infer_peripheral_token(&sec.title);
            if candidate != "SYS" && sec.level <= best_level {
                best_level = sec.level;
                best = candidate;
            }
        }
    }
    best
}

fn infer_peripheral_token(title: &str) -> String {
    if let (Some(open), Some(close)) = (title.rfind('('), title.rfind(')')) {
        if close > open + 1 {
            let inner = title[open + 1..close].trim();
            if inner.len() >= 2
                && inner.len() <= 16
                && inner.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                let up = inner.to_ascii_uppercase();
                return up.trim_end_matches('S').to_owned();
            }
        }
    }
    let low = title.to_ascii_lowercase();
    if low.contains("system control") {
        return String::from("SYSCTL");
    }
    if low.contains("hibernation") {
        return String::from("HIB");
    }
    if low.contains("internal memory") || low.contains("flash") {
        return String::from("FLASH");
    }
    if low.contains("general-purpose timer") {
        return String::from("TIMER");
    }
    if low.contains("watchdog") {
        return String::from("WATCHDOG");
    }
    if low.contains("analog comparator") {
        return String::from("COMP");
    }
    if low.contains("direct memory access") {
        return String::from("UDMA");
    }
    for word in title.split_whitespace() {
        let clean = word.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_');
        if clean.len() >= 3
            && clean.len() <= 12
            && clean
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            && clean.chars().any(|c| c.is_ascii_uppercase())
            && !matches!(clean, "THE" | "AND" | "FOR" | "MAP" | "ALL" | "POR")
        {
            return clean.to_owned();
        }
    }
    String::from("SYS")
}

fn extract_trm_and_tm4c_registers(
    pages: &[RawPageData],
    tables: &[ExtractedTableSpec],
    sections: &[SectionOutlineSpec],
    out: &mut Vec<RegisterSpec>,
    seen: &mut BTreeSet<(String, String, u64)>,
) -> Result<(), PdfExtractError> {
    let re_inline = compile_regex(
        r"^(?:\d+(?:\.\d+){1,5}\s+)?([A-Z][A-Za-z0-9_]{1,28})(?:\s+Register)?\s*\(\s*Offset\s*=\s*([0-9A-Fa-fxhXH.]+)\s*\)(?:\s*\[\s*[Rr]eset\s*=\s*([0-9A-Fa-fxhXH.]+)\s*\])?",
    )?;
    let re_tm4c = compile_regex(
        r"^Register\s+\d+\s*:\s*[^\(]+\(([A-Za-z0-9_]+)\)\s*,\s*offset\s+(0x[0-9A-Fa-f.]+|[0-9A-Fa-f]+h)",
    )?;
    let re_stm =
        compile_regex(r"^(?:\d+(?:\.\d+){1,5}\s+)?.+?\(\s*([A-Z][A-Za-z0-9_x]{2,28})\s*\)\s*$")?;
    let re_addr_off = compile_regex(
        r"(?i)(?:Address\s+offset|Offset)\s*[:=]?\s*(0x[0-9A-Fa-f]{1,4}(?:\s+[0-9A-Fa-f]{4})*|0x[0-9A-Fa-f.]+|[0-9A-Fa-f]+h)",
    )?;
    let re_reset = compile_regex(
        r"(?i)(?:Reset\s+value|reset)\s*[:=]?\s*(0x[0-9A-Fa-f]{1,4}(?:\s+[0-9A-Fa-f]{4})+|[0-9A-Fa-f]+h|0x[0-9A-Fa-f._xX]+)",
    )?;
    let re_type_acc = compile_regex(r"(?i)\bType\s+(W1C|RW1C|W1S|W1T|RO|RW|WO|R/W)\b")?;
    let re_base = compile_regex(r"(?i)base\s*:\s*(0x[0-9A-Fa-f.]+)")?;
    let re_borderless_field = compile_regex(
        r"^(\d+(?::\d+)?)\s+([A-Za-z_][A-Za-z0-9_]*)\s+(W1C|RW1C|W1S|W1T|RO|RW|WO|R/W|RC_W1|rc_w1)\s+(0x[0-9A-Fa-f.]+|-|[0-9]+)\s*(.*)$",
    )?;
    let re_prose_bits = compile_regex(
        r"(?i)^Bits?\s+(\d+(?:\s*[:\-]\s*\d+)?)\s+([A-Z][A-Za-z0-9_]*)(?:\s*\(([^)]+)\))?\s*[:\-]?\s*(.*)$",
    )?;

    for page in pages {
        let lines = assemble_text_lines(&page.spans, 2.5);
        if lines.iter().filter(|l| l.text.contains("...")).count() >= 5 {
            continue;
        }
        let page_periph = infer_peripheral_for_page(page.page_number, sections);
        let page_tables: Vec<&ExtractedTableSpec> = tables
            .iter()
            .filter(|t| t.page_start <= page.page_number && page.page_number <= t.page_end)
            .collect();

        let mut i = 0;
        while i < lines.len() {
            let text = lines[i].text.trim();

            if let Some(caps) = re_tm4c.captures(text) {
                let name = caps.get(1).map(|m| m.as_str()).unwrap_or("").to_owned();
                let off_s = caps.get(2).map(|m| m.as_str()).unwrap_or("");
                if let Some(offset) = parse_hex_u64(off_s) {
                    let look_end = (i + 60).min(lines.len());
                    let look = &lines[i + 1..look_end];
                    let reset = find_regex_hex(look, &re_reset);
                    let base = find_regex_hex(look, &re_base);
                    let reg_raw_acc = look.iter().find_map(|l| {
                        re_type_acc
                            .captures(&l.text)
                            .and_then(|c| c.get(1))
                            .map(|m| m.as_str())
                    });
                    let (sw_access, on_write) = parse_access_semantics(reg_raw_acc, None, None);
                    let mut fields =
                        parse_borderless_fields(look, &re_borderless_field, page.page_number);
                    if fields.is_empty() {
                        fields = extract_fields_from_page_tables(&page_tables, page.page_number);
                    }
                    let final_ow = derive_reg_on_write(on_write, &fields);
                    let reg = RegisterSpec {
                        peripheral: page_periph.clone(),
                        name,
                        aliases: Vec::new(),
                        offset,
                        abs_addr: base.map(|b| b.saturating_add(offset)),
                        width_bits: 32,
                        reset_value: reset,
                        sw_access,
                        on_write: final_ow,
                        description: text.to_owned(),
                        source: DataSource::Pdf,
                        pdf_page: Some(page.page_number),
                        errata_refs: Vec::new(),
                        fields,
                    };
                    push_unique_register(reg, out, seen);
                }
                i += 1;
                continue;
            }

            if let Some(caps) = re_inline.captures(text) {
                let name = caps.get(1).map(|m| m.as_str()).unwrap_or("").to_owned();
                let off_s = caps.get(2).map(|m| m.as_str()).unwrap_or("");
                if let Some(offset) = parse_hex_u64(off_s) {
                    let reset = caps.get(3).and_then(|m| parse_hex_u64(m.as_str()));
                    let fields = extract_fields_from_page_tables(&page_tables, page.page_number);
                    let (sw_access, on_write) = derive_reg_access(&fields);
                    let reg = RegisterSpec {
                        peripheral: page_periph.clone(),
                        name,
                        aliases: Vec::new(),
                        offset,
                        abs_addr: None,
                        width_bits: 32,
                        reset_value: reset,
                        sw_access,
                        on_write,
                        description: text.to_owned(),
                        source: DataSource::Pdf,
                        pdf_page: Some(page.page_number),
                        errata_refs: Vec::new(),
                        fields,
                    };
                    push_unique_register(reg, out, seen);
                }
                i += 1;
                continue;
            }

            if let Some(caps) = re_stm.captures(text) {
                let name = caps.get(1).map(|m| m.as_str()).unwrap_or("").to_owned();
                let is_chapter_echo = name.eq_ignore_ascii_case(&page_periph)
                    || (!name.contains('_') && !text.to_ascii_lowercase().contains("register"));
                if is_chapter_echo
                    || matches!(
                        name.as_str(),
                        "DMA"
                            | "GPIO"
                            | "GPIOs"
                            | "UART"
                            | "USART"
                            | "SPI"
                            | "I2C"
                            | "ADC"
                            | "PWM"
                            | "CAN"
                            | "USB"
                            | "TIM"
                            | "RCC"
                            | "PWR"
                            | "CRC"
                    )
                {
                    i += 1;
                    continue;
                }
                let look_end = (i + 12).min(lines.len());
                if let Some(offset) = find_regex_hex(&lines[i + 1..look_end], &re_addr_off) {
                    let reset = find_regex_hex(&lines[i + 1..look_end], &re_reset);
                    let field_end = (i + 48).min(lines.len());
                    let mut fields = parse_prose_fields(
                        &lines[i + 1..field_end],
                        &re_prose_bits,
                        page.page_number,
                    );
                    if fields.is_empty() {
                        fields = extract_fields_from_page_tables(&page_tables, page.page_number);
                    }
                    let (sw_access, on_write) = derive_reg_access(&fields);
                    let reg = RegisterSpec {
                        peripheral: infer_periph_from_stm_name(&name, &page_periph),
                        name,
                        aliases: Vec::new(),
                        offset,
                        abs_addr: None,
                        width_bits: 32,
                        reset_value: reset,
                        sw_access,
                        on_write,
                        description: text.to_owned(),
                        source: DataSource::Pdf,
                        pdf_page: Some(page.page_number),
                        errata_refs: Vec::new(),
                        fields,
                    };
                    push_unique_register(reg, out, seen);
                }
            }

            i += 1;
        }
    }

    Ok(())
}

fn infer_periph_from_stm_name(name: &str, fallback: &str) -> String {
    if let Some((prefix, _)) = name.split_once('_') {
        let cleaned = prefix.trim_end_matches('x');
        if cleaned.len() >= 2 && cleaned.chars().all(|c| c.is_ascii_alphanumeric()) {
            return cleaned.to_ascii_uppercase();
        }
    }
    fallback.to_owned()
}

fn extract_ti_trm_table_registers(
    tables: &[ExtractedTableSpec],
    sections: &[SectionOutlineSpec],
    out: &mut Vec<RegisterSpec>,
    seen: &mut BTreeSet<(String, String, u64)>,
) -> Result<(), PdfExtractError> {
    let re_bf_cap = compile_regex(
        r"^Table\s+(\d+)-\d+\.\s+([A-Za-z0-9_\[\].]+?)(?:\s+Register)?\s+Field\s+Descriptions\b",
    )?;
    let re_rm_cap = compile_regex(r"^Table\s+(\d+)-\d+\.\s+([A-Za-z0-9_]+)\s+Registers\b")?;

    let mut bitfield_map: BTreeMap<(String, String), (usize, Vec<FieldSpec>)> = BTreeMap::new();
    for tb in tables {
        if tb.category != TableCategory::Bitfield {
            continue;
        }
        let Some(caps) = re_bf_cap.captures(&tb.caption) else {
            continue;
        };
        let chap = caps.get(1).map(|m| m.as_str()).unwrap_or("").to_owned();
        let acro = strip_array_suffix(caps.get(2).map(|m| m.as_str()).unwrap_or(""));
        if acro.is_empty() {
            continue;
        }
        let fields = extract_fields_from_single_bitfield_table(tb);
        if !fields.is_empty() {
            bitfield_map
                .entry((chap, acro.to_ascii_uppercase()))
                .or_insert((tb.page_start, fields));
        }
    }

    for tb in tables {
        if tb.category != TableCategory::RegisterMap {
            continue;
        }
        let Some(caps) = re_rm_cap.captures(&tb.caption) else {
            continue;
        };
        let low_h: Vec<String> = tb.headers.iter().map(|h| h.to_ascii_lowercase()).collect();
        if !low_h.iter().any(|h| h.contains("acronym")) {
            continue;
        }
        let chap = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let cap_periph = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        let cleaned = clean_trm_periph_name(cap_periph);
        let periph = if cleaned == "REGISTER" || cleaned.is_empty() {
            infer_peripheral_for_page(tb.page_start, sections)
        } else {
            cleaned
        };
        let off_col = low_h
            .iter()
            .position(|h| h.contains("offset") && !h.contains("acronym"));
        let acro_col = low_h
            .iter()
            .position(|h| h.contains("acronym") && !h.contains("offset"));
        let combined_col = low_h
            .iter()
            .position(|h| h.contains("offset") && h.contains("acronym"));
        let name_col = low_h.iter().position(|h| h.contains("register name"));
        let group_col = low_h.iter().position(|h| h.contains("group"));

        for row in &tb.rows {
            let Some((offset, acronym)) =
                parse_trm_row_offset_acronym(row, off_col, acro_col, combined_col)
            else {
                continue;
            };
            let group = group_col
                .and_then(|c| row.get(c))
                .map(|g| g.split_whitespace().collect::<String>())
                .unwrap_or_default();
            let reg_name = if group.is_empty() {
                acronym.clone()
            } else {
                format!("{group}_{acronym}")
            };
            let (pdf_page, fields) = bitfield_map
                .get(&(chap.to_owned(), acronym.to_ascii_uppercase()))
                .cloned()
                .unwrap_or((tb.page_start, Vec::new()));
            let (sw_access, on_write) = derive_reg_access(&fields);
            let desc = name_col
                .and_then(|c| row.get(c))
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("{} register from {}", reg_name, tb.caption));
            push_unique_register(
                RegisterSpec {
                    peripheral: periph.clone(),
                    name: reg_name,
                    aliases: Vec::new(),
                    offset,
                    abs_addr: None,
                    width_bits: 32,
                    reset_value: None,
                    sw_access,
                    on_write,
                    description: desc,
                    source: DataSource::Pdf,
                    pdf_page: Some(pdf_page),
                    errata_refs: Vec::new(),
                    fields,
                },
                out,
                seen,
            );
        }
    }
    Ok(())
}

fn strip_array_suffix(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed.split_once('[') {
        Some((head, _)) => head.trim().to_owned(),
        None => trimmed.to_owned(),
    }
}

fn clean_trm_periph_name(raw: &str) -> String {
    let up = raw.trim().to_ascii_uppercase();
    for suffix in ["_TYPEB", "_TYPED", "_TYPEA", "_TYPEC"] {
        if let Some(stripped) = up.strip_suffix(suffix) {
            return stripped.to_owned();
        }
    }
    up.trim_end_matches('X').to_owned()
}

fn parse_trm_row_offset_acronym(
    row: &[String],
    off_col: Option<usize>,
    acro_col: Option<usize>,
    combined_col: Option<usize>,
) -> Option<(u64, String)> {
    if let (Some(oc), Some(ac)) = (off_col, acro_col) {
        let off_raw = row.get(oc)?;
        let acro_raw = row.get(ac)?;
        let lead = off_raw.split('+').next()?.trim();
        let offset = parse_hex_u64(lead)?;
        let acronym = strip_array_suffix(acro_raw);
        if acronym.is_empty() {
            return None;
        }
        return Some((offset, acronym));
    }
    let cc = combined_col?;
    let cell = row.get(cc)?.trim();
    let last_tok = cell.split_whitespace().last()?;
    let acronym = strip_array_suffix(last_tok);
    if acronym.is_empty() {
        return None;
    }
    let prefix = cell.strip_suffix(last_tok)?.trim();
    let lead = prefix.split('+').next()?.trim();
    let offset = parse_hex_u64(lead)?;
    Some((offset, acronym))
}

fn extract_fields_from_single_bitfield_table(tb: &ExtractedTableSpec) -> Vec<FieldSpec> {
    let low_h: Vec<String> = tb.headers.iter().map(|h| h.to_ascii_lowercase()).collect();
    let bit_col = low_h.iter().position(|h| h.contains("bit"));
    let name_col = low_h
        .iter()
        .position(|h| h.contains("field") || h.contains("name"));
    let acc_col = low_h
        .iter()
        .position(|h| h.contains("type") || h.contains("access"));
    let rst_col = low_h.iter().position(|h| h.contains("reset"));
    let desc_col = low_h.iter().position(|h| h.contains("desc"));

    let (Some(bc), Some(nc)) = (bit_col, name_col) else {
        return Vec::new();
    };
    let mut fields = Vec::new();
    for row in &tb.rows {
        let Some(bit_s) = row.get(bc) else {
            continue;
        };
        let Some((lsb, msb)) = parse_bit_span(bit_s) else {
            continue;
        };
        let name = row.get(nc).map(|s| s.trim()).unwrap_or("");
        if name.is_empty() || name.eq_ignore_ascii_case("reserved") {
            continue;
        }
        let raw_acc = acc_col.and_then(|c| row.get(c)).map(String::as_str);
        let rst = rst_col
            .and_then(|c| row.get(c))
            .and_then(|s| parse_hex_u64(s));
        let desc = desc_col
            .and_then(|c| row.get(c))
            .cloned()
            .unwrap_or_default();
        let (sw_access, on_write) = parse_access_semantics(raw_acc, None, Some(&desc));
        fields.push(FieldSpec {
            name: name.to_owned(),
            lsb,
            msb,
            sw_access,
            on_write,
            reset_value: rst,
            description: desc,
            source: DataSource::Pdf,
            pdf_page: Some(tb.page_start),
            enumerated_values: Vec::new(),
            errata_refs: Vec::new(),
        });
    }
    fields
}

fn extract_ti_sensor_summary_registers(
    tables: &[ExtractedTableSpec],
    out: &mut Vec<RegisterSpec>,
    seen: &mut BTreeSet<(String, String, u64)>,
) -> Result<(), PdfExtractError> {
    let re_reg_name = compile_regex(r"^([A-Za-z0-9/ _-]+?Register)\b")?;
    let re_hex_rst = compile_regex(r"\b([0-9A-Fa-f]{4})\b")?;
    for tb in tables {
        if tb.category != TableCategory::RegisterMap {
            continue;
        }
        if !tb.caption.to_ascii_lowercase().contains("summary") {
            continue;
        }
        for row in &tb.rows {
            if row.len() < 4 {
                continue;
            }
            let Some(offset) = parse_hex_u64(&row[0]) else {
                continue;
            };
            let name_cell = row[1].trim();
            let raw_name = re_reg_name
                .captures(name_cell)
                .and_then(|c| c.get(1))
                .map(|m| m.as_str().trim())
                .unwrap_or(name_cell);
            let mnemonic = sanitize_mnemonic(raw_name);
            if mnemonic.is_empty() {
                continue;
            }
            let reset = row
                .get(2)
                .and_then(|s| re_hex_rst.captures_iter(s).last())
                .and_then(|c| c.get(1))
                .and_then(|m| u64::from_str_radix(m.as_str(), 16).ok());
            let raw_acc = row.last().map(String::as_str);
            let (sw_access, on_write) = parse_access_semantics(raw_acc, None, None);
            push_unique_register(
                RegisterSpec {
                    peripheral: "SENSOR".to_owned(),
                    name: mnemonic,
                    aliases: vec![raw_name.to_owned()],
                    offset,
                    abs_addr: None,
                    width_bits: 16,
                    reset_value: reset,
                    sw_access,
                    on_write,
                    description: name_cell.to_owned(),
                    source: DataSource::Pdf,
                    pdf_page: Some(tb.page_start),
                    errata_refs: Vec::new(),
                    fields: Vec::new(),
                },
                out,
                seen,
            );
        }
    }
    Ok(())
}

fn parse_merged_bit_cell(cell: &str, reset: Option<u64>, page: usize) -> Vec<FieldSpec> {
    let Ok(re_tok) = compile_regex(r"([A-Za-z_][A-Za-z0-9_]*)\s*[\[<](\d+)(?::(\d+))?[\]>]") else {
        return Vec::new();
    };
    let mut parsed: Vec<(String, u8, bool)> = Vec::new();
    for caps in re_tok.captures_iter(cell) {
        let fname = caps.get(1).map(|m| m.as_str()).unwrap_or("").to_owned();
        let hi = caps
            .get(2)
            .and_then(|m| m.as_str().parse::<u8>().ok())
            .unwrap_or(0);
        let lo = caps
            .get(3)
            .and_then(|m| m.as_str().parse::<u8>().ok())
            .unwrap_or(hi);
        let is_angle = caps.get(0).is_some_and(|m| m.as_str().contains('<'));
        let width = hi.saturating_sub(lo).saturating_add(1).clamp(1, 8);
        parsed.push((fname, width, is_angle));
    }
    let mut cursor = 8u8;
    let mut fields = Vec::new();
    for (fname, width, is_angle) in parsed {
        let (lsb, msb) = if is_angle {
            let msb = 7u8;
            let lsb = msb.saturating_sub(width.saturating_sub(1));
            (lsb, msb)
        } else {
            let msb = cursor.saturating_sub(1).min(7);
            let lsb = msb.saturating_sub(width.saturating_sub(1));
            cursor = lsb;
            (lsb, msb)
        };
        let mask = if width >= 8 {
            0xFF
        } else {
            (1u64 << width).saturating_sub(1)
        };
        fields.push(FieldSpec {
            name: fname,
            lsb,
            msb,
            sw_access: SwAccess::Rw,
            on_write: OnWrite::None,
            reset_value: reset.map(|r| (r >> lsb) & mask),
            description: String::new(),
            source: DataSource::Pdf,
            pdf_page: Some(page),
            enumerated_values: Vec::new(),
            errata_refs: Vec::new(),
        });
    }
    fields
}

fn extract_sensor_grid_registers(
    tables: &[ExtractedTableSpec],
    out: &mut Vec<RegisterSpec>,
    seen: &mut BTreeSet<(String, String, u64)>,
) -> Result<(), PdfExtractError> {
    let re_field = compile_regex(r"([A-Za-z_][A-Za-z0-9_]*)\s*[\[<](\d+)(?::(\d+))?[\]>]")?;
    for tb in tables {
        let Some(bit7_col) = tb
            .headers
            .iter()
            .position(|h| h.to_ascii_lowercase().contains("bit7"))
        else {
            continue;
        };
        let Some(bit0_col) = tb
            .headers
            .iter()
            .position(|h| h.to_ascii_lowercase().contains("bit0"))
        else {
            continue;
        };
        if bit0_col < bit7_col {
            continue;
        }
        let reset_col = tb
            .headers
            .iter()
            .position(|h| h.to_ascii_lowercase().contains("reset"));
        for row in &tb.rows {
            if row.len() < 3 {
                continue;
            }
            let reg_name = row[0].trim();
            if reg_name.is_empty()
                || reg_name.contains("..")
                || reg_name.eq_ignore_ascii_case("registers:")
            {
                continue;
            }
            let Some(offset) = parse_hex_u64(&row[1]) else {
                continue;
            };
            let reset = reset_col
                .and_then(|c| row.get(c))
                .or_else(|| row.last())
                .and_then(|s| parse_hex_u64(s));
            let fields = if bit7_col == bit0_col {
                parse_merged_bit_cell(
                    row.get(bit7_col).map(String::as_str).unwrap_or(""),
                    reset,
                    tb.page_start,
                )
            } else {
                let mut f_vec = Vec::new();
                for col_idx in bit7_col..=bit0_col {
                    let Some(cell) = row.get(col_idx) else {
                        continue;
                    };
                    let cell_trim = cell.trim();
                    if cell_trim.is_empty() || cell_trim == "0" || cell_trim == "1" {
                        continue;
                    }
                    let bit_pos = 7u8.saturating_sub((col_idx - bit7_col) as u8);
                    for caps in re_field.captures_iter(cell_trim) {
                        let fname = caps.get(1).map(|m| m.as_str()).unwrap_or("").to_owned();
                        let hi = caps
                            .get(2)
                            .and_then(|m| m.as_str().parse::<u8>().ok())
                            .unwrap_or(0);
                        let lo = caps
                            .get(3)
                            .and_then(|m| m.as_str().parse::<u8>().ok())
                            .unwrap_or(hi);
                        let width = hi.saturating_sub(lo).saturating_add(1).min(8);
                        let msb = bit_pos.min(7);
                        let lsb = msb.saturating_sub(width.saturating_sub(1));
                        if !f_vec.iter().any(|f: &FieldSpec| f.name == fname) {
                            f_vec.push(FieldSpec {
                                name: fname,
                                lsb,
                                msb,
                                sw_access: SwAccess::Rw,
                                on_write: OnWrite::None,
                                reset_value: reset.map(|r| (r >> lsb) & ((1u64 << width) - 1)),
                                description: String::new(),
                                source: DataSource::Pdf,
                                pdf_page: Some(tb.page_start),
                                enumerated_values: Vec::new(),
                                errata_refs: Vec::new(),
                            });
                        }
                    }
                }
                f_vec
            };
            let reg = RegisterSpec {
                peripheral: "SENSOR".to_owned(),
                name: reg_name.to_owned(),
                aliases: Vec::new(),
                offset,
                abs_addr: None,
                width_bits: 8,
                reset_value: reset,
                sw_access: SwAccess::Rw,
                on_write: OnWrite::None,
                description: format!("Memory map entry from {}", tb.caption),
                source: DataSource::Pdf,
                pdf_page: Some(tb.page_start),
                errata_refs: Vec::new(),
                fields,
            };
            push_unique_register(reg, out, seen);
        }
    }
    Ok(())
}

fn merge_sensor_heading_fields(
    out: &mut [RegisterSpec],
    offset: u64,
    reg_name: &str,
    prose_fields: Vec<FieldSpec>,
    heading_text: &str,
    page_num: usize,
) -> bool {
    let Some(existing) = out
        .iter_mut()
        .find(|r| r.offset == offset || r.name.eq_ignore_ascii_case(reg_name))
    else {
        return false;
    };
    if existing.description.starts_with("Memory map entry") {
        existing.description = heading_text.to_owned();
    }
    for pf in prose_fields {
        if let Some(ef) = existing
            .fields
            .iter_mut()
            .find(|f| f.name.eq_ignore_ascii_case(&pf.name))
        {
            ef.lsb = pf.lsb;
            ef.msb = pf.msb;
            if ef.description.is_empty() && !pf.description.is_empty() {
                ef.description = pf.description;
            }
            ef.pdf_page = Some(page_num);
        } else {
            existing.fields.push(pf);
        }
    }
    true
}

fn extract_sensor_heading_registers(
    pages: &[RawPageData],
    tables: &[ExtractedTableSpec],
    out: &mut Vec<RegisterSpec>,
    seen: &mut BTreeSet<(String, String, u64)>,
) -> Result<(), PdfExtractError> {
    let re_ti_sensor = compile_regex(
        r"^\d+(?:\.\d+)+\s+([A-Za-z0-9/ _-]+?Register)\s*\(\s*([0-9A-Fa-f]{1,4}h|0x[0-9A-Fa-f]+)\s*\)\s*(?:\(([^)]+)\))?",
    )?;
    let re_bosch = compile_regex(
        r#"^\d+(?:\.\d+)+\s+Register\s+(0x[0-9A-Fa-f]{1,4})\s+["'\u{201C}\u{201D}]?([A-Za-z0-9_]+)["'\u{201C}\u{201D}]?"#,
    )?;
    let re_bosch_bit =
        compile_regex(r"^Bit\s+([0-9,\s]+)\s+([A-Za-z_][A-Za-z0-9_]*)(?:\[[^\]]+\])?\s+(.*)$")?;
    let re_ti_bit = compile_regex(r"^Bits?\s+(\d+)(?:\s*-\s*(\d+))?\s+(.*)$")?;

    for page in pages {
        let lines = assemble_text_lines(&page.spans, 2.5);
        if lines.iter().filter(|l| l.text.contains("...")).count() >= 5 {
            continue;
        }
        let toc_reg_lines = lines
            .iter()
            .filter(|l| l.text.starts_with("5.4.") && l.text.contains("Register 0x"))
            .count();
        let has_toc_header = lines.iter().any(|l| {
            l.text.eq_ignore_ascii_case("table of contents")
                || l.text.eq_ignore_ascii_case("contents")
        });
        if has_toc_header || toc_reg_lines >= 5 {
            continue;
        }
        for (i, line) in lines.iter().enumerate() {
            if let Some(caps) = re_ti_sensor.captures(&line.text) {
                let raw_name = caps.get(1).map(|m| m.as_str()).unwrap_or("").trim();
                let off_s = caps.get(2).map(|m| m.as_str()).unwrap_or("");
                let raw_acc = caps.get(3).map(|m| m.as_str());
                if let Some(offset) = parse_hex_u64(off_s) {
                    let (sw_access, on_write) = parse_access_semantics(raw_acc, None, None);
                    let (table_fields, por_reset) = extract_transposed_bit_table_fields(
                        tables,
                        page.page_number,
                        off_s,
                        sw_access,
                    );
                    let mut fields = table_fields;
                    if fields.is_empty() {
                        fields = parse_ti_sensor_prose_fields(
                            &lines[i + 1..lines.len().min(i + 25)],
                            &re_ti_bit,
                            sw_access,
                            page.page_number,
                        );
                    }
                    let name = sanitize_mnemonic(raw_name);
                    if !merge_sensor_heading_fields(
                        out,
                        offset,
                        &name,
                        fields.clone(),
                        &line.text,
                        page.page_number,
                    ) {
                        let reg = RegisterSpec {
                            peripheral: "SENSOR".to_owned(),
                            name,
                            aliases: vec![raw_name.to_owned()],
                            offset,
                            abs_addr: None,
                            width_bits: 16,
                            reset_value: por_reset,
                            sw_access,
                            on_write: derive_reg_on_write(on_write, &fields),
                            description: line.text.clone(),
                            source: DataSource::Pdf,
                            pdf_page: Some(page.page_number),
                            errata_refs: Vec::new(),
                            fields,
                        };
                        push_unique_register(reg, out, seen);
                    }
                }
            } else if let Some(caps) = re_bosch.captures(&line.text) {
                let off_s = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                let reg_name = caps.get(2).map(|m| m.as_str()).unwrap_or("").to_owned();
                if let Some(offset) = parse_hex_u64(off_s) {
                    let mut fields = Vec::new();
                    for nxt in lines.iter().skip(i + 1).take(16) {
                        if let Some(bc) = re_bosch_bit.captures(&nxt.text) {
                            let bits_raw = bc.get(1).map(|m| m.as_str()).unwrap_or("");
                            let nums: Vec<u8> = bits_raw
                                .split(',')
                                .filter_map(|s| s.trim().parse::<u8>().ok())
                                .collect();
                            if let (Some(&lo), Some(&hi)) = (nums.iter().min(), nums.iter().max()) {
                                let fname = bc.get(2).map(|m| m.as_str()).unwrap_or("").to_owned();
                                let desc = bc.get(3).map(|m| m.as_str()).unwrap_or("").to_owned();
                                fields.push(FieldSpec {
                                    name: fname,
                                    lsb: lo.min(7),
                                    msb: hi.min(7),
                                    sw_access: SwAccess::Rw,
                                    on_write: OnWrite::None,
                                    reset_value: None,
                                    description: desc,
                                    source: DataSource::Pdf,
                                    pdf_page: Some(page.page_number),
                                    enumerated_values: Vec::new(),
                                    errata_refs: Vec::new(),
                                });
                            }
                        }
                    }
                    if !merge_sensor_heading_fields(
                        out,
                        offset,
                        &reg_name,
                        fields.clone(),
                        &line.text,
                        page.page_number,
                    ) {
                        let reg = RegisterSpec {
                            peripheral: "SENSOR".to_owned(),
                            name: reg_name,
                            aliases: Vec::new(),
                            offset,
                            abs_addr: None,
                            width_bits: 8,
                            reset_value: None,
                            sw_access: SwAccess::Rw,
                            on_write: OnWrite::None,
                            description: line.text.clone(),
                            source: DataSource::Pdf,
                            pdf_page: Some(page.page_number),
                            errata_refs: Vec::new(),
                            fields,
                        };
                        push_unique_register(reg, out, seen);
                    }
                }
            }
        }
    }
    Ok(())
}

fn sanitize_mnemonic(raw: &str) -> String {
    let trimmed = raw.trim_end_matches("Register").trim().to_ascii_uppercase();
    trimmed
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect::<String>()
        .trim_matches('_')
        .replace("__", "_")
}

fn extract_transposed_bit_table_fields(
    tables: &[ExtractedTableSpec],
    page_num: usize,
    off_token: &str,
    sw_access: SwAccess,
) -> (Vec<FieldSpec>, Option<u64>) {
    let off_paren = format!("({})", off_token.to_ascii_lowercase());
    let candidate = tables
        .iter()
        .find(|tb| {
            (tb.page_start == page_num || tb.page_start == page_num + 1)
                && tb.caption.to_ascii_lowercase().contains(&off_paren)
        })
        .or_else(|| {
            tables.iter().find(|tb| {
                tb.page_start == page_num
                    && tb
                        .headers
                        .iter()
                        .any(|h| h.trim().to_ascii_uppercase().starts_with("D15"))
            })
        });
    let Some(tb) = candidate else {
        return (Vec::new(), None);
    };
    let Some(name_row) = tb.rows.iter().find(|r| {
        r.first()
            .is_some_and(|c| c.to_ascii_uppercase().contains("BIT NAME"))
    }) else {
        return (Vec::new(), None);
    };
    let por_row = tb.rows.iter().find(|r| {
        r.first()
            .is_some_and(|c| c.to_ascii_uppercase().contains("POR"))
    });
    let mut fields = Vec::new();
    let mut reg_reset = 0u64;
    let mut saw_por_bit = false;
    for (ci, hdr) in tb.headers.iter().enumerate().skip(1) {
        let bit_s = hdr
            .trim()
            .trim_start_matches(['D', 'd'])
            .split_whitespace()
            .next()
            .unwrap_or("");
        let Ok(bit) = bit_s.parse::<u8>() else {
            continue;
        };
        let rst = por_row
            .and_then(|pr| pr.get(ci))
            .and_then(|s| s.trim().parse::<u64>().ok());
        if let Some(rv) = rst {
            if rv <= 1 && bit < 16 {
                reg_reset |= rv << bit;
                saw_por_bit = true;
            }
        }
        let fname = name_row.get(ci).map(|s| s.trim()).unwrap_or("");
        if fname.is_empty() || fname == "-" || fname == "\u{2014}" {
            continue;
        }
        fields.push(FieldSpec {
            name: fname.to_owned(),
            lsb: bit.min(15),
            msb: bit.min(15),
            sw_access,
            on_write: OnWrite::None,
            reset_value: rst,
            description: String::new(),
            source: DataSource::Pdf,
            pdf_page: Some(tb.page_start),
            enumerated_values: Vec::new(),
            errata_refs: Vec::new(),
        });
    }
    if !fields.is_empty() {
        return (fields, saw_por_bit.then_some(reg_reset));
    }
    (Vec::new(), None)
}

fn parse_ti_sensor_prose_fields(
    lines: &[TextLine],
    re_bit: &Regex,
    sw_access: SwAccess,
    page_num: usize,
) -> Vec<FieldSpec> {
    let mut fields = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        if let Some(caps) = re_bit.captures(&line.text) {
            let a = caps
                .get(1)
                .and_then(|m| m.as_str().parse::<u8>().ok())
                .unwrap_or(0);
            let b = caps
                .get(2)
                .and_then(|m| m.as_str().parse::<u8>().ok())
                .unwrap_or(a);
            let (lsb, msb) = if a <= b { (a, b) } else { (b, a) };
            let desc = caps.get(3).map(|m| m.as_str()).unwrap_or("").to_owned();
            let name = if idx > 0 {
                lines[idx - 1]
                    .text
                    .split(':')
                    .next()
                    .unwrap_or("FIELD")
                    .trim()
                    .to_owned()
            } else {
                format!("BITS_{msb}_{lsb}")
            };
            let (_, on_write) = parse_access_semantics(Some(sw_access.as_str()), None, Some(&desc));
            fields.push(FieldSpec {
                name,
                lsb: lsb.min(15),
                msb: msb.min(15),
                sw_access,
                on_write,
                reset_value: None,
                description: desc,
                source: DataSource::Pdf,
                pdf_page: Some(page_num),
                enumerated_values: Vec::new(),
                errata_refs: Vec::new(),
            });
        }
    }
    fields
}

fn parse_borderless_fields(
    lines: &[TextLine],
    re_field: &Regex,
    page_num: usize,
) -> Vec<FieldSpec> {
    let mut fields = Vec::new();
    for line in lines {
        if line.text.starts_with("Register ") {
            break;
        }
        if let Some(caps) = re_field.captures(&line.text) {
            let Some((lsb, msb)) = parse_bit_span(caps.get(1).map(|m| m.as_str()).unwrap_or(""))
            else {
                continue;
            };
            let name = caps.get(2).map(|m| m.as_str()).unwrap_or("").to_owned();
            let raw_acc = caps.get(3).map(|m| m.as_str());
            let rst = caps.get(4).and_then(|m| parse_hex_u64(m.as_str()));
            let desc = caps.get(5).map(|m| m.as_str()).unwrap_or("").to_owned();
            let (sw_access, on_write) = parse_access_semantics(raw_acc, None, Some(&desc));
            fields.push(FieldSpec {
                name,
                lsb,
                msb,
                sw_access,
                on_write,
                reset_value: rst,
                description: desc,
                source: DataSource::Pdf,
                pdf_page: Some(page_num),
                enumerated_values: Vec::new(),
                errata_refs: Vec::new(),
            });
        }
    }
    fields
}

fn parse_prose_fields(lines: &[TextLine], re_bits: &Regex, page_num: usize) -> Vec<FieldSpec> {
    let mut fields = Vec::new();
    for line in lines {
        if let Some(caps) = re_bits.captures(&line.text) {
            let Some((lsb, msb)) = parse_bit_span(caps.get(1).map(|m| m.as_str()).unwrap_or(""))
            else {
                continue;
            };
            let name = caps.get(2).map(|m| m.as_str()).unwrap_or("").to_owned();
            let raw_acc = caps.get(3).map(|m| m.as_str());
            let desc = caps.get(4).map(|m| m.as_str()).unwrap_or("").to_owned();
            let (sw_access, on_write) = parse_access_semantics(raw_acc, None, Some(&desc));
            fields.push(FieldSpec {
                name,
                lsb,
                msb,
                sw_access,
                on_write,
                reset_value: None,
                description: desc,
                source: DataSource::Pdf,
                pdf_page: Some(page_num),
                enumerated_values: Vec::new(),
                errata_refs: Vec::new(),
            });
        }
    }
    fields
}

fn extract_fields_from_page_tables(
    tables: &[&ExtractedTableSpec],
    page_num: usize,
) -> Vec<FieldSpec> {
    for tb in tables {
        if tb.category != TableCategory::Bitfield {
            continue;
        }
        let low_h: Vec<String> = tb.headers.iter().map(|h| h.to_ascii_lowercase()).collect();
        let bit_col = low_h.iter().position(|h| h.contains("bit"));
        let name_col = low_h
            .iter()
            .position(|h| h.contains("field") || h.contains("name"));
        let acc_col = low_h
            .iter()
            .position(|h| h.contains("type") || h.contains("access"));
        let rst_col = low_h.iter().position(|h| h.contains("reset"));
        let desc_col = low_h.iter().position(|h| h.contains("desc"));

        let (Some(bc), Some(nc)) = (bit_col, name_col) else {
            continue;
        };
        let mut fields = Vec::new();
        for row in &tb.rows {
            let Some(bit_s) = row.get(bc) else {
                continue;
            };
            let Some((lsb, msb)) = parse_bit_span(bit_s) else {
                continue;
            };
            let name = row.get(nc).cloned().unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            let raw_acc = acc_col.and_then(|c| row.get(c)).map(String::as_str);
            let rst = rst_col
                .and_then(|c| row.get(c))
                .and_then(|s| parse_hex_u64(s));
            let desc = desc_col
                .and_then(|c| row.get(c))
                .cloned()
                .unwrap_or_default();
            let (sw_access, on_write) = parse_access_semantics(raw_acc, None, Some(&desc));
            fields.push(FieldSpec {
                name,
                lsb,
                msb,
                sw_access,
                on_write,
                reset_value: rst,
                description: desc,
                source: DataSource::Pdf,
                pdf_page: Some(page_num),
                enumerated_values: Vec::new(),
                errata_refs: Vec::new(),
            });
        }
        if !fields.is_empty() {
            return fields;
        }
    }
    Vec::new()
}

fn parse_bit_span(raw: &str) -> Option<(u8, u8)> {
    let clean = raw
        .trim()
        .trim_start_matches(['[', '('])
        .trim_end_matches([']', ')'])
        .replace(' ', "");
    if let Some((a, b)) = clean.split_once(':').or_else(|| clean.split_once('-')) {
        let va = a.parse::<u8>().ok()?;
        let vb = b.parse::<u8>().ok()?;
        let (lo, hi) = if va <= vb { (va, vb) } else { (vb, va) };
        return Some((lo.min(63), hi.min(63)));
    }
    let single = clean.parse::<u8>().ok()?;
    Some((single.min(63), single.min(63)))
}

fn parse_hex_u64(raw: &str) -> Option<u64> {
    if let Some(norm) = normalize_hex_key(raw) {
        return u64::from_str_radix(&norm, 16).ok();
    }
    raw.trim().parse::<u64>().ok()
}

fn find_regex_hex(lines: &[TextLine], re: &Regex) -> Option<u64> {
    for line in lines {
        if let Some(caps) = re.captures(&line.text) {
            if let Some(m) = caps.get(1) {
                if let Some(v) = parse_hex_u64(m.as_str()) {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn derive_reg_access(fields: &[FieldSpec]) -> (SwAccess, OnWrite) {
    if fields.is_empty() {
        return (SwAccess::Rw, OnWrite::None);
    }
    let access = if fields.iter().all(|f| f.sw_access == SwAccess::Ro) {
        SwAccess::Ro
    } else if fields.iter().all(|f| f.sw_access == SwAccess::Wo) {
        SwAccess::Wo
    } else {
        SwAccess::Rw
    };
    let on_write = derive_reg_on_write(OnWrite::None, fields);
    (access, on_write)
}

fn derive_reg_on_write(base: OnWrite, fields: &[FieldSpec]) -> OnWrite {
    if base != OnWrite::None {
        return base;
    }
    if fields.iter().any(|f| f.on_write == OnWrite::Woclr) {
        OnWrite::Woclr
    } else if fields.iter().any(|f| f.on_write == OnWrite::Woset) {
        OnWrite::Woset
    } else if fields.iter().any(|f| f.on_write == OnWrite::Wot) {
        OnWrite::Wot
    } else {
        OnWrite::None
    }
}
