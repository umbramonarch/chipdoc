use crate::PdfExtractError;
use chipdoc_contracts::{
    compile_regex, normalize_hex_key, ExtractedTableSpec, PinAltFuncSpec, PinDirection, PinSpec,
    TableCategory,
};
use std::collections::BTreeMap;

/// Extracts structured pin definitions and alternate-function mux mappings from PinMux tables:
/// grouped-by-pin-number signal tables (TM4C Table 23-2), digital mux matrix tables (TM4C Table 23-5
/// and STM32 `AF0..AF15`), IOMUX attribute tables (MSPM0 Table 6-2), and sensor pin tables.
pub fn extract_pins(tables: &[ExtractedTableSpec]) -> Result<Vec<PinSpec>, PdfExtractError> {
    let re_gpio = compile_regex(
        r"^(?:P[A-K]\d{1,2}|GPIO\d{1,2}|(?i:VSS|VDD|VDDA|GNDA|GND|RST|NRST|CSB|SDI|SDO|SCK|SDA|SCL|ALERT|A0|A1|VIN\+|VIN-|IN\+|IN-|VBUS|VS))$",
    )?;
    let re_port_pin = compile_regex(r"^P[A-K]\d{1,2}$")?;
    let mut by_pin: BTreeMap<String, PinSpec> = BTreeMap::new();

    for tb in tables {
        if tb.category != TableCategory::PinMux {
            continue;
        }
        let low_h: Vec<String> = tb.headers.iter().map(|h| h.to_ascii_lowercase()).collect();

        if try_extract_mux_matrix_table(tb, &low_h, &re_port_pin, &mut by_pin) {
            continue;
        }
        if try_extract_grouped_signal_table(tb, &low_h, &re_gpio, &mut by_pin) {
            continue;
        }
        extract_generic_pin_table(tb, &low_h, &re_gpio, &mut by_pin);
    }

    Ok(by_pin.into_values().collect())
}

fn is_mux_slot_header(h: &str) -> bool {
    let trimmed = h.trim();
    if trimmed.eq_ignore_ascii_case("analog") {
        return true;
    }
    if let Some(num) = trimmed
        .strip_prefix("af")
        .or_else(|| trimmed.strip_prefix("AF"))
    {
        return !num.is_empty() && num.chars().all(|c| c.is_ascii_digit());
    }
    !trimmed.is_empty() && trimmed.len() <= 2 && trimmed.chars().all(|c| c.is_ascii_digit())
}

fn try_extract_mux_matrix_table(
    tb: &ExtractedTableSpec,
    low_h: &[String],
    re_port_pin: &regex::Regex,
    by_pin: &mut BTreeMap<String, PinSpec>,
) -> bool {
    let mux_cols: Vec<(usize, String)> = low_h
        .iter()
        .enumerate()
        .filter(|(_, h)| is_mux_slot_header(h))
        .map(|(idx, h)| {
            let label = if h == "analog" {
                "ANALOG".to_owned()
            } else if h.starts_with("af") {
                h.to_ascii_uppercase()
            } else {
                format!("MUX{h}")
            };
            (idx, label)
        })
        .collect();
    if mux_cols.len() < 3 {
        return false;
    }
    let gpio_col = low_h
        .iter()
        .position(|h| h.contains("gpio") || h.contains("pin name") || h == "pin")
        .unwrap_or(0);
    let pkg_col = low_h
        .iter()
        .position(|h| h != &low_h[gpio_col] && h.contains("pin"));

    for row in &tb.rows {
        let pin_tok = row
            .get(gpio_col)
            .map(|s| s.split_whitespace().next().unwrap_or("").trim())
            .unwrap_or("");
        if !re_port_pin.is_match(pin_tok) {
            continue;
        }
        let pkg = pkg_col
            .and_then(|c| row.get(c))
            .map(|s| s.trim().trim_matches('-').to_owned())
            .filter(|s| !s.is_empty());
        let entry = by_pin.entry(pin_tok.to_owned()).or_insert_with(|| PinSpec {
            pin_name: pin_tok.to_owned(),
            package_pins: Vec::new(),
            pin_type: "I/O".to_owned(),
            io_structure: None,
            iomux_reg: None,
            iomux_addr: None,
            five_volt_tolerant: None,
            alt_functions: Vec::new(),
            pdf_page: tb.page_start,
            errata_refs: Vec::new(),
        });
        if let Some(pp) = pkg {
            if !entry.package_pins.contains(&pp) {
                entry.package_pins.push(pp);
            }
        }
        for &(ci, ref slot_label) in &mux_cols {
            let cell = row.get(ci).map(|s| s.trim()).unwrap_or("");
            if cell.is_empty() || cell == "-" || cell == "\u{2014}" {
                continue;
            }
            for sig in cell.split_whitespace() {
                if sig != "-" {
                    push_alt_func(
                        entry,
                        PinAltFuncSpec {
                            mux_slot: slot_label.clone(),
                            signal_name: sig.to_owned(),
                            peripheral: infer_signal_peripheral(sig),
                            direction: if slot_label == "ANALOG" {
                                PinDirection::Analog
                            } else {
                                PinDirection::InOut
                            },
                            notes: String::new(),
                            pdf_page: tb.page_start,
                        },
                    );
                }
            }
        }
    }
    true
}

