use crate::model::{RawPageData, TextLine, TextSpan};
use std::collections::HashMap;

/// Normalizes datasheet Unicode glyphs, en-dashes, Celsius ligatures, and whitespace.
pub fn normalize_technical_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\u{2013}' | '\u{2014}' | '\u{2212}' => out.push('-'),
            '\u{2103}' => out.push_str("°C"),
            '\u{00A0}' | '\u{2007}' | '\u{202F}' | '\t' | '\r' | '\n' => out.push(' '),
            '\u{2018}' | '\u{2019}' => out.push('\''),
            '\u{201C}' | '\u{201D}' => out.push('"'),
            '\u{2026}' => out.push_str("..."),
            '\u{FFFD}' => {}
            other => out.push(other),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Strips repeated running headers and footers across multi-page PDFs and normalizes span text.
pub fn clean_pages(pages: &mut [RawPageData]) {
    let mut margin_counts: HashMap<String, usize> = HashMap::new();
    let total = pages.len();

    if total >= 4 {
        for page in pages.iter() {
            let top = page.height * 0.085;
            let bot = page.height * 0.915;
            let mut seen_this_page = std::collections::HashSet::new();
            for sp in &page.spans {
                if sp.bbox.y1 <= top || sp.bbox.y0 >= bot {
                    let norm = normalize_margin_key(&sp.text);
                    if norm.len() >= 4 && seen_this_page.insert(norm.clone()) {
                        *margin_counts.entry(norm).or_insert(0) += 1;
                    }
                }
            }
        }
    }

    let min_repeat = (total / 4).max(3);
    for page in pages.iter_mut() {
        let top = page.height * 0.085;
        let bot = page.height * 0.915;
        let mut kept = Vec::with_capacity(page.spans.len());
        for mut sp in std::mem::take(&mut page.spans) {
            sp.text = normalize_technical_text(&sp.text);
            if sp.text.is_empty() {
                continue;
            }
            if total >= 4 && (sp.bbox.y1 <= top || sp.bbox.y0 >= bot) {
                let norm = normalize_margin_key(&sp.text);
                if margin_counts.get(&norm).copied().unwrap_or(0) >= min_repeat {
                    continue;
                }
            }
            kept.push(sp);
        }
        page.spans = kept;
    }
}

fn normalize_margin_key(text: &str) -> String {
    normalize_technical_text(text)
        .chars()
        .filter(|c| !c.is_ascii_digit())
        .collect::<String>()
        .trim()
        .to_ascii_lowercase()
}

/// Groups horizontally aligned `TextSpan`s into sorted top-to-bottom `TextLine`s.
pub fn assemble_text_lines(spans: &[TextSpan], y_tol: f32) -> Vec<TextLine> {
    if spans.is_empty() {
        return Vec::new();
    }
    let mut sorted: Vec<TextSpan> = spans.to_vec();
    sorted.sort_by(|a, b| {
        a.bbox
            .center_y()
            .partial_cmp(&b.bbox.center_y())
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                a.bbox
                    .x0
                    .partial_cmp(&b.bbox.x0)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    let mut groups: Vec<Vec<TextSpan>> = Vec::new();
    for sp in sorted {
        let cy = sp.bbox.center_y();
        if let Some(group) = groups.last_mut() {
            let group_cy = group[0].bbox.center_y();
            if (cy - group_cy).abs() <= y_tol {
                group.push(sp);
                continue;
            }
        }
        groups.push(vec![sp]);
    }

    let mut lines = Vec::with_capacity(groups.len());
    for mut group in groups {
        group.sort_by(|a, b| {
            a.bbox
                .x0
                .partial_cmp(&b.bbox.x0)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut bbox = group[0].bbox;
        let mut text = String::new();
        let mut max_font = 0.0f32;
        let mut bold_count = 0usize;
        let mut prev_x1: Option<f32> = None;

        for sp in &group {
            bbox = bbox.union(&sp.bbox);
            max_font = max_font.max(sp.font_size);
            if sp.is_bold {
                bold_count += 1;
            }
            if let Some(px1) = prev_x1 {
                let gap = sp.bbox.x0 - px1;
                if gap > 1.2 && !text.ends_with(' ') && !sp.text.starts_with(' ') {
                    text.push(' ');
                }
            }
            text.push_str(&sp.text);
            prev_x1 = Some(sp.bbox.x1);
        }

        let trimmed = normalize_technical_text(&text);
        if !trimmed.is_empty() {
            lines.push(TextLine {
                text: trimmed,
                bbox,
                font_size: max_font,
                is_bold: bold_count * 2 >= group.len(),
                spans: group,
            });
        }
    }

    lines
}
