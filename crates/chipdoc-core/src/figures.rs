use crate::cleaner::{assemble_text_lines, slugify};
use crate::model::{BBox, ExtractedTable, FigureRegion, RawPageData, TextLine};
use regex::Regex;
use std::sync::OnceLock;

/// Statistics returned by figure detection on a page.
#[derive(Debug, Default, Clone, Copy)]
pub struct FigureDetectStats {
    pub figures_detected: usize,
    pub spans_suppressed: usize,
}

/// Detects hardware figures (pinouts, block diagrams, timing diagrams, package drawings)
/// on a page by pairing `Figure X-Y.` captions with clustered vector/raster bounding boxes
/// above (or below) the caption, and suppresses floating text spans inside the figure region
/// so they are not dumped as scrambled text into the Markdown body.
pub fn detect_page_figures(
    page: &mut RawPageData,
    tables: &[ExtractedTable],
) -> (Vec<FigureRegion>, FigureDetectStats) {
    detect_page_figures_with_options(page, tables, true)
}

/// Detects hardware figures on a page with optional diagram text-span suppression.
#[allow(clippy::cognitive_complexity, clippy::too_many_lines)]
pub fn detect_page_figures_with_options(
    page: &mut RawPageData,
    tables: &[ExtractedTable],
    suppress_labels: bool,
) -> (Vec<FigureRegion>, FigureDetectStats) {
    let mut stats = FigureDetectStats::default();
    let lines = assemble_text_lines(&page.spans, 2.5);
    if lines.is_empty() {
        return (Vec::new(), stats);
    }

    // Collect graphic/image bounding boxes that are not part of already-extracted tables
    // and are not full-page border frames.
    let page_area = page.width * page.height;
    let mut candidate_art_boxes: Vec<BBox> = Vec::new();
    for &b in page.graphic_bboxes.iter().chain(page.image_bboxes.iter()) {
        if b.area() > page_area * 0.88 || (b.width() < 2.0 && b.height() < 2.0) {
            continue;
        }
        // Exclude top/bottom running header/footer rules
        if b.y1 <= page.height * 0.085 || b.y0 >= page.height * 0.895 {
            continue;
        }
        // Exclude full-width thin divider rules
        if b.width() > page.width * 0.68 && b.height() <= 3.5 {
            continue;
        }
        // Exclude paths inside extracted tables
        if tables.iter().any(|t| t.bbox.overlaps(&b, 2.0)) {
            continue;
        }
        candidate_art_boxes.push(b);
    }

    // Include short non-table grid segments so diagrams drawn with orthogonal stroked segments are detected
    for s in &page.grid_segments {
        let seg_w = (s.x1 - s.x0).abs();
        let seg_h = (s.y1 - s.y0).abs();
        if seg_w.max(seg_h) < 4.0 {
            continue;
        }
        if seg_w <= page.width * 0.65 && s.y0 >= page.height * 0.085 && s.y1 <= page.height * 0.895
        {
            let sb = BBox::new(s.x0, s.y0, s.x1, s.y1);
            if !tables.iter().any(|t| t.bbox.overlaps(&sb, 2.0)) {
                candidate_art_boxes.push(sb);
            }
        }
    }

    // Include vertical diagram/pinout text spans inside the page body so LQFP/QFN pinout
    // diagrams bridge vertical pin labels between the package outline and the figure caption.
    for sp in &page.spans {
        if sp.is_vertical
            && !sp.consumed
            && sp.bbox.x0 > page.width * 0.085
            && sp.bbox.x1 < page.width * 0.885
            && sp.bbox.y0 >= page.height * 0.085
            && sp.bbox.y1 <= page.height * 0.895
            && !tables.iter().any(|t| t.bbox.overlaps(&sp.bbox, 2.0))
        {
            candidate_art_boxes.push(sp.bbox);
        }
    }

    let mut figures = Vec::new();
    let mut claimed_regions: Vec<BBox> = Vec::new();
    let is_toc_or_lof_page = is_list_of_figures_or_toc_page(page, &lines);
    if is_toc_or_lof_page {
        return (figures, stats);
    }

    for (line_idx, line) in lines.iter().enumerate() {
        if tables
            .iter()
            .any(|tb| tb.bbox.contains_center_of(&line.bbox, 3.0))
        {
            continue;
        }
        if has_wrapped_toc_leader_below(page, &line.bbox) {
            continue;
        }

        let Some((fig_num, caption_text)) = parse_valid_figure_caption(line) else {
            continue;
        };

        // Check if there is a side-by-side sibling figure caption on the same horizontal baseline
        let (col_x0, col_x1) = find_caption_column_bounds(lines.as_slice(), line_idx, page.width);

        // Determine the vertical search window above the caption (`[y_limit_top, line.bbox.y0]`)
        // Stop at any preceding heading, table, figure caption, body paragraph, or already-claimed figure region.
        let mut y_limit_top = page.height * 0.085;
        for prev in lines[..line_idx].iter().rev() {
            if (prev.bbox.y0 - line.bbox.y0).abs() <= 15.0
                || prev.bbox.x1 < col_x0
                || prev.bbox.x0 > col_x1
            {
                continue;
            }
            let prev_t = prev.text.trim();
            if parse_valid_figure_caption(prev).is_some()
                || prev_t.starts_with("Table ")
                || is_prose_or_heading(prev, page.width)
            {
                y_limit_top = y_limit_top.max(prev.bbox.y1 + 2.0);
                break;
            }
        }
        for tb in tables {
            if tb.bbox.y1 <= line.bbox.y0 + 4.0 && tb.bbox.x1 >= col_x0 && tb.bbox.x0 <= col_x1 {
                y_limit_top = y_limit_top.max(tb.bbox.y1 + 4.0);
            }
        }
        for cr in &claimed_regions {
            if cr.y1 <= line.bbox.y0 + 6.0 && cr.x1 >= col_x0 + 8.0 && cr.x0 <= col_x1 - 8.0 {
                y_limit_top = y_limit_top.max(cr.y1 + 4.0);
            }
        }

        // Gather unclaimed art boxes inside `[y_limit_top, line.bbox.y0 + 8.0]` (caption BELOW figure)
        let mut above_boxes: Vec<BBox> = candidate_art_boxes
            .iter()
            .copied()
            .filter(|b| {
                let cx = b.center_x();
                cx >= col_x0
                    && cx <= col_x1
                    && b.y0 >= y_limit_top - 6.0
                    && b.y1 <= line.bbox.y0 + 8.0
                    && !claimed_regions.iter().any(|cr| cr.overlaps(b, 1.0))
            })
            .collect();
        above_boxes.sort_by(|a, b| b.y1.partial_cmp(&a.y1).unwrap_or(std::cmp::Ordering::Equal));

        let has_large_above_art = above_boxes
            .iter()
            .any(|b| b.width() >= 120.0 && b.height() >= 80.0);
        let max_above_caption_gap = if has_large_above_art { 250.0 } else { 95.0 };
        let max_above_cluster_gap = if has_large_above_art { 180.0 } else { 55.0 };

        let mut art_region: Option<BBox> = None;
        if let Some(&first) = above_boxes.first() {
            if line.bbox.y0 - first.y1 <= max_above_caption_gap {
                let mut acc = first;
                for &b in above_boxes.iter().skip(1) {
                    if acc.y0 - b.y1 <= max_above_cluster_gap {
                        acc = acc.union(&b);
                    }
                }
                art_region = Some(acc);
            }
        }

        // Include diagram/pinout labels (including vertical pin spans) around `region` if art exists above
        if let Some(mut region) = art_region {
            region = expand_region_with_diagram_labels(
                region,
                &page.spans,
                &lines[..line_idx],
                y_limit_top,
                line.bbox.y0,
                col_x0,
                col_x1,
                page.width,
            );
            if region.height() < 20.0 || region.width() < 35.0 {
                art_region = None;
            } else {
                art_region = Some(region);
            }
        }

        // Fallback: if no art region exists above the caption, search BELOW or ALONGSIDE the caption
        // (handles manuals where `Figure X.` captions are placed at the top or left-margin sidebar of the diagram).
        if art_region.is_none() {
            let is_left_sidebar_caption = line.bbox.x1 <= page.width * 0.32;
            let mut y_limit_bottom = page.height * 0.895;
            for next in lines.iter().skip(line_idx + 1) {
                if (next.bbox.y0 - line.bbox.y0).abs() <= 15.0
                    || next.bbox.x1 < col_x0
                    || next.bbox.x0 > col_x1
                {
                    continue;
                }
                let next_t = next.text.trim();
                let is_next_fig_or_tbl =
                    parse_valid_figure_caption(next).is_some() || next_t.starts_with("Table ");
                if is_left_sidebar_caption
                    && !is_next_fig_or_tbl
                    && next.bbox.x1 <= page.width * 0.32
                {
                    continue;
                }
                if is_next_fig_or_tbl || is_prose_or_heading(next, page.width) {
                    y_limit_bottom = y_limit_bottom.min(next.bbox.y0 - 2.0);
                    break;
                }
            }
            for tb in tables {
                if tb.bbox.y0 >= line.bbox.y1 - 4.0 && tb.bbox.x1 >= col_x0 && tb.bbox.x0 <= col_x1
                {
                    y_limit_bottom = y_limit_bottom.min(tb.bbox.y0 - 4.0);
                }
            }
            for cr in &claimed_regions {
                if cr.y0 >= line.bbox.y1 - 6.0 && cr.x1 >= col_x0 + 8.0 && cr.x0 <= col_x1 - 8.0 {
                    y_limit_bottom = y_limit_bottom.min(cr.y0 - 4.0);
                }
            }

            let min_art_y0 = if is_left_sidebar_caption {
                line.bbox.y0 - 45.0
            } else {
                line.bbox.y0 - 12.0
            };
            let mut below_boxes: Vec<BBox> = candidate_art_boxes
                .iter()
                .copied()
                .filter(|b| {
                    let cx = b.center_x();
                    let alongside_sidebar = is_left_sidebar_caption
                        && b.x0 >= line.bbox.x1 - 12.0
                        && b.y0 <= line.bbox.y1 + 30.0
                        && b.y1 >= line.bbox.y0 - 30.0;
                    cx >= col_x0
                        && cx <= col_x1
                        && (b.y0 >= min_art_y0 || alongside_sidebar)
                        && b.y1 <= y_limit_bottom + 6.0
                        && !claimed_regions.iter().any(|cr| cr.overlaps(b, 1.0))
                })
                .collect();
            below_boxes
                .sort_by(|a, b| a.y0.partial_cmp(&b.y0).unwrap_or(std::cmp::Ordering::Equal));

            let has_large_below_art = below_boxes
                .iter()
                .any(|b| b.width() >= 120.0 && b.height() >= 80.0);
            let max_below_caption_gap = if has_large_below_art { 180.0 } else { 95.0 };

            let mut below_region: Option<BBox> = None;
            if let Some(&first) = below_boxes.first() {
                if first.y0 - line.bbox.y1 <= max_below_caption_gap {
                    let mut acc = first;
                    for &b in below_boxes.iter().skip(1) {
                        if b.y0 - acc.y1 <= 55.0 {
                            acc = acc.union(&b);
                        }
                    }
                    below_region = Some(acc);
                }
            }

            if let Some(mut region) = below_region {
                region = expand_region_with_diagram_labels(
                    region,
                    &page.spans,
                    &lines[line_idx + 1..],
                    line.bbox.y1,
                    y_limit_bottom,
                    col_x0,
                    col_x1,
                    page.width,
                );
                if region.height() >= 20.0 && region.width() >= 35.0 {
                    art_region = Some(region);
                }
            }
        }

        if let Some(region) = art_region {
            if region.height() >= 20.0 && region.width() >= 35.0 {
                let full_bbox = region
                    .union(&line.bbox)
                    .expand(8.0, 6.0, page.width, page.height);
                claimed_regions.push(full_bbox);

                // Suppress text spans inside the figure region (or only the caption span when label suppression is disabled
                // or when the region is a prose callout box containing >= 3 long sentences without diagram sub-boxes)
                let prose_lines_in_region = lines
                    .iter()
                    .filter(|l| {
                        region.contains_center_of(&l.bbox, 2.0)
                            && l.text.trim().len() > 60
                            && l.text.contains(['.', ',', ';'])
                    })
                    .count();
                let internal_art_boxes = candidate_art_boxes
                    .iter()
                    .filter(|b| region.overlaps(b, 1.0))
                    .count();
                let is_prose_callout_box = prose_lines_in_region >= 3 && internal_art_boxes <= 2;

                let effective_suppress = suppress_labels && !is_prose_callout_box;
                let suppress_bbox = if effective_suppress {
                    full_bbox
                } else {
                    line.bbox
                };
                for sp in page.spans.iter_mut() {
                    if !sp.consumed && suppress_bbox.contains_center_of(&sp.bbox, 2.0) {
                        sp.consumed = true;
                        if effective_suppress {
                            stats.spans_suppressed += 1;
                        }
                    }
                }

                let fig_slug = slugify(&caption_text);
                let fig_id = format!("fig-{}", fig_num.replace('.', "-"));
                let rel_path = format!(
                    "assets/figures/p{:03}-{}.png",
                    page.page_number,
                    if fig_slug.len() > 48 {
                        &fig_slug[..48]
                    } else {
                        &fig_slug
                    }
                );

                stats.figures_detected += 1;
                figures.push(FigureRegion {
                    id: fig_id,
                    caption: caption_text,
                    page_number: page.page_number,
                    bbox: full_bbox,
                    image_rel_path: Some(rel_path),
                    section_file: String::new(),
                    line_number: 0,
                });
            }
        }
    }

    // Suppress any unconsumed CAD/diagram text spans embedded inside large raster images (`image_bboxes`)
    if suppress_labels {
        for img_box in &page.image_bboxes {
            if img_box.width() >= 80.0 && img_box.height() >= 60.0 {
                for sp in page.spans.iter_mut() {
                    if !sp.consumed && img_box.contains_center_of(&sp.bbox, 2.0) {
                        let st = sp.text.trim();
                        if !st.starts_with("Figure") && !st.starts_with("Table") {
                            sp.consumed = true;
                            stats.spans_suppressed += 1;
                        }
                    }
                }
            }
        }
    }

    (figures, stats)
}