fn try_extract_grouped_signal_table(
    tb: &ExtractedTableSpec,
    low_h: &[String],
    re_gpio: &regex::Regex,
    by_pin: &mut BTreeMap<String, PinSpec>,
) -> bool {
    let Some(num_col) = low_h.iter().position(|h| h.contains("pin number")) else {
        return false;
    };
    let Some(name_col) = low_h.iter().position(|h| h.contains("pin name")) else {
        return false;
    };
    let type_col = low_h.iter().position(|h| h.contains("pin type"));
    let buf_col = low_h.iter().position(|h| h.contains("buffer"));
    let desc_col = low_h.iter().position(|h| h.contains("desc"));

    let mut active_pin_name: Option<String> = None;
    for row in &tb.rows {
        let pnum = row.get(num_col).map(|s| s.trim()).unwrap_or("");
        let pname = row.get(name_col).map(|s| s.trim()).unwrap_or("");
        if pname.is_empty() {
            continue;
        }
        let ptype = type_col
            .and_then(|c| row.get(c))
            .map(|s| s.trim())
            .unwrap_or("");
        let buf = buf_col
            .and_then(|c| row.get(c))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let desc = desc_col
            .and_then(|c| row.get(c))
            .map(|s| s.trim())
            .unwrap_or("");
        let five_volt = if desc.to_ascii_lowercase().contains("not 5-v tolerant") {
            Some(false)
        } else {
            None
        };

        if re_gpio.is_match(pname) {
            active_pin_name = Some(pname.to_owned());
            let entry = by_pin.entry(pname.to_owned()).or_insert_with(|| PinSpec {
                pin_name: pname.to_owned(),
                package_pins: Vec::new(),
                pin_type: ptype.to_owned(),
                io_structure: buf,
                iomux_reg: None,
                iomux_addr: None,
                five_volt_tolerant: five_volt,
                alt_functions: Vec::new(),
                pdf_page: tb.page_start,
                errata_refs: Vec::new(),
            });
            if !pnum.is_empty() && !entry.package_pins.iter().any(|p| p == pnum) {
                entry.package_pins.push(pnum.to_owned());
            }
            if five_volt.is_some() {
                entry.five_volt_tolerant = five_volt;
            }
        } else if let Some(ref owner_name) = active_pin_name {
            if let Some(entry) = by_pin.get_mut(owner_name) {
                if !pnum.is_empty() && !entry.package_pins.iter().any(|p| p == pnum) {
                    entry.package_pins.push(pnum.to_owned());
                }
                push_alt_func(
                    entry,
                    PinAltFuncSpec {
                        mux_slot: "ALT".to_owned(),
                        signal_name: pname.to_owned(),
                        peripheral: infer_signal_peripheral(pname),
                        direction: parse_direction(ptype),
                        notes: desc.chars().take(120).collect(),
                        pdf_page: tb.page_start,
                    },
                );
            }
        }
    }
    true
}

