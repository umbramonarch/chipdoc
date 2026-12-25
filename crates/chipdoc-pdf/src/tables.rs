use crate::cleaner::{assemble_text_lines, normalize_technical_text};
use crate::model::{BBox, GridSegment, RawPageData, TextLine, TextSpan};
use crate::PdfExtractError;
use chipdoc_contracts::{compile_regex, ExtractedTableSpec, TableCategory};
use rayon::prelude::*;

/// Extracts vector-grid tables across all pages in parallel using Rayon.
pub fn extract_all_tables(
    pages: &[RawPageData],
) -> Result<Vec<ExtractedTableSpec>, PdfExtractError> {
    let per_page: Vec<Result<Vec<ExtractedTableSpec>, PdfExtractError>> =
        pages.par_iter().map(extract_page_tables).collect();

    let mut out = Vec::new();
    for res in per_page {
        out.extend(res?);
    }
    Ok(out)
}

fn extract_page_tables(page: &RawPageData) -> Result<Vec<ExtractedTableSpec>, PdfExtractError> {
    let lines = assemble_text_lines(&page.spans, 2.5);
    if lines.is_empty() {
        return Ok(Vec::new());
    }
    let h_rules = merge_collinear_h_segments(&page.grid_segments, page.width, page.height);
    if h_rules.len() < 2 {
        return Ok(Vec::new());
    }

    let re_caption = compile_regex(r"^(?:Table|Tab\.?)\s+\d+(?:[-\.]\d+)*(?:[:.\-\s]+.+)?$")?;
    let clusters = cluster_table_h_rules(&h_rules, &page.grid_segments, &lines, &re_caption);
    let mut tables = Vec::new();

    for (idx, cluster) in clusters.into_iter().enumerate() {
        if cluster.len() < 2 {
            continue;
        }
        let Some(table) = build_table_from_cluster(page, &lines, &cluster, idx + 1, &re_caption)
        else {
            continue;
        };
        tables.push(table);
    }
    Ok(tables)
}

fn merge_collinear_h_segments(
    segments: &[GridSegment],
    page_w: f32,
    page_h: f32,
) -> Vec<GridSegment> {
    let top_m = page_h * 0.055;
    let bot_m = page_h * 0.945;
    let min_w = (page_w * 0.20).max(80.0);

    let mut raw_h: Vec<GridSegment> = segments
        .iter()
        .copied()
        .filter(|s| s.is_horizontal && (s.x1 - s.x0) >= 6.0 && s.y0 >= top_m && s.y1 <= bot_m)
        .collect();
    raw_h.sort_by(|a, b| a.y0.partial_cmp(&b.y0).unwrap_or(std::cmp::Ordering::Equal));

    let mut bands: Vec<Vec<GridSegment>> = Vec::new();
    for seg in raw_h {
        if let Some(last) = bands.last_mut() {
            if (seg.y0 - last[0].y0).abs() <= 2.0 {
                last.push(seg);
                continue;
            }
        }
        bands.push(vec![seg]);
    }

    let mut merged: Vec<GridSegment> = Vec::new();
    for mut band in bands {
        band.sort_by(|a, b| a.x0.partial_cmp(&b.x0).unwrap_or(std::cmp::Ordering::Equal));
        for seg in band {
            if let Some(last) = merged.last_mut() {
                if (seg.y0 - last.y0).abs() <= 2.0 && seg.x0 <= last.x1 + 8.0 {
                    last.x0 = last.x0.min(seg.x0);
                    last.x1 = last.x1.max(seg.x1);
                    continue;
                }
            }
            merged.push(seg);
        }
    }

    merged
        .into_iter()
        .filter(|s| (s.x1 - s.x0) >= min_w)
        .collect()
}

fn cluster_table_h_rules(
    h_rules: &[GridSegment],
    all_segs: &[GridSegment],
    lines: &[TextLine],
    re_caption: &regex::Regex,
) -> Vec<Vec<GridSegment>> {
    let mut clusters: Vec<Vec<GridSegment>> = Vec::new();
    for &seg in h_rules {
        if let Some(last_cluster) = clusters.last_mut() {
            let prev = last_cluster[last_cluster.len() - 1];
            let gap = seg.y0 - prev.y0;
            let x_overlap = (seg.x1.min(prev.x1) - seg.x0.max(prev.x0)).max(0.0);
            let min_span = (seg.x1 - seg.x0).min(prev.x1 - prev.x0).max(1.0);
            let aligned = x_overlap / min_span >= 0.72;
            let has_bridge = all_segs.iter().any(|v| {
                !v.is_horizontal
                    && v.x0 >= prev.x0 - 6.0
                    && v.x0 <= prev.x1 + 6.0
                    && v.y0 <= prev.y0 + 4.0
                    && v.y1 >= seg.y0 - 4.0
            });
            let has_intervening_caption = lines.iter().any(|l| {
                l.bbox.center_y() > prev.y0 + 1.0
                    && l.bbox.center_y() < seg.y0 - 1.0
                    && re_caption.is_match(&l.text)
            });
            if aligned
                && !has_intervening_caption
                && gap >= 0.5
                && ((has_bridge && gap <= 420.0) || gap <= 42.0)
            {
                last_cluster.push(seg);
                continue;
            }
        }
        clusters.push(vec![seg]);
    }
    clusters
}