fn find_caption_column_bounds(lines: &[TextLine], line_idx: usize, page_w: f32) -> (f32, f32) {
    let line = &lines[line_idx];
    for (other_idx, other) in lines.iter().enumerate() {
        if other_idx == line_idx {
            continue;
        }
        if (other.bbox.y0 - line.bbox.y0).abs() <= 15.0
            && (other.bbox.center_x() - line.bbox.center_x()).abs() >= 40.0
            && parse_valid_figure_caption(other).is_some()
        {
            let mid_x = (line.bbox.x1.min(other.bbox.x1) + line.bbox.x0.max(other.bbox.x0)) * 0.5;
            if line.bbox.center_x() < other.bbox.center_x() {
                return (0.0, mid_x.max(line.bbox.x1));
            } else {
                return (mid_x.min(line.bbox.x0), page_w);
            }
        }
    }
    (0.0, page_w)
}

#[allow(clippy::too_many_arguments)]
fn expand_region_with_diagram_labels(
    mut region: BBox,
    spans: &[crate::model::TextSpan],
    window_lines: &[TextLine],
    y_min: f32,
    y_max: f32,
    col_x0: f32,
    col_x1: f32,
    page_w: f32,
) -> BBox {
    let base_region = region;
    for l in window_lines {
        if l.bbox.y0 >= y_min
            && l.bbox.y1 <= y_max
            && l.bbox.x0 >= col_x0 - 4.0
            && l.bbox.x1 <= col_x1 + 4.0
            && l.bbox.y0 >= base_region.y0 - 85.0
            && l.bbox.y1 <= base_region.y1 + 85.0
            && l.bbox.x0 >= base_region.x0 - 85.0
            && l.bbox.x1 <= base_region.x1 + 85.0
            && !is_prose_or_heading(l, page_w)
            && parse_valid_figure_caption(l).is_none()
        {
            region = region.union(&l.bbox);
        }
    }
    for sp in spans {
        if !sp.consumed
            && sp.bbox.y0 >= y_min - 2.0
            && sp.bbox.y1 <= y_max + 2.0
            && sp.bbox.center_x() >= col_x0
            && sp.bbox.center_x() <= col_x1
            && sp.bbox.y0 >= base_region.y0 - 85.0
            && sp.bbox.y1 <= base_region.y1 + 85.0
            && sp.bbox.x0 >= base_region.x0 - 85.0
            && sp.bbox.x1 <= base_region.x1 + 85.0
            && sp.text.len() <= 45
        {
            region = region.union(&sp.bbox);
        }
    }
    region
}