fn extract_generic_pin_table(
    tb: &ExtractedTableSpec,
    low_h: &[String],
    re_gpio: &regex::Regex,
    by_pin: &mut BTreeMap<String, PinSpec>,
) {
    let pin_col = low_h
        .iter()
        .position(|h| h.contains("pin name") || h == "name" || h.contains("gpio pin"));
    let num_col = low_h
        .iter()
        .position(|h| h.contains("pin number") || h.contains("pin no"))
        .or_else(|| {
            low_h
                .iter()
                .position(|h| h == "no." || h == "no" || h.ends_with(" no."))
        })
        .or_else(|| {
            low_h
                .iter()
                .enumerate()
                .position(|(idx, h)| Some(idx) != pin_col && h == "pin")
        });
    let type_col = low_h
        .iter()
        .position(|h| h.contains("pin type") || h == "type" || h.contains("i/o type"));
    let io_col = low_h
        .iter()
        .position(|h| h.contains("i/o structure") || h.contains("buffer"));
    let iomux_col = low_h
        .iter()
        .position(|h| h.contains("iomux reg") || h.contains("iomux"));
    let af_col = low_h.iter().position(|h| h.contains("alternate function"));
    let sig_col = low_h.iter().position(|h| h.contains("signal name"));
    let pf_col = low_h
        .iter()
        .position(|h| h.contains("iomux pf") || h == "pf");

    for row in &tb.rows {
        let candidate_name = pin_col
            .and_then(|c| row.get(c))
            .or_else(|| row.get(1))
            .map(|s| s.split('/').next().unwrap_or(s).trim())
            .unwrap_or("");
        let pin_token = candidate_name
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches([',', ';']);
        if pin_token.is_empty() || (!re_gpio.is_match(pin_token) && pin_col.is_none()) {
            continue;
        }
        if pin_token.eq_ignore_ascii_case("pin") || pin_token.eq_ignore_ascii_case("name") {
            continue;
        }

        let pkg_pin = num_col
            .and_then(|c| row.get(c))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty() && s != "-");
        let pin_type = type_col
            .and_then(|c| row.get(c))
            .cloned()
            .unwrap_or_default();
        let io_structure = io_col
            .and_then(|c| row.get(c))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let (iomux_reg, iomux_addr) = iomux_col
            .and_then(|c| row.get(c))
            .map(|s| parse_iomux_ref(s))
            .unwrap_or((None, None));
        let row_text = row.join(" ");
        let five_volt_tolerant = if row_text.to_ascii_lowercase().contains("not 5-v tolerant") {
            Some(false)
        } else if io_structure.as_deref().is_some_and(|s| s.contains("FT")) {
            Some(true)
        } else {
            None
        };

        let entry = by_pin
            .entry(pin_token.to_owned())
            .or_insert_with(|| PinSpec {
                pin_name: pin_token.to_owned(),
                package_pins: Vec::new(),
                pin_type: pin_type.clone(),
                io_structure: io_structure.clone(),
                iomux_reg,
                iomux_addr,
                five_volt_tolerant,
                alt_functions: Vec::new(),
                pdf_page: tb.page_start,
                errata_refs: Vec::new(),
            });

        if let Some(pp) = pkg_pin {
            if !entry.package_pins.contains(&pp) {
                entry.package_pins.push(pp);
            }
        }
        if let Some(ac) = af_col {
            if let Some(af_raw) = row.get(ac) {
                append_af_tokens(entry, af_raw, tb.page_start);
            }
        }
        if let Some(sc) = sig_col {
            let sig = row.get(sc).map(|s| s.trim()).unwrap_or("");
            let slot = pf_col
                .and_then(|c| row.get(c))
                .map(|s| s.trim().to_owned())
                .unwrap_or_else(|| "SIG".to_owned());
            if !sig.is_empty() && sig != "-" {
                push_alt_func(
                    entry,
                    PinAltFuncSpec {
                        mux_slot: slot,
                        signal_name: sig.to_owned(),
                        peripheral: infer_signal_peripheral(sig),
                        direction: parse_direction(&pin_type),
                        notes: String::new(),
                        pdf_page: tb.page_start,
                    },
                );
            }
        }
    }
}