fn build_table_from_cluster(
    page: &RawPageData,
    lines: &[TextLine],
    cluster: &[GridSegment],
    idx: usize,
    re_caption: &regex::Regex,
) -> Option<ExtractedTableSpec> {
    let x0 = cluster.iter().map(|s| s.x0).fold(f32::INFINITY, f32::min);
    let x1 = cluster
        .iter()
        .map(|s| s.x1)
        .fold(f32::NEG_INFINITY, f32::max);
    let y0 = cluster.iter().map(|s| s.y0).fold(f32::INFINITY, f32::min);
    let y1 = cluster
        .iter()
        .map(|s| s.y1)
        .fold(f32::NEG_INFINITY, f32::max);
    if (y1 - y0) < 16.0 || (x1 - x0) < 80.0 {
        return None;
    }

    let table_box = BBox::new(x0, y0, x1, y1);
    let inside_spans: Vec<&TextSpan> = page
        .spans
        .iter()
        .filter(|sp| {
            sp.bbox.center_x() >= x0 - 4.0
                && sp.bbox.center_x() <= x1 + 4.0
                && sp.bbox.center_y() >= y0 - 2.0
                && sp.bbox.center_y() <= y1 + 2.0
        })
        .collect();
    if inside_spans.len() < 4 {
        return None;
    }

    let mut y_edges = dedup_coords(cluster.iter().map(|s| s.y0).collect(), 2.5);
    if y_edges.len() < 2 {
        return None;
    }

    let v_coords: Vec<f32> = page
        .grid_segments
        .iter()
        .filter(|v| {
            !v.is_horizontal
                && v.x0 >= x0 - 4.0
                && v.x0 <= x1 + 4.0
                && v.y1 >= y0 - 3.0
                && v.y0 <= y1 + 3.0
                && (v.y1 - v.y0) >= (y1 - y0) * 0.25
        })
        .map(|v| v.x0)
        .collect();
    let mut x_edges = dedup_coords(v_coords, 4.0);
    if x_edges.len() < 3 {
        x_edges = infer_column_boundaries(&inside_spans, x0, x1);
    } else {
        if x_edges[0] > x0 + 6.0 {
            x_edges.insert(0, x0);
        }
        if x_edges[x_edges.len() - 1] < x1 - 6.0 {
            x_edges.push(x1);
        }
    }

    let num_cols = x_edges.len().saturating_sub(1);
    if !(2..=24).contains(&num_cols) {
        return None;
    }

    if y_edges.len() == 2 {
        let inferred = infer_row_boundaries(&inside_spans, y0, y1);
        if inferred.len() >= 3 {
            y_edges = inferred;
        }
    }

    let num_rows = y_edges.len().saturating_sub(1);
    if num_rows < 2 {
        return None;
    }

    let mut grid: Vec<Vec<String>> = vec![vec![String::new(); num_cols]; num_rows];
    for sp in &inside_spans {
        let r = find_band_index(&y_edges, sp.bbox.center_y());
        let c = find_band_index(&x_edges, sp.bbox.center_x());
        if let (Some(ri), Some(ci)) = (r, c) {
            if !grid[ri][ci].is_empty() {
                grid[ri][ci].push(' ');
            }
            grid[ri][ci].push_str(&sp.text);
        }
    }

    let non_empty_rows: Vec<Vec<String>> = grid
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|c| normalize_technical_text(&c))
                .collect::<Vec<_>>()
        })
        .filter(|row| row.iter().any(|c| !c.is_empty()))
        .collect();
    if non_empty_rows.len() < 2 {
        return None;
    }

    let (headers, rows) = if non_empty_rows.len() >= 3 {
        if let Some(merged) = try_merge_two_row_header(&non_empty_rows[0], &non_empty_rows[1]) {
            (merged, non_empty_rows[2..].to_vec())
        } else {
            (non_empty_rows[0].clone(), non_empty_rows[1..].to_vec())
        }
    } else {
        (non_empty_rows[0].clone(), non_empty_rows[1..].to_vec())
    };
    let mut headers = headers;
    let empty_hdrs = headers.iter().filter(|h| h.is_empty()).count();
    if empty_hdrs == headers.len() {
        return None;
    }
    for (ci, h) in headers.iter_mut().enumerate() {
        if h.is_empty() {
            *h = format!("Col {}", ci + 1);
        }
    }

    if rows.is_empty() {
        return None;
    }

    let caption = find_table_caption(lines, table_box.y0, page.page_number, idx, re_caption);
    let category = classify_table_category(&caption, &headers);
    let id = format!("p{:03}-table-{idx}", page.page_number);

    Some(ExtractedTableSpec {
        id,
        caption,
        category,
        page_start: page.page_number,
        page_end: page.page_number,
        headers,
        rows,
    })
}