fn is_list_of_figures_or_toc_page(page: &RawPageData, lines: &[TextLine]) -> bool {
    for l in lines.iter().take(6) {
        let low = l.text.trim().to_ascii_lowercase();
        if low == "list of figures"
            || low == "list of tables"
            || low == "contents"
            || low == "table of contents"
            || low.ends_with("list of figures")
        {
            return true;
        }
    }
    let dot_leader_spans = page
        .spans
        .iter()
        .filter(|sp| sp.text.contains(". . .") || sp.text.contains("...."))
        .count();
    if dot_leader_spans >= 4 {
        return true;
    }
    let fig_caption_lines = lines
        .iter()
        .filter(|l| parse_valid_figure_caption(l).is_some())
        .count();
    fig_caption_lines >= 6 && page.image_bboxes.is_empty()
}

fn has_wrapped_toc_leader_below(page: &RawPageData, line_bbox: &BBox) -> bool {
    page.spans.iter().any(|sp| {
        (sp.text.contains(". . .") || sp.text.contains("...."))
            && sp.bbox.y0 >= line_bbox.y0 - 2.0
            && sp.bbox.y0 <= line_bbox.y1 + 20.0
    })
}

fn parse_valid_figure_caption(line: &TextLine) -> Option<(String, String)> {
    let raw_t = line.text.trim();
    if raw_t.contains("...") || raw_t.contains(". . .") {
        return None;
    }
    let t = raw_t.trim_start_matches(['.', '\u{2022}', '-']).trim();

    static RE_FIG_CAP: OnceLock<Regex> = OnceLock::new();
    static RE_FIG_VERB: OnceLock<Regex> = OnceLock::new();
    let re = RE_FIG_CAP.get_or_init(|| {
        Regex::new(r"^(?:Figure|Fig\.?)\s*(\d+(?:[-\.]\d+)*)(?:([.:])\s*(.*)|\s+(.+))$")
            .expect("valid regex")
    });
    let re_verb = RE_FIG_VERB.get_or_init(|| {
        Regex::new(
            r"^(?i)(?:shows?|is|are|was|were|illustrates?|depicts?|describes?|gives?|lists?|provides?|represents?|can|may|in|on|at|to|for|with|and|or)\b",
        )
        .expect("valid regex")
    });

    let caps = re.captures(t)?;
    if caps.get(2).is_none() && !line.is_bold {
        return None;
    }

    let fig_num = caps.get(1)?.as_str().to_string();
    let rest = caps
        .get(3)
        .or_else(|| caps.get(4))
        .map(|m| m.as_str().trim())
        .unwrap_or("");

    let first_word = rest.split_whitespace().next().unwrap_or("");
    let starts_lower_non_tech = rest.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && !first_word
            .chars()
            .skip(1)
            .any(|c| c.is_ascii_uppercase() || c == '.');

    if rest.is_empty()
        || rest.starts_with(')')
        || rest.starts_with(',')
        || rest.starts_with(';')
        || starts_lower_non_tech
        || re_verb.is_match(rest)
    {
        return None;
    }

    let punct = caps.get(2).map(|m| m.as_str()).unwrap_or(".");
    let normalized_caption = format!("Figure {fig_num}{punct} {rest}");
    Some((fig_num, normalized_caption))
}