fn parse_iomux_ref(raw: &str) -> (Option<String>, Option<u64>) {
    let mut reg_name = None;
    let mut addr = None;
    for tok in raw.split(['/', ' ', ',', ';']) {
        let t = tok.trim();
        if t.starts_with("IOMUX_PINCM") || t.starts_with("PINCM") {
            reg_name = Some(t.to_owned());
        } else if let Some(hex) = normalize_hex_key(t) {
            addr = u64::from_str_radix(&hex, 16).ok();
        }
    }
    (reg_name, addr)
}

fn append_af_tokens(pin: &mut PinSpec, raw: &str, pdf_page: usize) {
    let tokens: Vec<&str> = raw
        .split([',', ';', ' '])
        .filter(|s| !s.trim().is_empty())
        .collect();
    let mut idx = 0usize;
    while idx < tokens.len() {
        let tok = tokens[idx].trim();
        if let Some(slot_num) = tok.strip_prefix("AF") {
            if !slot_num.is_empty() && slot_num.chars().all(|c| c.is_ascii_digit()) {
                if let Some(sig) = tokens.get(idx + 1) {
                    push_alt_func(
                        pin,
                        PinAltFuncSpec {
                            mux_slot: tok.to_owned(),
                            signal_name: (*sig).to_owned(),
                            peripheral: infer_signal_peripheral(sig),
                            direction: PinDirection::InOut,
                            notes: String::new(),
                            pdf_page,
                        },
                    );
                    idx += 2;
                    continue;
                }
            }
        }
        if tok != "-" && tok.len() >= 2 {
            push_alt_func(
                pin,
                PinAltFuncSpec {
                    mux_slot: "ALT".to_owned(),
                    signal_name: tok.to_owned(),
                    peripheral: infer_signal_peripheral(tok),
                    direction: PinDirection::InOut,
                    notes: String::new(),
                    pdf_page,
                },
            );
        }
        idx += 1;
    }
}

fn push_alt_func(pin: &mut PinSpec, af: PinAltFuncSpec) {
    if !pin
        .alt_functions
        .iter()
        .any(|existing| existing.mux_slot == af.mux_slot && existing.signal_name == af.signal_name)
    {
        pin.alt_functions.push(af);
    }
}

fn infer_signal_peripheral(sig: &str) -> Option<String> {
    if let Some((prefix, _)) = sig.split_once('_') {
        if prefix.len() >= 2 && prefix.len() <= 10 {
            return Some(prefix.to_ascii_uppercase());
        }
    }
    let prefix: String = sig
        .chars()
        .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        .collect();
    if prefix.len() >= 3 && prefix.len() < sig.len() {
        Some(prefix)
    } else {
        None
    }
}

fn parse_direction(raw: &str) -> PinDirection {
    let low = raw.to_ascii_lowercase();
    if low.contains("i/o") || low.contains("io") {
        PinDirection::InOut
    } else if low.contains("power") || low.contains("supply") {
        PinDirection::Power
    } else if low.contains("ground") || low.contains("gnd") {
        PinDirection::Ground
    } else if low.contains("analog") {
        PinDirection::Analog
    } else if low == "i" || low.contains("input") {
        PinDirection::Input
    } else if low == "o" || low.contains("output") {
        PinDirection::Output
    } else {
        PinDirection::Unknown
    }
}