fn dedup_coords(mut coords: Vec<f32>, tol: f32) -> Vec<f32> {
    coords.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut out: Vec<f32> = Vec::new();
    for v in coords {
        if let Some(last) = out.last_mut() {
            if (v - *last).abs() <= tol {
                *last = (*last + v) * 0.5;
                continue;
            }
        }
        out.push(v);
    }
    out
}

fn infer_column_boundaries(spans: &[&TextSpan], x0: f32, x1: f32) -> Vec<f32> {
    let mut bins = vec![0usize; ((x1 - x0).ceil().max(1.0) as usize).min(2000)];
    let scale = bins.len() as f32 / (x1 - x0).max(1.0);
    for sp in spans {
        let s = (((sp.bbox.x0 - x0) * scale).floor().max(0.0) as usize).min(bins.len() - 1);
        let e = (((sp.bbox.x1 - x0) * scale).ceil().max(0.0) as usize).min(bins.len() - 1);
        for b in &mut bins[s..=e] {
            *b += 1;
        }
    }
    let mut edges = vec![x0];
    let mut gap_start: Option<usize> = None;
    for (i, &count) in bins.iter().enumerate() {
        if count == 0 {
            if gap_start.is_none() {
                gap_start = Some(i);
            }
        } else if let Some(gs) = gap_start {
            if i - gs >= 6 && gs > 4 && i + 4 < bins.len() {
                let mid = (gs + i) as f32 * 0.5 / scale + x0;
                edges.push(mid);
            }
            gap_start = None;
        }
    }
    edges.push(x1);
    edges
}

fn infer_row_boundaries(spans: &[&TextSpan], y0: f32, y1: f32) -> Vec<f32> {
    let mut cys: Vec<f32> = spans.iter().map(|s| s.bbox.center_y()).collect();
    cys.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let row_centers = dedup_coords(cys, 4.5);
    let mut edges = vec![y0];
    for pair in row_centers.windows(2) {
        edges.push((pair[0] + pair[1]) * 0.5);
    }
    edges.push(y1);
    edges
}

fn find_band_index(edges: &[f32], val: f32) -> Option<usize> {
    if edges.len() < 2 {
        return None;
    }
    (0..edges.len() - 1).find(|&i| val >= edges[i] - 2.0 && val <= edges[i + 1] + 2.0)
}

fn find_table_caption(
    lines: &[TextLine],
    table_y0: f32,
    page_num: usize,
    idx: usize,
    re_caption: &regex::Regex,
) -> String {
    let mut best: Option<(f32, String)> = None;
    for line in lines {
        if line.bbox.y1 <= table_y0 + 2.0 && table_y0 - line.bbox.y1 <= 46.0 {
            let dist = table_y0 - line.bbox.y1;
            if re_caption.is_match(&line.text) && best.as_ref().is_none_or(|(d, _)| dist < *d) {
                best = Some((dist, line.text.clone()));
            }
        }
    }
    best.map(|(_, c)| c)
        .unwrap_or_else(|| format!("Table p{page_num}-{idx}"))
}

