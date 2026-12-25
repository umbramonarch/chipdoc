use crate::cleaner::assemble_text_lines;
use crate::model::RawPageData;
use crate::PdfExtractError;
use chipdoc_contracts::{
    compile_regex, ErrataItemSpec, ExtractedTableSpec, SectionOutlineSpec, TableCategory,
};

/// Extracts silicon errata advisories, register incompatibilities, and hardware cautions,
/// capturing affected peripheral/register tokens for `errata_refs[]` linking.
pub fn extract_errata_items(
    pages: &[RawPageData],
    tables: &[ExtractedTableSpec],
    _sections: &[SectionOutlineSpec],
) -> Result<Vec<ErrataItemSpec>, PdfExtractError> {
    let re_sym = compile_regex(r"\b([A-Z][A-Z0-9_]{2,20})\b")?;
    let mut items = Vec::new();
    let mut seq = 1usize;

    for tb in tables {
        if tb.category != TableCategory::Errata {
            continue;
        }
        for row in &tb.rows {
            let text = row.join(" | ");
            if text.trim().is_empty() {
                continue;
            }
            let (periphs, regs) = extract_affected_tokens(&text, &re_sym);
            items.push(ErrataItemSpec {
                errata_id: format!("ERRATA-{seq:03}"),
                title: tb.caption.clone(),
                severity: "errata".to_owned(),
                affected_peripherals: periphs,
                affected_registers: regs,
                description: text,
                pdf_page: tb.page_start,
            });
            seq += 1;
        }
    }

    for page in pages {
        let lines = assemble_text_lines(&page.spans, 2.5);
        for (idx, line) in lines.iter().enumerate() {
            let trimmed = line.text.trim();
            if trimmed.starts_with("Caution")
                || trimmed.starts_with("ERRATA")
                || trimmed.starts_with("Errata:")
            {
                let mut body = trimmed.to_owned();
                if let Some(next) = lines.get(idx + 1) {
                    if !next.text.starts_with("Register ") {
                        body.push(' ');
                        body.push_str(&next.text);
                    }
                }
                let (periphs, regs) = extract_affected_tokens(&body, &re_sym);
                let severity = if trimmed.starts_with("Caution") {
                    "caution"
                } else {
                    "errata"
                };
                items.push(ErrataItemSpec {
                    errata_id: format!("ADV-{seq:03}"),
                    title: trimmed.chars().take(64).collect(),
                    severity: severity.to_owned(),
                    affected_peripherals: periphs,
                    affected_registers: regs,
                    description: body,
                    pdf_page: page.page_number,
                });
                seq += 1;
            }
        }
    }

    Ok(items)
}

fn extract_affected_tokens(text: &str, re_sym: &regex::Regex) -> (Vec<String>, Vec<String>) {
    let mut periphs = Vec::new();
    let mut regs = Vec::new();
    for caps in re_sym.captures_iter(text) {
        let tok = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        if matches!(
            tok,
            "ERRATA"
                | "CAUTION"
                | "NOTE"
                | "WARNING"
                | "THE"
                | "AND"
                | "FOR"
                | "NOT"
                | "BIT"
                | "READ"
                | "WRITE"
                | "WHEN"
        ) {
            continue;
        }
        if matches!(
            tok,
            "GPIO"
                | "GPIOA"
                | "GPIOB"
                | "GPIOC"
                | "GPIOD"
                | "GPIOE"
                | "GPIOF"
                | "UART"
                | "USART"
                | "SPI"
                | "SSI"
                | "I2C"
                | "ADC"
                | "DMA"
                | "RCC"
                | "PWR"
                | "FLASH"
                | "TIM"
                | "CAN"
                | "USB"
                | "PWM"
                | "JTAG"
                | "SWD"
        ) {
            if !periphs.iter().any(|p: &String| p == tok) {
                periphs.push(tok.to_owned());
            }
        } else if (tok.contains('_')
            || tok.ends_with("CTL")
            || tok.ends_with("ICR")
            || tok.ends_with("CR"))
            && !regs.iter().any(|r: &String| r == tok)
        {
            regs.push(tok.to_owned());
        }
    }
    (periphs, regs)
}
