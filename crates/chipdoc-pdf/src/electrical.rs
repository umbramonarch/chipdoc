use crate::PdfExtractError;
use chipdoc_contracts::{ElectricalParamRow, ExtractedTableSpec, TableCategory};

/// Extracts structured electrical characteristic rows from datasheet `Electrical` tables.
pub fn extract_electrical_rows(
    tables: &[ExtractedTableSpec],
) -> Result<Vec<ElectricalParamRow>, PdfExtractError> {
    let mut rows_out = Vec::new();
    for tb in tables {
        if tb.category != TableCategory::Electrical {
            continue;
        }
        let low_h: Vec<String> = tb.headers.iter().map(|h| h.to_ascii_lowercase()).collect();
        let sym_col = low_h.iter().position(|h| h.contains("symbol"));
        let param_col = low_h
            .iter()
            .position(|h| h.contains("parameter") || h.contains("rating"));
        let cond_col = low_h.iter().position(|h| h.contains("condition"));
        let min_col = low_h.iter().position(|h| h.contains("min"));
        let typ_col = low_h
            .iter()
            .position(|h| h.contains("typ") || h.contains("nom") || h == "value");
        let max_col = low_h.iter().position(|h| h.contains("max"));
        let unit_col = low_h.iter().position(|h| h.contains("unit"));

        for row in &tb.rows {
            let parameter = param_col
                .and_then(|c| row.get(c))
                .or_else(|| row.first())
                .map(|s| s.trim().to_owned())
                .unwrap_or_default();
            if parameter.is_empty() {
                continue;
            }
            let min = clean_opt(min_col.and_then(|c| row.get(c)));
            let typ = clean_opt(typ_col.and_then(|c| row.get(c)));
            let max = clean_opt(max_col.and_then(|c| row.get(c)));
            if min.is_none() && typ.is_none() && max.is_none() {
                continue;
            }
            rows_out.push(ElectricalParamRow {
                section: tb.caption.clone(),
                symbol: clean_opt(sym_col.and_then(|c| row.get(c))),
                parameter,
                condition: cond_col
                    .and_then(|c| row.get(c))
                    .map(|s| s.trim().to_owned())
                    .unwrap_or_default(),
                min,
                typ,
                max,
                unit: clean_opt(unit_col.and_then(|c| row.get(c))),
                pdf_page: tb.page_start,
            });
        }
    }
    Ok(rows_out)
}

fn clean_opt(val: Option<&String>) -> Option<String> {
    val.map(|s| s.trim())
        .filter(|s| !s.is_empty() && *s != "-" && *s != "\u{2014}")
        .map(str::to_owned)
}