fn is_prose_or_heading(line: &TextLine, page_width: f32) -> bool {
    static RE_SEC_HEAD: OnceLock<Regex> = OnceLock::new();
    let re =
        RE_SEC_HEAD.get_or_init(|| Regex::new(r"^\d+(?:\.\d+)*\s+[A-Z]").expect("valid regex"));

    let text = line.text.trim();
    if (line.is_bold || line.font_size >= 10.0) && re.is_match(text) {
        return true;
    }
    if line.is_bold
        && line.font_size >= 10.5
        && line.bbox.x0 <= page_width * 0.22
        && text.len() >= 12
    {
        return true;
    }
    if (text.starts_with("• ")
        || text.starts_with("- ")
        || text.starts_with("Note")
        || text.starts_with("CAUTION")
        || text.starts_with("WARNING"))
        && line.bbox.x0 <= page_width * 0.25
    {
        return true;
    }
    if text.len() >= 62 && text.matches('=').count() < 2 {
        let words: Vec<&str> = text.split_whitespace().collect();
        let lower_words = words
            .iter()
            .filter(|w| {
                w.len() >= 2
                    && w.chars().all(|c| {
                        c.is_ascii_lowercase() || matches!(c, ',' | '.' | ';' | ':' | '(' | ')')
                    })
            })
            .count();
        return words.len() >= 9 && lower_words * 2 >= words.len();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TextSpan;

    #[test]
    fn test_reject_prose_figure_reference() {
        let mut page = RawPageData {
            page_number: 1,
            width: 612.0,
            height: 792.0,
            spans: vec![
                TextSpan {
                    text:
                        "Figure 4-1 shows the internal clock distribution network for the device."
                            .to_string(),
                    bbox: BBox::new(72.0, 220.0, 500.0, 232.0),
                    font_size: 10.0,
                    is_bold: false,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
                TextSpan {
                    text: "Figure 89.".to_string(),
                    bbox: BBox::new(72.0, 240.0, 140.0, 252.0),
                    font_size: 10.0,
                    is_bold: false,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
            ],
            grid_segments: Vec::new(),
            graphic_bboxes: vec![BBox::new(100.0, 120.0, 460.0, 205.0)],
            image_bboxes: Vec::new(),
            links: Vec::new(),
        };

        let (figures, stats) = detect_page_figures(&mut page, &[]);
        assert!(figures.is_empty());
        assert_eq!(stats.figures_detected, 0);
        assert!(page.spans.iter().all(|s| !s.consumed));
    }

    #[test]
    fn test_stacked_caption_above_figures_do_not_steal_art() {
        let mut page = RawPageData {
            page_number: 2,
            width: 612.0,
            height: 792.0,
            spans: vec![
                TextSpan {
                    text: "Figure 1-1. Top Level Block Diagram".to_string(),
                    bbox: BBox::new(100.0, 100.0, 320.0, 112.0),
                    font_size: 9.5,
                    is_bold: true,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
                TextSpan {
                    text: "CPU_CORE".to_string(),
                    bbox: BBox::new(180.0, 160.0, 240.0, 170.0),
                    font_size: 8.0,
                    is_bold: false,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
                TextSpan {
                    text: "Figure 1-2. Clock Tree Diagram".to_string(),
                    bbox: BBox::new(100.0, 260.0, 300.0, 272.0),
                    font_size: 9.5,
                    is_bold: true,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
                TextSpan {
                    text: "PLL_CLK".to_string(),
                    bbox: BBox::new(180.0, 320.0, 235.0, 330.0),
                    font_size: 8.0,
                    is_bold: false,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
            ],
            grid_segments: Vec::new(),
            graphic_bboxes: vec![
                BBox::new(100.0, 120.0, 450.0, 240.0),
                BBox::new(100.0, 280.0, 450.0, 400.0),
            ],
            image_bboxes: Vec::new(),
            links: Vec::new(),
        };

        let (figures, stats) = detect_page_figures(&mut page, &[]);
        assert_eq!(stats.figures_detected, 2);
        assert_eq!(figures.len(), 2);
        assert_eq!(figures[0].id, "fig-1-1");
        assert!(figures[0].bbox.y1 < 255.0);
        assert_eq!(figures[1].id, "fig-1-2");
        assert!(figures[1].bbox.y0 > 250.0);
        assert!(figures[1].bbox.y1 >= 400.0);
    }

    #[test]
    fn test_body_prose_below_figure_not_swallowed() {
        let mut page = RawPageData {
            page_number: 3,
            width: 612.0,
            height: 792.0,
            spans: vec![
                TextSpan {
                    text: "Figure 2-1. Timing Waveform".to_string(),
                    bbox: BBox::new(100.0, 100.0, 280.0, 112.0),
                    font_size: 9.5,
                    is_bold: true,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
                TextSpan {
                    text: "tSU".to_string(),
                    bbox: BBox::new(150.0, 155.0, 175.0, 165.0),
                    font_size: 8.0,
                    is_bold: false,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
                // Wrapped prose line without trailing period (>= 62 chars and >= 9 words)
                TextSpan {
                    text: "The timing parameters shown in the diagram above are guaranteed by design across"
                        .to_string(),
                    bbox: BBox::new(72.0, 250.0, 520.0, 262.0),
                    font_size: 10.0,
                    is_bold: false,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
                // Short continuation line after the wrapped prose line
                TextSpan {
                    text: "all operating temperatures.".to_string(),
                    bbox: BBox::new(72.0, 265.0, 210.0, 277.0),
                    font_size: 10.0,
                    is_bold: false,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
            ],
            grid_segments: Vec::new(),
            graphic_bboxes: vec![BBox::new(100.0, 120.0, 450.0, 220.0)],
            image_bboxes: Vec::new(),
            links: Vec::new(),
        };

        let (figures, _stats) = detect_page_figures(&mut page, &[]);
        assert_eq!(figures.len(), 1);
        assert!(figures[0].bbox.y1 < 240.0);
        assert!(!page.spans[2].consumed);
        assert!(!page.spans[3].consumed);
    }

    #[test]
    fn test_side_by_side_and_left_sidebar_figure_captions() {
        let mut page = RawPageData {
            page_number: 6,
            width: 595.0,
            height: 842.0,
            spans: vec![
                TextSpan {
                    text: "Figure 3. Sequence for".to_string(),
                    bbox: BBox::new(56.0, 405.0, 141.0, 415.0),
                    font_size: 9.0,
                    is_bold: true,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
                TextSpan {
                    text: "VBUS power sense.".to_string(),
                    bbox: BBox::new(56.0, 417.0, 135.0, 427.0),
                    font_size: 9.0,
                    is_bold: false,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
            ],
            grid_segments: Vec::new(),
            graphic_bboxes: Vec::new(),
            image_bboxes: vec![BBox::new(169.0, 402.0, 538.0, 623.0)],
            links: Vec::new(),
        };
        let (figures, _) = detect_page_figures(&mut page, &[]);
        assert_eq!(figures.len(), 1);
        assert_eq!(figures[0].id, "fig-3");
        assert!(figures[0].bbox.x1 > 500.0);
    }
}