/// Classifies a table caption and header set into a canonical `TableCategory`.
pub fn classify_table_category(caption: &str, headers: &[String]) -> TableCategory {
    let cap_low = caption.to_ascii_lowercase();
    let hdr_low = headers
        .iter()
        .map(|h| h.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" | ");

    if cap_low.contains("errata")
        || cap_low.contains("incompatibilit")
        || cap_low.contains("silicon limitation")
    {
        return TableCategory::Errata;
    }
    if cap_low.contains("alternate function")
        || cap_low.contains("pin attribute")
        || cap_low.contains("signals by pin")
        || cap_low.contains("pin assignment")
        || cap_low.contains("pin function")
        || cap_low.contains("pin description")
        || (hdr_low.contains("pin")
            && (hdr_low.contains("iomux")
                || hdr_low.contains("alternate")
                || hdr_low.contains("signal")))
    {
        return TableCategory::PinMux;
    }
    if cap_low.contains("memory map") && !hdr_low.contains("bit7") {
        return TableCategory::MemoryMap;
    }
    if cap_low.contains("register map")
        || cap_low.contains("register set summary")
        || (hdr_low.contains("register name")
            && (hdr_low.contains("address")
                || hdr_low.contains("offset")
                || hdr_low.contains("hex")))
        || (hdr_low.contains("offset") && hdr_low.contains("reset") && hdr_low.contains("type"))
    {
        return TableCategory::RegisterMap;
    }
    if (hdr_low.contains("bit")
        && (hdr_low.contains("field") || hdr_low.contains("name") || hdr_low.contains("d15")))
        || cap_low.contains("field description")
    {
        return TableCategory::Bitfield;
    }
    if cap_low.contains("electrical")
        || cap_low.contains("operating condition")
        || cap_low.contains("absolute maximum")
        || cap_low.contains("timing")
        || cap_low.contains("current consumption")
        || cap_low.contains("thermal")
        || (hdr_low.contains("min") && hdr_low.contains("max") && hdr_low.contains("unit"))
    {
        return TableCategory::Electrical;
    }
    TableCategory::General
}

/// Stitches consecutive tables with identical column counts and `(continued)` captions or matching headers.
pub fn stitch_multipage_tables(tables: Vec<ExtractedTableSpec>) -> Vec<ExtractedTableSpec> {
    let mut stitched: Vec<ExtractedTableSpec> = Vec::new();
    for table in tables {
        if let Some(prev) = stitched.last_mut() {
            let cont_page = table.page_start == prev.page_end + 1;
            let same_cols = prev.headers.len() == table.headers.len();
            let same_headers = prev
                .headers
                .iter()
                .zip(table.headers.iter())
                .all(|(a, b)| a.eq_ignore_ascii_case(b));
            let is_continued = table.caption.to_ascii_lowercase().contains("continued");
            if cont_page
                && same_cols
                && !is_synthetic_pair(&prev.headers)
                && (is_continued
                    || (same_headers
                        && (is_synthetic_page_caption(&table.caption)
                            || same_numbered_table(&prev.caption, &table.caption))))
            {
                prev.page_end = prev.page_end.max(table.page_end);
                prev.rows.extend(table.rows);
                continue;
            }
        }
        stitched.push(table);
    }
    stitched
}

fn try_merge_two_row_header(r0: &[String], r1: &[String]) -> Option<Vec<String>> {
    if r0.len() != r1.len() || !r0.iter().any(String::is_empty) {
        return None;
    }
    let fills_blank = (0..r0.len()).any(|i| r0[i].is_empty() && !r1[i].is_empty());
    if !fills_blank {
        return None;
    }
    for cell in r1 {
        if cell.is_empty() {
            continue;
        }
        if cell.len() > 28 {
            return None;
        }
        if cell
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_digit() || ch == '-' || ch == '+' || ch == '\u{00B1}')
        {
            return None;
        }
    }
    let complementary = (0..r0.len()).any(|i| !r0[i].is_empty() && r1[i].is_empty());
    let all_upper = r1
        .iter()
        .flat_map(|c| c.chars())
        .filter(|ch| ch.is_alphabetic())
        .all(|ch| ch.is_ascii_uppercase());
    if !complementary && !all_upper {
        return None;
    }
    let merged = (0..r0.len())
        .map(|i| {
            if r0[i].is_empty() {
                r1[i].clone()
            } else if r1[i].is_empty() {
                r0[i].clone()
            } else {
                format!("{} {}", r0[i], r1[i])
            }
        })
        .collect();
    Some(merged)
}

fn is_synthetic_page_caption(caption: &str) -> bool {
    caption.starts_with("Table p")
}

fn same_numbered_table(a: &str, b: &str) -> bool {
    if is_synthetic_page_caption(a) || is_synthetic_page_caption(b) {
        return false;
    }
    let mut ai = a.split_whitespace();
    let mut bi = b.split_whitespace();
    let (Some(a0), Some(a1), Some(b0), Some(b1)) = (ai.next(), ai.next(), bi.next(), bi.next())
    else {
        return false;
    };
    let a1_clean = a1.trim_end_matches(['.', ':']);
    let b1_clean = b1.trim_end_matches(['.', ':']);
    a0.eq_ignore_ascii_case(b0) && a1_clean.eq_ignore_ascii_case(b1_clean)
}

fn is_synthetic_pair(headers: &[String]) -> bool {
    headers.iter().filter(|h| h.starts_with("Col ")).count() >= 2
}
