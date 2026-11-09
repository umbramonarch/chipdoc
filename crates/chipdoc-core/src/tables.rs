use crate::cleaner::{assemble_text_lines, normalize_technical_text};
use crate::model::{BBox, ExtractedTable, GridSegment, RawPageData, TextLine, TextSpan};
use regex::Regex;
use std::sync::OnceLock;

/// Extracts structured tables from a single page using vector grid geometry
/// (`GridSegment` horizontal/vertical rules) and text span coordinate alignment.
/// Marks all `TextSpan`s consumed by extracted tables (and their captions) as `consumed = true`.
pub fn extract_page_tables(page: &mut RawPageData) -> Vec<ExtractedTable> {
    extract_page_tables_with_profile(page, &crate::profile::DocProfile::default())
}

/// Extracts structured tables from a single page using vector grid geometry and a `DocProfile`.
pub fn extract_page_tables_with_profile(
    page: &mut RawPageData,
    profile: &crate::profile::DocProfile,
) -> Vec<ExtractedTable> {
    let lines = assemble_text_lines(&page.spans, 2.5);
    if lines.is_empty() {
        return Vec::new();
    }

    // 1. Cluster horizontal grid segments into candidate table regions
    let mut candidate_regions = detect_grid_table_regions_with_profile(
        &page.grid_segments,
        &lines,
        page.width,
        page.height,
        profile,
    );

    // Sort candidate regions top-to-bottom
    candidate_regions.sort_by(|a, b| {
        a.bbox
            .y0
            .partial_cmp(&b.bbox.y0)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut extracted = Vec::new();
    for (idx, cand) in candidate_regions.into_iter().enumerate() {
        if let Some(table) = build_table_from_region(page, &lines, cand, idx + 1, profile) {
            extracted.push(table);
        }
    }

    extracted
}

#[derive(Debug, Clone)]
struct CandidateTableRegion {
    bbox: BBox,
    h_rules: Vec<f32>,
    v_rules: Vec<f32>,
    caption: Option<String>,
    caption_bbox: Option<BBox>,
}

fn is_table_caption(text: &str) -> bool {
    let t = text.trim();
    if t.contains("...") || t.contains(". . .") {
        return false;
    }
    static RE_TAB_CAP: OnceLock<Regex> = OnceLock::new();
    static RE_TAB_PROSE_VERB: OnceLock<Regex> = OnceLock::new();
    let re = RE_TAB_CAP
        .get_or_init(|| Regex::new(r"^Table\s+\d+(?:[-\.]\d+)*(.*)$").expect("valid regex"));
    let re_verb = RE_TAB_PROSE_VERB.get_or_init(|| {
        Regex::new(
            r"^(?i)(?:shows?|gives?|lists?|describes?|is|are|provides?|summarizes?|defines?|contains?|in|on|for|and)\b",
        )
        .expect("valid regex")
    });

    let Some(caps) = re.captures(t) else {
        return false;
    };
    let raw_tail = caps.get(1).map(|m| m.as_str()).unwrap_or("");
    if raw_tail
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == ',' || c == ')' || c == ';')
    {
        return false;
    }

    let rest = raw_tail.trim_start_matches(|c: char| {
        c == '.' || c == ':' || c == '-' || c == '–' || c.is_whitespace()
    });
    if rest.is_empty() {
        return false;
    }
    let first_word = rest.split_whitespace().next().unwrap_or("");
    let starts_lower_non_tech = rest.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && !first_word
            .chars()
            .skip(1)
            .any(|c| c.is_ascii_uppercase() || c == '.');
    if starts_lower_non_tech || re_verb.is_match(rest) {
        return false;
    }

    let low = rest.to_ascii_lowercase();
    if low.ends_with(';')
        || low.ends_with("major update.")
        || low.ends_with("minor update.")
        || low.ends_with("updated.")
        || low.ends_with("added.")
        || low.ends_with("removed.")
    {
        return false;
    }
    if rest.contains(':') {
        const REV_NOTES: &[&str] = &[
            "removed",
            "updated",
            "added",
            "modified",
            "changed",
            "replaced",
            "deleted",
            "corrected",
            "renamed",
            "clarified",
            "major update",
            "minor update",
        ];
        if REV_NOTES.iter().any(|kw| low.contains(kw)) {
            return false;
        }
    }

    true
}

fn is_figure_caption_line(text: &str) -> bool {
    static RE_FIG_LINE: OnceLock<Regex> = OnceLock::new();
    let re = RE_FIG_LINE.get_or_init(|| {
        Regex::new(r"^\s*[.\u{2022}\-]?\s*(?:Figure|Fig\.?)\s*\d+(?:[-\.]\d+)*(?:[.:]|\s+[A-Za-z])")
            .expect("valid regex")
    });
    let t = text.trim();
    !t.contains("...") && !t.contains(". . .") && re.is_match(t)
}

pub(crate) fn is_bit_number_header_line(text: &str) -> bool {
    static RE_BIT_HDR: OnceLock<Regex> = OnceLock::new();
    let re = RE_BIT_HDR.get_or_init(|| {
        Regex::new(
            r"^(?:(?i:bits?)\s+)?(?:63\s+62\s+61\s+60|47\s+46\s+45\s+44|31\s+30\s+29\s+28|23\s+22\s+21\s+20|15\s+14\s+13\s+12|7\s+6\s+5\s+4(?:\s+3\s+2\s+1\s+0)?|0\s+1\s+2\s+3(?:\s+4\s+5\s+6\s+7)?|8\s+9\s+10\s+11|16\s+17\s+18\s+19)\b",
        )
        .expect("valid regex")
    });
    re.is_match(text.trim())
}

/// Groups horizontal and vertical vector segments into distinct table regions on the page.
#[allow(clippy::too_many_lines)]
fn detect_grid_table_regions_with_profile(
    segments: &[GridSegment],
    lines: &[TextLine],
    page_w: f32,
    page_h: f32,
    profile: &crate::profile::DocProfile,
) -> Vec<CandidateTableRegion> {
    let custom_offset_res: Vec<Regex> = profile
        .registers
        .offset_line_regexes
        .iter()
        .filter_map(|pat| Regex::new(pat).ok())
        .collect();
    let min_h_len = (page_w * 0.18).max(65.0);
    let top_margin = page_h * 0.065;
    let bottom_margin = page_h * 0.925;

    // Collect raw horizontal segments outside running header/footer margins, including per-cell border segments
    let mut raw_h: Vec<GridSegment> = segments
        .iter()
        .copied()
        .filter(|s| {
            s.is_horizontal && (s.x1 - s.x0) >= 6.0 && s.y0 >= top_margin && s.y1 <= bottom_margin
        })
        .collect();

    if raw_h.len() < 2 {
        return Vec::new();
    }

    // Merge collinear horizontal cell-border segments on the same Y band BEFORE filtering by min_h_len.
    // Group into 1.8pt Y bands first and sort each band left-to-right by x0 so sub-pixel y0 jitter never drops rules.
    raw_h.sort_by(|a, b| a.y0.partial_cmp(&b.y0).unwrap_or(std::cmp::Ordering::Equal));
    let mut y_bands: Vec<Vec<GridSegment>> = Vec::new();
    for seg in raw_h {
        if let Some(band) = y_bands.last_mut() {
            if (seg.y0 - band[0].y0).abs() <= 1.8 {
                band.push(seg);
                continue;
            }
        }
        y_bands.push(vec![seg]);
    }
    let mut merged_h: Vec<GridSegment> = Vec::new();
    for mut band in y_bands {
        band.sort_by(|a, b| a.x0.partial_cmp(&b.x0).unwrap_or(std::cmp::Ordering::Equal));
        for seg in band {
            if let Some(last) = merged_h.last_mut() {
                if (seg.y0 - last.y0).abs() <= 1.8 && seg.x0 <= last.x1 + 6.0 {
                    last.x0 = last.x0.min(seg.x0);
                    last.x1 = last.x1.max(seg.x1);
                    continue;
                }
            }
            merged_h.push(seg);
        }
    }

    let mut h_segs: Vec<GridSegment> = merged_h
        .into_iter()
        .filter(|s| (s.x1 - s.x0) >= min_h_len)
        .collect();

    if h_segs.len() < 2 {
        return Vec::new();
    }

    h_segs.sort_by(|a, b| a.y0.partial_cmp(&b.y0).unwrap_or(std::cmp::Ordering::Equal));

    // Group horizontal segments into vertically connected table clusters
    let mut clusters: Vec<Vec<GridSegment>> = Vec::new();
    for seg in h_segs {
        if let Some(last_cluster) = clusters.last_mut() {
            let prev_y = last_cluster.last().map(|s| s.y0).unwrap_or(seg.y0);
            let cluster_x0 = last_cluster
                .iter()
                .map(|s| s.x0)
                .fold(f32::INFINITY, f32::min);
            let cluster_x1 = last_cluster
                .iter()
                .map(|s| s.x1)
                .fold(f32::NEG_INFINITY, f32::max);
            let h_overlap = (seg.x1.min(cluster_x1) - seg.x0.max(cluster_x0)).max(0.0);

            let has_bridging_v_rule = segments.iter().any(|v| {
                !v.is_horizontal
                    && v.x0 >= cluster_x0 - 6.0
                    && v.x1 <= cluster_x1 + 6.0
                    && v.y0 <= prev_y + 5.0
                    && v.y1 >= seg.y0 - 5.0
            });
            let same_table_width =
                (seg.x0 - cluster_x0).abs() <= 8.0 && (seg.x1 - cluster_x1).abs() <= 8.0;
            let max_y_gap = if has_bridging_v_rule || same_table_width {
                560.0
            } else {
                180.0
            };
            let cluster_width = (cluster_x1 - cluster_x0).max(1.0);
            let y_gap = seg.y0 - prev_y;

            // Check if there is an intervening table/figure caption, heading, register metadata,
            // bit-number header, callout header, or body prose line between prev_y and seg.y0.
            let repeated_bf_header = last_cluster.len() >= 2
                && !has_bridging_v_rule
                && has_bitfield_header_band_below(lines, seg.y0, cluster_x0, cluster_x1);
            let has_intervening_break = repeated_bf_header
                || lines.iter().any(|l| {
                    if l.bbox.center_y() <= prev_y + 2.0 || l.bbox.center_y() >= seg.y0 - 2.0 {
                        return false;
                    }
                    let t = l.text.trim();
                    let caption_break = is_table_caption(&l.text)
                        && (!has_bridging_v_rule || l.bbox.x0 <= cluster_x0 + 40.0);
                    if caption_break
                        || is_figure_caption_line(t)
                        || is_major_heading_line(l)
                        || crate::registers::extract_register_name_from_heading_or_caption(t)
                            .is_some()
                        || t.starts_with("Address offset")
                        || t.starts_with("Address:")
                        || t.starts_with("Offset:")
                        || t.starts_with("Offset =")
                        || t.starts_with("Reset value")
                        || t.starts_with("Reset:")
                        || t.starts_with("System reset value")
                        || t.starts_with("Backup domain reset")
                        || t.starts_with("CSR ")
                        || is_prose_bitfield_line(t)
                        || is_bit_number_header_line(t)
                        || custom_offset_res.iter().any(|re| re.is_match(t))
                    {
                        return true;
                    }
                    if !has_bridging_v_rule {
                        if matches!(t, "Note" | "NOTE" | "CAUTION" | "WARNING")
                            || t.starts_with("Note:")
                            || t.starts_with("NOTE:")
                        {
                            return true;
                        }
                        if y_gap > 16.0
                            && l.bbox.x0 <= cluster_x0 + 25.0
                            && l.bbox.width() > cluster_width * 0.48
                            && t.len() > 45
                            && t.split_whitespace().count() >= 7
                        {
                            return true;
                        }
                    }
                    false
                });

            if y_gap <= max_y_gap && h_overlap >= 40.0 && !has_intervening_break {
                last_cluster.push(seg);
                continue;
            }
        }
        clusters.push(vec![seg]);
    }

    let mut regions = Vec::new();
    for cluster in clusters {
        let h_rules = dedup_coords(cluster.iter().map(|s| s.y0).collect(), 3.0);
        if h_rules.len() < 2 {
            continue;
        }

        let x0 = cluster.iter().map(|s| s.x0).fold(f32::INFINITY, f32::min);
        let x1 = cluster
            .iter()
            .map(|s| s.x1)
            .fold(f32::NEG_INFINITY, f32::max);
        let y0 = *h_rules.first().unwrap();
        let y1 = *h_rules.last().unwrap();

        if (x1 - x0) < min_h_len || (y1 - y0) < 12.0 {
            continue;
        }

        let bbox = BBox::new(x0, y0, x1, y1);

        // Collect vertical segments intersecting this table's bounding box
        let mut v_coords: Vec<f32> = segments
            .iter()
            .filter(|s| {
                !s.is_horizontal
                    && (s.y1 - s.y0) >= 6.0
                    && s.x0 >= bbox.x0 - 6.0
                    && s.x1 <= bbox.x1 + 6.0
                    && s.y1 >= bbox.y0 - 6.0
                    && s.y0 <= bbox.y1 + 6.0
            })
            .map(|s| s.x0)
            .collect();

        // Also include recurring cell-border X junctions from horizontal segments inside this table's bbox
        let mut h_junctions: Vec<f32> = Vec::new();
        for s in segments {
            if s.is_horizontal
                && (s.x1 - s.x0) >= 12.0
                && s.y0 >= bbox.y0 - 4.0
                && s.y1 <= bbox.y1 + 4.0
                && s.x0 >= bbox.x0 - 4.0
                && s.x1 <= bbox.x1 + 4.0
            {
                h_junctions.push(s.x0);
                h_junctions.push(s.x1);
            }
        }
        h_junctions.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        // Keep junction X coordinates that appear at least twice across rows
        let mut j_idx = 0;
        while j_idx < h_junctions.len() {
            let base = h_junctions[j_idx];
            let mut count = 1usize;
            let mut sum = base;
            while j_idx + count < h_junctions.len()
                && (h_junctions[j_idx + count] - base).abs() <= 2.5
            {
                sum += h_junctions[j_idx + count];
                count += 1;
            }
            if count >= 2 {
                v_coords.push(sum / (count as f32));
            }
            j_idx += count;
        }

        let v_rules = dedup_coords(v_coords, 4.0);

        // Find any "Table X-Y." caption immediately above `bbox.y0` (within 45 pt)
        let mut caption = None;
        let mut caption_bbox = None;
        let mut fallback_heading = None;
        let mut preceded_by_figure_caption = false;
        for line in lines.iter().rev() {
            if line.bbox.y1 <= bbox.y0 + 8.0 && (bbox.y0 - line.bbox.y0) <= 95.0 {
                let lt = line.text.trim();
                if (bbox.y0 - line.bbox.y0) <= 45.0 && is_table_caption(lt) {
                    caption = Some(line.text.clone());
                    caption_bbox = Some(line.bbox);
                    break;
                }
                if is_figure_caption_line(lt) {
                    preceded_by_figure_caption = true;
                    break;
                }
                if is_major_heading_line(line)
                    || crate::registers::extract_register_name_from_heading_or_caption(lt).is_some()
                {
                    fallback_heading = Some(lt.to_string());
                    break;
                }
                if lt.len() > 68 && lt.split_whitespace().count() >= 10 {
                    break;
                }
            }
        }

        // If the grid cluster is uncaptioned and associated with a `Figure X` caption
        // (above within 95pt, inside bbox, or below within 95pt without an intervening table/heading),
        // it is a vector block diagram, pinout, or schematic figure, not a table.
        if caption.is_none() {
            let has_figure_caption_inside = lines.iter().any(|line| {
                line.bbox.y0 >= bbox.y0 - 4.0
                    && line.bbox.y1 <= bbox.y1 + 4.0
                    && is_figure_caption_line(line.text.trim())
            });
            let mut has_figure_caption_below = false;
            for line in lines {
                if line.bbox.y0 >= bbox.y1 - 8.0 && line.bbox.y0 <= bbox.y1 + 190.0 {
                    let lt = line.text.trim();
                    if is_figure_caption_line(lt) {
                        has_figure_caption_below = true;
                        break;
                    }
                    let words: Vec<&str> = lt.split_whitespace().collect();
                    let lower_words = words
                        .iter()
                        .filter(|w| w.chars().next().is_some_and(|c| c.is_ascii_lowercase()))
                        .count();
                    if is_table_caption(lt)
                        || is_major_heading_line(line)
                        || (lt.len() > 68 && words.len() >= 10 && lower_words * 2 >= words.len())
                    {
                        break;
                    }
                }
            }
            if preceded_by_figure_caption || has_figure_caption_inside || has_figure_caption_below {
                continue;
            }
            caption = fallback_heading;
        }

        regions.push(CandidateTableRegion {
            bbox,
            h_rules,
            v_rules,
            caption,
            caption_bbox,
        });
    }

    regions
}

fn is_major_heading_line(line: &TextLine) -> bool {
    static RE_SEC: OnceLock<Regex> = OnceLock::new();
    let re = RE_SEC.get_or_init(|| Regex::new(r"^\d+(?:\.\d+)*\s+[A-Z]").expect("valid regex"));
    (line.is_bold || line.font_size >= 9.5) && re.is_match(line.text.trim())
}

fn is_prose_bitfield_line(text: &str) -> bool {
    static RE_PROSE_BF: OnceLock<Regex> = OnceLock::new();
    let re = RE_PROSE_BF.get_or_init(|| {
        Regex::new(r"^(?:[-•*]\s*)?Bits?\s+\d+(?:\s*[:\-–]\s*\d+)?\b").expect("valid regex")
    });
    re.is_match(text.trim())
}

fn has_bitfield_header_band_below(
    lines: &[TextLine],
    y_top: f32,
    cluster_x0: f32,
    cluster_x1: f32,
) -> bool {
    let mut joined = String::new();
    for l in lines {
        let cy = l.bbox.center_y();
        if cy >= y_top - 16.0
            && cy <= y_top + 22.0
            && l.bbox.x0 >= cluster_x0 - 8.0
            && l.bbox.x1 <= cluster_x1 + 8.0
        {
            if !joined.is_empty() {
                joined.push(' ');
            }
            joined.push_str(l.text.trim());
        }
    }
    let low = joined.to_ascii_lowercase();
    (low.starts_with("bits ") || low.starts_with("bit ") || low.contains(" bits "))
        && (low.contains("name")
            || low.contains("field")
            || (low.contains("description") && (low.contains("type") || low.contains("reset"))))
        && (low.contains("description") || low.contains("type") || low.contains("reset"))
}

fn prepend_unboxed_header_band(page: &RawPageData, cand: &mut CandidateTableRegion) {
    let above_spans: Vec<TextSpan> = page
        .spans
        .iter()
        .filter(|s| {
            let cx = s.bbox.center_x();
            let cy = s.bbox.center_y();
            !s.consumed
                && cx >= cand.bbox.x0 - 4.0
                && cx <= cand.bbox.x1 + 4.0
                && cy >= cand.bbox.y0 - 18.0
                && cy <= cand.bbox.y0 - 0.5
                && cand
                    .caption_bbox
                    .as_ref()
                    .is_none_or(|cb| !cb.contains_center_of(&s.bbox, 2.0))
        })
        .cloned()
        .collect();
    if above_spans.is_empty() {
        return;
    }
    let above_lines = assemble_text_lines(&above_spans, 2.2);
    let Some(hline) = above_lines.last() else {
        return;
    };
    let lt = hline.text.trim();
    if is_table_caption(lt)
        || is_figure_caption_line(lt)
        || is_major_heading_line(hline)
        || crate::registers::extract_register_name_from_heading_or_caption(lt).is_some()
    {
        return;
    }
    const HEADER_KWS: &[&str] = &[
        "bit",
        "bits",
        "name",
        "field",
        "description",
        "type",
        "access",
        "reset",
        "offset",
        "register",
        "symbol",
        "parameter",
        "min",
        "typ",
        "max",
        "unit",
        "units",
        "pin",
        "function",
        "value",
        "default",
    ];
    let kw_hits = lt
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|w| !w.is_empty())
        .filter(|w| HEADER_KWS.contains(&w.to_ascii_lowercase().as_str()))
        .count();
    if kw_hits >= 2 {
        let new_y0 = (hline.bbox.y0 - 1.5).min(cand.bbox.y0 - 5.5);
        cand.bbox.y0 = new_y0;
        cand.h_rules.insert(0, new_y0);
    }
}

fn looks_like_sliced_prose_table(
    internal_lines: &[TextLine],
    headers: &[String],
    body_rows: &[Vec<String>],
) -> bool {
    if internal_lines.len() > 4 || body_rows.len() > 2 {
        return false;
    }
    if headers.iter().chain(body_rows.iter().flatten()).any(|c| {
        let t = c.trim();
        matches!(t, "." | "," | ";" | ":" | "in" | "or" | "and" | "for")
            || t.starts_with(", ")
            || t.starts_with(". ")
    }) {
        return true;
    }
    let joined: String = internal_lines
        .iter()
        .map(|l| l.text.trim())
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    joined.contains("is shown in")
        || joined.contains("please refer to")
        || joined.contains("for more information")
        || joined.contains("see figure")
        || joined.contains("see appendix")
}

fn looks_like_code_listing(lines: &[TextLine]) -> bool {
    if lines.len() < 3 {
        return false;
    }
    static RE_CODE_LINE: OnceLock<Regex> = OnceLock::new();
    let re = RE_CODE_LINE.get_or_init(|| {
        Regex::new(
            r"^(?:\d{1,4}\s+)?(?:#include|#define|int\b|void\b|char\b|uint\d+_t\b|int\d+_t\b|bool\b|static\b|const\b|struct\b|if\s*\(|for\s*\(|while\s*\(|switch\s*\(|return\b|//|/\*|\}|\{|[a-z_][a-z0-9_]*\s*\([^)]*\)\s*;)",
        )
        .expect("valid regex")
    });
    let code_lines = lines
        .iter()
        .filter(|l| {
            let t = l.text.trim();
            re.is_match(t) || t.ends_with(");") || t.ends_with(" {") || t == "}"
        })
        .count();
    code_lines >= 2 && code_lines * 4 >= lines.len()
}

fn build_table_from_region(
    page: &mut RawPageData,
    page_lines: &[TextLine],
    mut cand: CandidateTableRegion,
    ordinal: usize,
    profile: &crate::profile::DocProfile,
) -> Option<ExtractedTable> {
    prepend_unboxed_header_band(page, &mut cand);

    // Gather all unconsumed spans inside the table bounding box
    let table_spans: Vec<TextSpan> = page
        .spans
        .iter()
        .filter(|s| !s.consumed && cand.bbox.contains_center_of(&s.bbox, 3.0))
        .cloned()
        .collect();

    if table_spans.len() < 2 {
        return None;
    }

    // Ignore visual 32-bit/16-bit register bit-box diagrams ("31 30 29 28 ...") so they are handled
    // by `suppress_visual_register_bitboxes` instead of being emitted as noisy 16-column tables.
    let internal_lines = assemble_text_lines(&table_spans, 2.2);
    if looks_like_visual_register_bitbox(
        &internal_lines,
        page_lines,
        &cand.bbox,
        &cand.caption,
        &profile.registers.access_tokens,
    ) {
        return None;
    }

    let has_explicit_table_caption = cand.caption_bbox.is_some();

    // Reject uncaptioned non-table regions (Callout/Note boxes, Mini-TOCs/Printed TOCs, CAD title blocks)
    if !has_explicit_table_caption {
        // Callout / Note boxes
        if cand.h_rules.len() <= 3
            && cand.v_rules.len() < 3
            && internal_lines.iter().any(|l| {
                let t = l.text.trim();
                t.starts_with("Note")
                    || t.starts_with("NOTE")
                    || t.starts_with("CAUTION")
                    || t.starts_with("WARNING")
            })
        {
            return None;
        }

        // Mini-TOCs / Printed TOCs
        static RE_CHAP: OnceLock<Regex> = OnceLock::new();
        let re_chap =
            RE_CHAP.get_or_init(|| Regex::new(r"\bChapter\s+\d+\b").expect("valid regex"));
        let toc_like_count = internal_lines
            .iter()
            .filter(|l| {
                let t = l.text.trim();
                t.contains("...") || t.contains(". . .") || re_chap.is_match(t)
            })
            .count();
        if !internal_lines.is_empty() && toc_like_count * 100 >= internal_lines.len() * 30 {
            return None;
        }

        // Mechanical CAD drawings (title-block markers)
        let has_cad_marker = internal_lines.iter().any(|l| {
            let u = l.text.to_ascii_uppercase();
            u.contains("UNLESS OTHERWISE SPECIFIED")
                || u.contains("THIRD ANGLE PROJECTION")
                || u.contains("DIMENSIONS ARE IN")
                || u.contains("SEATING PLANE")
                || u.contains("GAGE PLANE")
        });
        if has_cad_marker {
            return None;
        }
        if cand.v_rules.len() < 3 && looks_like_code_listing(&internal_lines) {
            return None;
        }
    }

    let strict_grid = profile.layout.strict_table_grid;

    // Determine row intervals `[y_top, y_bottom]` from horizontal rules
    let row_intervals = build_row_intervals(&cand.h_rules, &internal_lines, strict_grid);
    if row_intervals.is_empty() {
        return None;
    }

    // Determine column intervals `[x_left, x_right]` from vertical rules + span alignment
    let col_intervals = build_column_intervals(
        &cand.bbox,
        &cand.v_rules,
        &table_spans,
        &row_intervals,
        strict_grid,
    );
    if col_intervals.len() < 2 {
        return None;
    }

    let raw_rows = build_rows_with_vertical_merges(
        &table_spans,
        &row_intervals,
        &col_intervals,
        &page.grid_segments,
    );

    if raw_rows.is_empty() || (raw_rows.len() == 1 && !row_looks_like_bitfield_data(&raw_rows[0])) {
        return None;
    }

    // Reject uncaptioned sparse mechanical CAD grids (>= 12 columns and < 22% non-empty cells)
    if !has_explicit_table_caption && col_intervals.len() >= 12 {
        let total_cells = raw_rows.len() * col_intervals.len();
        let non_empty_cells: usize = raw_rows
            .iter()
            .flat_map(|r| r.iter())
            .filter(|c| !c.trim().is_empty())
            .count();
        if total_cells > 0 && non_empty_cells * 100 < total_cells * 22 {
            return None;
        }
    }

    // Flatten multi-level headers if the top 2 rows are both header rows (e.g., "-40°C" over "TYP | MAX")
    let (mut headers, mut body_rows) = split_and_flatten_headers(raw_rows);
    if headers.is_empty() || body_rows.is_empty() {
        return None;
    }
    if !has_explicit_table_caption
        && looks_like_sliced_prose_table(&internal_lines, &headers, &body_rows)
    {
        return None;
    }

    // Strip pure navigation link columns (such as TI's `Section: Go` column or profile nav headers)
    strip_navigation_columns_with_profile(
        &mut headers,
        &mut body_rows,
        &profile.layout.nav_column_headers,
    );

    // Drop completely empty columns
    drop_empty_columns(&mut headers, &mut body_rows);
    infer_missing_spec_headers(&mut headers);

    if headers.len() < 2 || body_rows.is_empty() {
        return None;
    }

    // Mark spans inside this table and its caption as consumed
    for sp in page.spans.iter_mut() {
        if cand.bbox.contains_center_of(&sp.bbox, 3.0) {
            sp.consumed = true;
        }
        if let Some(cap_box) = &cand.caption_bbox {
            if cap_box.contains_center_of(&sp.bbox, 2.5) {
                sp.consumed = true;
            }
        }
    }

    let id = extract_table_id(cand.caption.as_deref(), page.page_number, ordinal);

    Some(ExtractedTable {
        id,
        caption: cand.caption,
        page_start: page.page_number,
        page_end: page.page_number,
        bbox: cand.bbox,
        headers,
        rows: body_rows,
        section_file: String::new(),
        line_number: 0,
    })
}

fn looks_like_visual_register_bitbox(
    internal_lines: &[TextLine],
    page_lines: &[TextLine],
    bbox: &BBox,
    caption: &Option<String>,
    custom_access_tokens: &[String],
) -> bool {
    if let Some(cap) = caption {
        if cap.trim().starts_with("Table ") {
            return false;
        }
    }
    static RE_BITS: OnceLock<Regex> = OnceLock::new();
    let re = RE_BITS.get_or_init(|| {
        Regex::new(
            r"\b(?:63\s+62\s+61\s+60|47\s+46\s+45\s+44|31\s+30\s+29\s+28|23\s+22\s+21\s+20|15\s+14\s+13\s+12|7\s+6\s+5\s+4\s+3\s+2\s+1\s+0|0\s+1\s+2\s+3\s+4\s+5\s+6\s+7)\b",
        )
        .expect("valid regex")
    });
    if internal_lines.iter().any(|l| re.is_match(&l.text)) {
        return true;
    }
    if page_lines.iter().any(|l| {
        l.bbox.y1 >= bbox.y0 - 22.0
            && l.bbox.y0 <= bbox.y1
            && l.bbox.horizontal_overlap(bbox) >= 30.0
            && re.is_match(&l.text)
    }) {
        return true;
    }
    if internal_lines.iter().any(|l| {
        let tokens: Vec<&str> = l.text.split_whitespace().collect();
        tokens.len() >= 4
            && tokens
                .iter()
                .all(|tok| is_bitbox_access_or_reserved_token(tok, custom_access_tokens))
    }) {
        return true;
    }
    false
}

pub(crate) fn is_bitbox_access_or_reserved_token(tok: &str, custom_tokens: &[String]) -> bool {
    const KNOWN_ACCESS_TOKENS: &[&str] = &[
        "rw", "r", "w", "rc_w0", "rc_w1", "rs", "rt_w", "t", "Res.", "Res", "RESERVED", "Reserved",
        "WARL", "WLRL", "WPRI", "W1C", "W1S", "RO", "RW", "WO", "R/W", "HS", "HC", "R/W-0h",
        "RO-0h", "WO-0h", "RW1C-0h",
    ];
    KNOWN_ACCESS_TOKENS.contains(&tok)
        || custom_tokens.iter().any(|ct| ct.eq_ignore_ascii_case(tok))
        || {
            static RE_ACC_TOK: OnceLock<Regex> = OnceLock::new();
            let re = RE_ACC_TOK.get_or_init(|| {
                Regex::new(
                    r"^(?:R/W|RO|WO|RW1C|RW1S|W1C|W1S|WARL|WLRL|WPRI|RW|R|W)-[0-9A-Fa-fXxhb]+$",
                )
                .expect("valid regex")
            });
            re.is_match(tok)
        }
}

fn build_rows_with_vertical_merges(
    table_spans: &[TextSpan],
    row_intervals: &[(f32, f32)],
    col_intervals: &[(f32, f32)],
    grid_segments: &[GridSegment],
) -> Vec<Vec<String>> {
    let num_rows = row_intervals.len();
    let num_cols = col_intervals.len();
    let mut col_spans: Vec<Vec<TextSpan>> = vec![Vec::new(); num_cols];
    for sp in table_spans {
        let cy = sp.bbox.center_y();
        if cy < row_intervals[0].0 - 1.5 || cy > row_intervals[num_rows - 1].1 + 1.5 {
            continue;
        }
        let cx = sp.bbox.center_x();
        let mut best_col: Option<(usize, f32)> = None;
        for (c_idx, &(cx0, cx1)) in col_intervals.iter().enumerate() {
            let overlap = (sp.bbox.x1.min(cx1) - sp.bbox.x0.max(cx0)).max(0.0);
            let score = if overlap > 0.0 {
                overlap + if cx >= cx0 && cx <= cx1 { 1000.0 } else { 0.0 }
            } else if cx >= cx0 - 2.0 && cx <= cx1 + 2.0 {
                0.1
            } else {
                0.0
            };
            if score > 0.0 && best_col.is_none_or(|(_, best_s)| score > best_s) {
                best_col = Some((c_idx, score));
            }
        }
        if let Some((c_idx, _)) = best_col {
            col_spans[c_idx].push(sp.clone());
        }
    }

    // Reassign horizontally merged (`colspan`) bands where an internal vertical rule exists elsewhere in the table
    // but is absent across a row band and a span straddles the boundary.
    if num_cols >= 3 {
        rebalance_colspan_spans(&mut col_spans, row_intervals, col_intervals, grid_segments);
    }

    let mut col_has_div = vec![vec![true; num_cols]; num_rows];
    for r in 1..num_rows {
        let y_div = (row_intervals[r - 1].1 + row_intervals[r].0) * 0.5;
        let mut any_ruled = false;
        let mut row_divs = vec![false; num_cols];
        for (c, &(cx0, cx1)) in col_intervals.iter().enumerate() {
            let min_cov = ((cx1 - cx0).max(1.0) * 0.35).min(12.0);
            let has_seg = grid_segments.iter().any(|s| {
                s.is_horizontal
                    && (s.y0 - y_div).abs() <= 3.2
                    && (s.x1.min(cx1) - s.x0.max(cx0)) >= min_cov
            });
            row_divs[c] = has_seg;
            if has_seg {
                any_ruled = true;
            }
        }
        if any_ruled {
            col_has_div[r] = row_divs;
        }
    }

    let mut grid_cells = vec![vec![String::new(); num_cols]; num_rows];
    for c in 0..num_cols {
        let mut r_start = 0usize;
        while r_start < num_rows {
            let mut r_end = r_start;
            while r_end + 1 < num_rows && !col_has_div[r_end + 1][c] {
                r_end += 1;
            }
            let y_top = row_intervals[r_start].0;
            let y_bot = row_intervals[r_end].1;
            let span_rows = r_end - r_start + 1;
            let bucket: Vec<TextSpan> = col_spans[c]
                .iter()
                .filter(|s| {
                    let cy = s.bbox.center_y();
                    cy >= y_top - 1.5 && cy <= y_bot + 1.5
                })
                .cloned()
                .collect();

            if !bucket.is_empty() {
                let occupied_subrows = (r_start..=r_end)
                    .filter(|&r| {
                        let (ry0, ry1) = row_intervals[r];
                        bucket.iter().any(|s| {
                            let cy = s.bbox.center_y();
                            cy >= ry0 - 1.0 && cy <= ry1 + 1.0
                        })
                    })
                    .count();
                if span_rows >= 4 && occupied_subrows == span_rows {
                    for r in r_start..=r_end {
                        let (ry0, ry1) = row_intervals[r];
                        let sub: Vec<TextSpan> = bucket
                            .iter()
                            .filter(|s| {
                                let cy = s.bbox.center_y();
                                cy >= ry0 - 1.5 && cy <= ry1 + 1.5
                            })
                            .cloned()
                            .collect();
                        if !sub.is_empty() {
                            grid_cells[r][c] = format_cell_text(&sub);
                        }
                    }
                } else {
                    let text = format_cell_text(&bucket);
                    if !text.is_empty() {
                        if span_rows > 1 && text.len() <= 65 {
                            for cell in grid_cells.iter_mut().take(r_end + 1).skip(r_start) {
                                cell[c].clone_from(&text);
                            }
                        } else {
                            grid_cells[r_start][c] = text;
                        }
                    }
                }
            }
            r_start = r_end + 1;
        }
    }

    grid_cells
        .into_iter()
        .filter(|row| row.iter().any(|c| !c.trim().is_empty()))
        .collect()
}

fn rebalance_colspan_spans(
    col_spans: &mut [Vec<TextSpan>],
    row_intervals: &[(f32, f32)],
    col_intervals: &[(f32, f32)],
    grid_segments: &[GridSegment],
) {
    let num_cols = col_intervals.len();
    let table_y0 = row_intervals.first().map(|r| r.0).unwrap_or(0.0);
    let table_y1 = row_intervals.last().map(|r| r.1).unwrap_or(0.0);

    // Check which internal column boundaries `c` (between col c and c+1) have a vertical rule anywhere in the table
    let mut has_table_v_rule = vec![false; num_cols - 1];
    for (c, flag) in has_table_v_rule.iter_mut().enumerate() {
        let x_div = col_intervals[c].1;
        *flag = grid_segments.iter().any(|s| {
            !s.is_horizontal
                && (s.x0 - x_div).abs() <= 3.5
                && s.y1 >= table_y0 + 4.0
                && s.y0 <= table_y1 - 4.0
                && (s.y1 - s.y0) >= 10.0
        });
    }
    if !has_table_v_rule.iter().any(|&b| b) {
        return;
    }

    for &(ry0, ry1) in row_intervals {
        let mut merged_b = vec![false; num_cols - 1];
        for c in 0..(num_cols - 1) {
            if !has_table_v_rule[c] {
                continue;
            }
            let x_div = col_intervals[c].1;
            let min_v = ((ry1 - ry0).max(1.0) * 0.35).min(8.0);
            let has_v_in_row = grid_segments.iter().any(|s| {
                !s.is_horizontal
                    && (s.x0 - x_div).abs() <= 3.5
                    && (s.y1.min(ry1) - s.y0.max(ry0)) >= min_v
            });
            if !has_v_in_row {
                let straddles = col_spans[c]
                    .iter()
                    .chain(col_spans[c + 1].iter())
                    .any(|sp| {
                        let cy = sp.bbox.center_y();
                        cy >= ry0 - 1.5
                            && cy <= ry1 + 1.5
                            && sp.bbox.x0 < x_div - 3.5
                            && sp.bbox.x1 > x_div + 3.5
                    });
                if straddles {
                    merged_b[c] = true;
                }
            }
        }
        // Propagate adjacent unruled boundaries within the same row band if any boundary in an unruled run straddles
        for c in 0..(num_cols - 1) {
            if merged_b[c] {
                let mut left = c;
                while left > 0 && has_table_v_rule[left - 1] {
                    let x_div = col_intervals[left - 1].1;
                    let min_v = ((ry1 - ry0).max(1.0) * 0.35).min(8.0);
                    let has_v = grid_segments.iter().any(|s| {
                        !s.is_horizontal
                            && (s.x0 - x_div).abs() <= 3.5
                            && (s.y1.min(ry1) - s.y0.max(ry0)) >= min_v
                    });
                    if !has_v {
                        merged_b[left - 1] = true;
                        left -= 1;
                    } else {
                        break;
                    }
                }
                let mut right = c + 1;
                while right < num_cols - 1 && has_table_v_rule[right] {
                    let x_div = col_intervals[right].1;
                    let min_v = ((ry1 - ry0).max(1.0) * 0.35).min(8.0);
                    let has_v = grid_segments.iter().any(|s| {
                        !s.is_horizontal
                            && (s.x0 - x_div).abs() <= 3.5
                            && (s.y1.min(ry1) - s.y0.max(ry0)) >= min_v
                    });
                    if !has_v {
                        merged_b[right] = true;
                        right += 1;
                    } else {
                        break;
                    }
                }
            }
        }

        let mut c_start = 0usize;
        while c_start < num_cols - 1 {
            if !merged_b[c_start] {
                c_start += 1;
                continue;
            }
            let mut c_end = c_start + 1;
            while c_end < num_cols - 1 && merged_b[c_end] {
                c_end += 1;
            }
            for src_col in (c_start + 1)..=c_end {
                let mut kept = Vec::new();
                let mut moved = Vec::new();
                for sp in col_spans[src_col].drain(..) {
                    let cy = sp.bbox.center_y();
                    if cy >= ry0 - 1.5 && cy <= ry1 + 1.5 {
                        moved.push(sp);
                    } else {
                        kept.push(sp);
                    }
                }
                col_spans[src_col] = kept;
                col_spans[c_start].extend(moved);
            }
            c_start = c_end + 1;
        }
    }
}

fn build_row_intervals(h_rules: &[f32], lines: &[TextLine], strict_grid: bool) -> Vec<(f32, f32)> {
    let mut intervals = Vec::new();
    for w in h_rules.windows(2) {
        let y0 = w[0];
        let y1 = w[1];
        if (y1 - y0) >= 5.0 {
            intervals.push((y0, y1));
        }
    }

    // If a table only has top, header-bottom, and bottom rules (<= 3 intervals) but many text lines,
    // subdivide large intervals that don't have internal horizontal rules when every line starts at left edge.
    if !strict_grid && intervals.len() <= 2 && lines.len() >= 4 {
        let mut refined = Vec::new();
        for (y0, y1) in intervals {
            let band_lines: Vec<&TextLine> = lines
                .iter()
                .filter(|l| l.bbox.center_y() >= y0 && l.bbox.center_y() <= y1)
                .collect();
            if band_lines.len() >= 3 && (y1 - y0) > 36.0 {
                for (i, bl) in band_lines.iter().enumerate() {
                    let top = if i == 0 {
                        y0
                    } else {
                        (band_lines[i - 1].bbox.y1 + bl.bbox.y0) * 0.5
                    };
                    let bot = if i + 1 == band_lines.len() {
                        y1
                    } else {
                        (bl.bbox.y1 + band_lines[i + 1].bbox.y0) * 0.5
                    };
                    refined.push((top, bot));
                }
            } else {
                refined.push((y0, y1));
            }
        }
        return refined;
    }

    intervals
}

fn build_column_intervals(
    table_bbox: &BBox,
    v_rules: &[f32],
    spans: &[TextSpan],
    row_intervals: &[(f32, f32)],
    strict_grid: bool,
) -> Vec<(f32, f32)> {
    // Filter vertical rules to those inside or bounding the table
    let mut x_bounds: Vec<f32> = v_rules
        .iter()
        .copied()
        .filter(|&x| x >= table_bbox.x0 - 4.0 && x <= table_bbox.x1 + 4.0)
        .collect();

    if x_bounds
        .first()
        .is_none_or(|&x| (x - table_bbox.x0).abs() > 8.0)
    {
        x_bounds.insert(0, table_bbox.x0);
    }
    if x_bounds
        .last()
        .is_none_or(|&x| (x - table_bbox.x1).abs() > 8.0)
    {
        x_bounds.push(table_bbox.x1);
    }
    x_bounds = dedup_coords(x_bounds, 6.0);

    if strict_grid {
        return x_bounds
            .windows(2)
            .filter(|w| (w[1] - w[0]) >= 10.0)
            .map(|w| (w[0], w[1]))
            .collect();
    }

    // If vertical rules already divide the table into >= 3 columns, check whether any wide column
    // contains multiple distinct header/body columns without vertical lines.
    if x_bounds.len() >= 4 {
        let mut cols = Vec::new();
        let header_slice = &row_intervals[..2.min(row_intervals.len())];
        let body_slice = if row_intervals.len() > 1 {
            &row_intervals[1..]
        } else {
            &[]
        };

        for w in x_bounds.windows(2) {
            let (wx0, wx1) = (w[0], w[1]);
            if (wx1 - wx0) < 10.0 {
                continue;
            }
            if (wx1 - wx0) > 110.0 && x_bounds.len() <= 7 && !header_slice.is_empty() {
                let mut best_phrases: Vec<(f32, f32)> = Vec::new();
                for &(hy0, hy1) in header_slice {
                    let mut h_spans: Vec<&TextSpan> = spans
                        .iter()
                        .filter(|s| {
                            let cy = s.bbox.center_y();
                            let cx = s.bbox.center_x();
                            cy >= hy0 - 1.5 && cy <= hy1 + 1.5 && cx >= wx0 + 1.0 && cx <= wx1 - 1.0
                        })
                        .collect();
                    h_spans.sort_by(|a, b| {
                        a.bbox
                            .x0
                            .partial_cmp(&b.bbox.x0)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
                    let mut phrases: Vec<(f32, f32)> = Vec::new();
                    for sp in h_spans {
                        if let Some(last) = phrases.last_mut() {
                            if sp.bbox.x0 - last.1 < 9.0 {
                                last.1 = last.1.max(sp.bbox.x1);
                                continue;
                            }
                        }
                        phrases.push((sp.bbox.x0, sp.bbox.x1));
                    }
                    if phrases.len() > best_phrases.len() {
                        best_phrases = phrases;
                    }
                }

                if best_phrases.len() >= 2 {
                    let mids: Vec<f32> = best_phrases
                        .windows(2)
                        .map(|p| (p[0].1 + p[1].0) * 0.5)
                        .collect();
                    let mut active_body_rows = 0usize;
                    let mut cut_body_rows = 0usize;
                    for &(by0, by1) in body_slice {
                        let b_spans: Vec<&TextSpan> = spans
                            .iter()
                            .filter(|s| {
                                let cy = s.bbox.center_y();
                                let cx = s.bbox.center_x();
                                cy >= by0 - 1.5
                                    && cy <= by1 + 1.5
                                    && cx >= wx0 + 1.0
                                    && cx <= wx1 - 1.0
                            })
                            .collect();
                        if b_spans.is_empty() {
                            continue;
                        }
                        active_body_rows += 1;
                        let row_cut = mids.iter().any(|&mid| {
                            b_spans
                                .iter()
                                .any(|sp| sp.bbox.x0 + 2.0 < mid && sp.bbox.x1 - 2.0 > mid)
                        });
                        if row_cut {
                            cut_body_rows += 1;
                        }
                    }

                    if active_body_rows > 0 && cut_body_rows * 5 <= active_body_rows * 4 {
                        let mut bounds = Vec::with_capacity(mids.len() + 2);
                        bounds.push(wx0);
                        bounds.extend(mids);
                        bounds.push(wx1);
                        for sub in bounds.windows(2) {
                            if (sub[1] - sub[0]) >= 10.0 {
                                cols.push((sub[0], sub[1]));
                            }
                        }
                        continue;
                    }
                }
            }
            cols.push((wx0, wx1));
        }
        return cols;
    }

    // Fallback for tables without vertical rules: cluster horizontal span intervals across rows
    let span_refs: Vec<&TextSpan> = spans.iter().collect();
    discover_unruled_column_tracks(&span_refs, row_intervals, table_bbox.x0, table_bbox.x1)
}

fn discover_unruled_column_tracks(
    span_slice: &[&TextSpan],
    row_intervals: &[(f32, f32)],
    min_x: f32,
    max_x: f32,
) -> Vec<(f32, f32)> {
    let mut intervals: Vec<(f32, f32)> = Vec::new();
    for &(ry0, ry1) in row_intervals.iter().take(15) {
        let mut row_spans: Vec<&TextSpan> = span_slice
            .iter()
            .copied()
            .filter(|s| {
                let cy = s.bbox.center_y();
                let cx = s.bbox.center_x();
                cy >= ry0 - 1.0 && cy <= ry1 + 1.0 && cx >= min_x - 2.0 && cx <= max_x + 2.0
            })
            .collect();
        row_spans.sort_by(|a, b| {
            a.bbox
                .x0
                .partial_cmp(&b.bbox.x0)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        // Merge spans on the same line that are separated by normal word spaces (< 8 pt)
        let mut row_phrases: Vec<(f32, f32)> = Vec::new();
        for sp in row_spans {
            if let Some(last) = row_phrases.last_mut() {
                if sp.bbox.x0 - last.1 <= 7.5 {
                    last.1 = last.1.max(sp.bbox.x1);
                    continue;
                }
            }
            row_phrases.push((sp.bbox.x0, sp.bbox.x1));
        }
        // Only use rows that have >= 2 distinct horizontal phrases (ignore full-width banner rows)
        if row_phrases.len() >= 2 {
            intervals.extend(row_phrases);
        }
    }

    if intervals.is_empty() {
        return Vec::new();
    }

    // Merge overlapping X-intervals across rows to discover natural column tracks
    intervals.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut col_tracks: Vec<(f32, f32)> = Vec::new();
    for (x0, x1) in intervals {
        if let Some(last) = col_tracks.last_mut() {
            if x0 <= last.1 + 4.0 {
                last.1 = last.1.max(x1);
                continue;
            }
        }
        col_tracks.push((x0, x1));
    }

    if col_tracks.len() < 2 {
        return Vec::new();
    }

    let mut result = Vec::with_capacity(col_tracks.len());
    for i in 0..col_tracks.len() {
        let left = if i == 0 {
            min_x
        } else {
            (col_tracks[i - 1].1 + col_tracks[i].0) * 0.5
        };
        let right = if i + 1 == col_tracks.len() {
            max_x
        } else {
            (col_tracks[i].1 + col_tracks[i + 1].0) * 0.5
        };
        result.push((left, right));
    }
    result
}

/// Joins spans inside a single table cell, repairing mid-identifier line wraps (`GEN_EVENT\n0` -> `GEN_EVENT0`).
fn format_cell_text(cell_spans: &[TextSpan]) -> String {
    let lines = assemble_text_lines(cell_spans, 2.2);
    if lines.is_empty() {
        return String::new();
    }
    if lines.len() == 1 {
        return sanitize_markdown_cell(&lines[0].text);
    }

    let mut out = String::new();
    for (idx, line) in lines.iter().enumerate() {
        let t = line.text.trim();
        if t.is_empty() {
            continue;
        }
        if idx == 0 {
            out.push_str(t);
            continue;
        }

        // Check for mid-identifier wrap inside a narrow column:
        // e.g. "GEN_EVENT" + "0" -> "GEN_EVENT0", or "SYSCTL_" + "C1105" -> "SYSCTL_C1105"
        if should_join_without_space(&out, t) {
            out.push_str(t);
        } else if is_enum_value_line(t) {
            out.push_str("; ");
            out.push_str(t);
        } else {
            out.push(' ');
            out.push_str(t);
        }
    }

    sanitize_markdown_cell(&out)
}

fn should_join_without_space(prev: &str, next: &str) -> bool {
    let prev_trim = prev.trim();
    let next_trim = next.trim();
    if prev_trim.is_empty() || next_trim.is_empty() {
        return false;
    }
    // Case 1: prev ends with '_' or '-', or next starts with '_' (e.g. "SPI0_CS3_CD" + "_MISO3")
    if prev_trim.ends_with('_') || prev_trim.ends_with('-') || next_trim.starts_with('_') {
        return true;
    }
    // Case 2: prev is a single uppercase identifier token containing '_' (like "GEN_EVENT")
    // or a package/pin code (like "DGS2" + "8" -> "DGS28") and next is a short suffix
    let prev_all_ident_chars = !prev_trim.contains(' ')
        && prev_trim
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    let next_all_ident_chars = !next_trim.contains(' ')
        && next_trim
            .chars()
            .all(|c| c.is_ascii_digit() || c.is_ascii_uppercase() || c == '_');

    let prev_is_ident = prev_all_ident_chars && prev_trim.contains('_');
    let next_is_short_suffix = next_all_ident_chars && next_trim.len() <= 3;
    let pkg_digit_wrap = prev_all_ident_chars
        && prev_trim.len() >= 3
        && prev_trim.chars().any(|c| c.is_ascii_uppercase())
        && next_trim.len() <= 2
        && next_trim.chars().all(|c| c.is_ascii_digit());

    // Case 3: long uppercase identifier wrapped across two lines inside a narrow column
    // (e.g. "FACTORYRESETCMDAC" + "CESS" -> "FACTORYRESETCMDACCESS")
    let long_ident_wrap = prev_all_ident_chars
        && prev_trim.len() >= 10
        && next_all_ident_chars
        && next_trim.len() <= 8
        && !next_trim.eq_ignore_ascii_case("RESERVED");

    // Case 4: parenthesized word wrapped right before closing ')' (e.g. "SDIO (standar" + "d)")
    let paren_tail_wrap = prev_trim.contains('(')
        && !prev_trim.ends_with(')')
        && prev_trim.ends_with(|c: char| c.is_ascii_lowercase())
        && next_trim.ends_with(')')
        && next_trim.len() <= 4
        && next_trim[..next_trim.len() - 1]
            .chars()
            .all(|c| c.is_ascii_lowercase());

    (prev_is_ident && next_is_short_suffix) || pkg_digit_wrap || long_ident_wrap || paren_tail_wrap
}

fn is_enum_value_line(line: &str) -> bool {
    static RE_ENUM: OnceLock<Regex> = OnceLock::new();
    let re = RE_ENUM.get_or_init(|| {
        Regex::new(r"^[0-9A-Fa-f]+(?:h|b|d|-[0-9A-Fa-f]+)?\s*=").expect("valid regex")
    });
    re.is_match(line.trim())
}

fn sanitize_markdown_cell(s: &str) -> String {
    normalize_technical_text(s)
        .replace('|', "\\|")
        .replace('\n', " ")
        .trim()
        .to_string()
}

fn row_looks_like_bitfield_data(row: &[String]) -> bool {
    if row.len() < 4 || !crate::registers::is_valid_bit_spec(row[0].trim()) {
        return false;
    }
    row[1..].iter().any(|c| {
        let u = c.trim().to_ascii_uppercase();
        matches!(
            u.as_str(),
            "RW" | "RO" | "WO" | "R/W" | "R" | "W" | "WC" | "SC" | "W1C" | "RW1C" | "-"
        ) || u.starts_with("0X")
    })
}

fn synthesize_bitfield_headers(row: &[String]) -> Vec<String> {
    let is_acc = |s: &str| {
        matches!(
            s.trim().to_ascii_uppercase().as_str(),
            "RW" | "RO" | "WO" | "R/W" | "R" | "W" | "WC" | "SC" | "W1C" | "RW1C" | "-"
        )
    };
    let names: &[&str] = match row.len() {
        4 if is_acc(&row[2]) => &["Bits", "Description", "Type", "Reset"],
        4 => &["Bits", "Field", "Type", "Description"],
        5 if is_acc(&row[3]) => &["Bits", "Name", "Description", "Type", "Reset"],
        5 => &["Bits", "Field", "Type", "Reset", "Description"],
        n => return (1..=n).map(|i| format!("Col {i}")).collect(),
    };
    names.iter().map(|s| (*s).to_string()).collect()
}

/// Detects whether row 0 and row 1 form a 2-level header (e.g. `-40°C | 25°C` above `TYP | MAX`)
/// and flattens them into a single unambiguous header row.
fn split_and_flatten_headers(mut rows: Vec<Vec<String>>) -> (Vec<String>, Vec<Vec<String>>) {
    if rows.is_empty() {
        return (Vec::new(), Vec::new());
    }
    if row_looks_like_bitfield_data(&rows[0]) {
        let synth = synthesize_bitfield_headers(&rows[0]);
        return (synth, rows);
    }
    if rows.len() == 1 {
        return (rows.remove(0), Vec::new());
    }

    // Strip a full-width condition preamble row (e.g. "over operating free-air temperature range...")
    if rows.len() >= 3 {
        let r0_non_empty: Vec<&str> = rows[0]
            .iter()
            .map(|c| c.trim())
            .filter(|c| !c.is_empty())
            .collect();
        let r1_non_empty_count = rows[1].iter().filter(|c| !c.trim().is_empty()).count();
        if r0_non_empty.len() == 1
            && r0_non_empty[0].len() > 35
            && r0_non_empty[0]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_lowercase())
            && r1_non_empty_count >= 3
        {
            rows.remove(0);
        }
    }

    let r0 = &rows[0];
    let r1 = &rows[1];

    let r0_non_empty: Vec<&str> = r0
        .iter()
        .map(|c| c.trim())
        .filter(|c| !c.is_empty())
        .collect();
    let r1_non_empty: Vec<&str> = r1
        .iter()
        .map(|c| c.trim())
        .filter(|c| !c.is_empty())
        .collect();

    // Case A: Sparse group banner row `r0` (e.g. "Pin Number" over 14 columns) where `r1` already has
    // a complete, distinct column header in every column ("UFQFPN32 | LQFP32 | ... | Additional functions").
    if rows.len() >= 3
        && !r0_non_empty.is_empty()
        && r0_non_empty.len() * 3 <= r0.len()
        && r1_non_empty.len() == r0.len()
        && r1_non_empty.iter().all(|c| c.len() <= 40 && *c != "-")
    {
        rows.remove(0);
        let headers = rows.remove(0);
        return (headers, rows);
    }

    // Check if r1 looks like sub-headers ("TYP", "MAX", "MIN", "UNIT", "(MHz)", "T J = 30°C")
    // or repeats vertically-merged header cells from r0 ("Symbol", "Parameter", "Conditions", "Unit")
    let subheader_keywords = [
        "typ", "max", "min", "nom", "unit", "test", "cond", "(mhz)", "(khz)", "(v)", "(ma)", "(ua)",
    ];
    let r1_matches = r1_non_empty
        .iter()
        .filter(|c| {
            let low = c.to_ascii_lowercase();
            subheader_keywords.iter().any(|k| low == *k)
                || low.starts_with("t j =")
                || low.starts_with("t a =")
                || low.starts_with("v dd")
        })
        .count();
    let repeated_cols = (0..r0.len())
        .filter(|&col| {
            let a = r0[col].trim();
            let b = r1[col].trim();
            !a.is_empty() && a.eq_ignore_ascii_case(b)
        })
        .count();
    let r1_looks_like_header = r1_non_empty.len() >= 2
        && r1_non_empty.iter().all(|c| c.len() <= 35 && *c != "-")
        && !r1_non_empty.iter().all(|c| {
            c.chars()
                .all(|ch| ch.is_ascii_digit() || ch == '.' || ch == '-')
        });

    if rows.len() >= 3
        && r1_looks_like_header
        && (r1_matches * 2 >= r1_non_empty.len() || repeated_cols >= 2)
    {
        // Carry forward group headers across spanned sub-columns (e.g. "-40°C" across "TYP" and "MAX")
        let mut flattened = Vec::with_capacity(r0.len());
        let mut active_group = String::new();
        for col in 0..r0.len() {
            let top = r0[col].trim();
            let sub = r1[col].trim();
            if !top.is_empty() {
                if sub.is_empty() || top.eq_ignore_ascii_case(sub) {
                    active_group.clear();
                    flattened.push(top.to_string());
                } else {
                    active_group = top.to_string();
                    flattened.push(format!("{active_group} {sub}"));
                }
            } else if !sub.is_empty() {
                if !active_group.is_empty() {
                    flattened.push(format!("{active_group} {sub}"));
                } else {
                    flattened.push(sub.to_string());
                }
            } else {
                flattened.push(String::new());
            }
        }
        let body = rows.split_off(2);
        return (flattened, body);
    }

    // Lift vertically-centered first-column header label ("Port", "Pin", "Symbol") when r0[0] is empty
    let lift_col0 = if rows.len() >= 3
        && r0.first().is_some_and(|c| c.trim().is_empty())
        && r0_non_empty.len() * 4 >= r0.len() * 3
    {
        let c1 = r1.first().map(|s| s.trim()).unwrap_or("");
        if matches!(
            c1.to_ascii_lowercase().as_str(),
            "port" | "pin" | "symbol" | "parameter" | "name"
        ) {
            Some(c1.to_string())
        } else {
            None
        }
    } else {
        None
    };

    let mut headers = rows.remove(0);
    if let Some(col0_label) = lift_col0 {
        headers[0] = col0_label;
    }
    (headers, rows)
}

/// Removes pure PDF navigation link columns (such as `Section` where every cell is `"Go"`).
#[cfg(test)]
fn strip_navigation_columns(headers: &mut Vec<String>, rows: &mut [Vec<String>]) {
    strip_navigation_columns_with_profile(headers, rows, &[]);
}

fn strip_navigation_columns_with_profile(
    headers: &mut Vec<String>,
    rows: &mut [Vec<String>],
    custom_nav_headers: &[String],
) {
    if headers.is_empty() || rows.is_empty() {
        return;
    }

    let mut col = headers.len();
    while col > 0 {
        col -= 1;
        let h_low = headers[col].trim().to_ascii_lowercase();
        let is_custom_nav = !h_low.is_empty()
            && custom_nav_headers
                .iter()
                .any(|nh| nh.trim().eq_ignore_ascii_case(&h_low));
        let non_empty: Vec<&str> = rows
            .iter()
            .filter_map(|r| r.get(col).map(|s| s.trim()))
            .filter(|s| !s.is_empty())
            .collect();

        if is_custom_nav {
            headers.remove(col);
            for r in rows.iter_mut() {
                if col < r.len() {
                    r.remove(col);
                }
            }
            continue;
        }

        if !non_empty.is_empty() {
            let go_count = non_empty
                .iter()
                .filter(|s| s.eq_ignore_ascii_case("go"))
                .count();
            if (h_low == "section" || h_low.is_empty()) && go_count * 5 >= non_empty.len() * 4 {
                headers.remove(col);
                for r in rows.iter_mut() {
                    if col < r.len() {
                        r.remove(col);
                    }
                }
            }
        }
    }
}

/// Removes columns that are completely empty in both the header and all body rows.
fn drop_empty_columns(headers: &mut Vec<String>, rows: &mut [Vec<String>]) {
    let mut col = headers.len();
    while col > 0 {
        col -= 1;
        let header_empty = headers[col].trim().is_empty();
        let all_rows_empty = rows
            .iter()
            .all(|r| r.get(col).is_none_or(|c| c.trim().is_empty()));

        if header_empty && all_rows_empty {
            headers.remove(col);
            for r in rows.iter_mut() {
                if col < r.len() {
                    r.remove(col);
                }
            }
        } else if header_empty {
            headers[col] = format!("Col {}", col + 1);
        }
    }
}

fn infer_missing_spec_headers(headers: &mut [String]) {
    let lead_dummy = headers
        .iter()
        .enumerate()
        .take_while(|(i, h)| h.as_str() == format!("Col {}", i + 1))
        .count();
    if !(1..=3).contains(&lead_dummy) || lead_dummy >= headers.len() {
        return;
    }
    let tail_first = headers[lead_dummy].trim();
    if matches!(tail_first, "31" | "15" | "7") && lead_dummy <= 2 {
        if lead_dummy == 1 {
            headers[0] = "Register".to_string();
        } else {
            headers[0] = "Offset".to_string();
            headers[1] = "Register".to_string();
        }
        return;
    }
    let has_spec_tail = headers[lead_dummy..].iter().any(|h| {
        matches!(
            h.trim().to_ascii_uppercase().as_str(),
            "MIN" | "TYP" | "NOM" | "MAX" | "VALUE" | "UNIT" | "UNITS"
        )
    });
    if !has_spec_tail {
        return;
    }
    match lead_dummy {
        1 => headers[0] = "PARAMETER".to_string(),
        2 => {
            headers[0] = "SYMBOL".to_string();
            headers[1] = "PARAMETER".to_string();
        }
        3 => {
            headers[0] = "SYMBOL".to_string();
            headers[1] = "PARAMETER".to_string();
            headers[2] = "TEST CONDITIONS".to_string();
        }
        _ => {}
    }
}

fn extract_table_id(caption: Option<&str>, page_number: usize, ordinal: usize) -> String {
    static RE_ID: OnceLock<Regex> = OnceLock::new();
    let re = RE_ID.get_or_init(|| Regex::new(r"^Table\s+(\d+(?:[-\.]\d+)*)").expect("valid regex"));
    if let Some(cap) = caption {
        if let Some(caps) = re.captures(cap.trim()) {
            if let Some(m) = caps.get(1) {
                return format!("table-{}", m.as_str().replace('.', "-"));
            }
        }
    }
    format!("p{page_number:03}-table-{ordinal}")
}

fn dedup_coords(mut coords: Vec<f32>, tol: f32) -> Vec<f32> {
    if coords.is_empty() {
        return coords;
    }
    coords.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut out = vec![coords[0]];
    for c in coords.into_iter().skip(1) {
        if let Some(last) = out.last_mut() {
            if (c - *last).abs() <= tol {
                *last = (*last + c) * 0.5;
                continue;
            }
        }
        out.push(c);
    }
    out
}

/// Renders an `ExtractedTable` into GitHub-Flavored Markdown lines.
pub fn render_table_markdown(table: &ExtractedTable) -> Vec<String> {
    let mut lines = Vec::with_capacity(table.rows.len() + 4);
    if let Some(cap) = &table.caption {
        let page_cite = if table.page_start == table.page_end {
            format!("p. {}", table.page_start)
        } else {
            format!("pp. {}-{}", table.page_start, table.page_end)
        };
        lines.push(format!("**{} ({})**", cap.trim(), page_cite));
        lines.push(String::new());
    }

    let num_cols = table.headers.len();
    lines.push(format!("| {} |", table.headers.join(" | ")));
    lines.push(format!("| {} |", vec!["---"; num_cols].join(" | ")));

    for row in &table.rows {
        let mut padded = Vec::with_capacity(num_cols);
        for c in 0..num_cols {
            padded.push(row.get(c).map(|s| s.as_str()).unwrap_or(""));
        }
        lines.push(format!("| {} |", padded.join(" | ")));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mid_identifier_wrap_join() {
        let spans = vec![
            TextSpan {
                text: "GEN_EVENT".to_string(),
                bbox: BBox::new(10.0, 10.0, 60.0, 20.0),
                font_size: 9.0,
                is_bold: false,
                is_mono: false,
                is_vertical: false,
                consumed: false,
            },
            TextSpan {
                text: "0".to_string(),
                bbox: BBox::new(10.0, 22.0, 18.0, 32.0),
                font_size: 9.0,
                is_bold: false,
                is_mono: false,
                is_vertical: false,
                consumed: false,
            },
        ];
        assert_eq!(format_cell_text(&spans), "GEN_EVENT0");
    }

    #[test]
    fn test_two_level_header_flattening() {
        let rows = vec![
            vec![
                "PARAMETER".to_string(),
                "-40°C".to_string(),
                "".to_string(),
                "25°C".to_string(),
                "".to_string(),
                "UNIT".to_string(),
            ],
            vec![
                "".to_string(),
                "TYP".to_string(),
                "MAX".to_string(),
                "TYP".to_string(),
                "MAX".to_string(),
                "".to_string(),
            ],
            vec![
                "IDDRUN".to_string(),
                "2.9".to_string(),
                "2.9".to_string(),
                "2.9".to_string(),
                "2.9".to_string(),
                "mA".to_string(),
            ],
        ];
        let (headers, body) = split_and_flatten_headers(rows);
        assert_eq!(
            headers,
            vec![
                "PARAMETER",
                "-40°C TYP",
                "-40°C MAX",
                "25°C TYP",
                "25°C MAX",
                "UNIT"
            ]
        );
        assert_eq!(body.len(), 1);
    }

    #[test]
    fn test_strip_navigation_go_column() {
        let mut headers = vec![
            "Offset".to_string(),
            "Acronym".to_string(),
            "Section".to_string(),
        ];
        let mut rows = vec![
            vec!["400h".to_string(), "FSUB_0".to_string(), "Go".to_string()],
            vec!["404h".to_string(), "FSUB_1".to_string(), "Go".to_string()],
        ];
        strip_navigation_columns(&mut headers, &mut rows);
        assert_eq!(headers, vec!["Offset", "Acronym"]);
        assert_eq!(rows[0], vec!["400h", "FSUB_0"]);
    }

    #[test]
    fn test_reject_16bit_bitbox_with_bit_numbers_above_bbox() {
        let mut page = RawPageData {
            page_number: 1,
            width: 612.0,
            height: 792.0,
            spans: vec![
                // Bit numbers sitting above the top border rule (y0 = 200.0)
                TextSpan {
                    text: "15 14 13 12 11 10 9 8 7 6 5 4 3 2 1 0".to_string(),
                    bbox: BBox::new(80.0, 186.0, 520.0, 196.0),
                    font_size: 8.5,
                    is_bold: false,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
                TextSpan {
                    text: "RESERVED".to_string(),
                    bbox: BBox::new(90.0, 204.0, 280.0, 214.0),
                    font_size: 8.5,
                    is_bold: false,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
                TextSpan {
                    text: "MODE".to_string(),
                    bbox: BBox::new(320.0, 204.0, 500.0, 214.0),
                    font_size: 8.5,
                    is_bold: false,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
                TextSpan {
                    text: "r".to_string(),
                    bbox: BBox::new(150.0, 224.0, 165.0, 234.0),
                    font_size: 8.5,
                    is_bold: false,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
                TextSpan {
                    text: "rw".to_string(),
                    bbox: BBox::new(400.0, 224.0, 420.0, 234.0),
                    font_size: 8.5,
                    is_bold: false,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
            ],
            grid_segments: vec![
                GridSegment {
                    x0: 72.0,
                    y0: 200.0,
                    x1: 540.0,
                    y1: 200.0,
                    is_horizontal: true,
                },
                GridSegment {
                    x0: 72.0,
                    y0: 220.0,
                    x1: 540.0,
                    y1: 220.0,
                    is_horizontal: true,
                },
                GridSegment {
                    x0: 72.0,
                    y0: 240.0,
                    x1: 540.0,
                    y1: 240.0,
                    is_horizontal: true,
                },
                GridSegment {
                    x0: 72.0,
                    y0: 200.0,
                    x1: 72.0,
                    y1: 240.0,
                    is_horizontal: false,
                },
                GridSegment {
                    x0: 306.0,
                    y0: 200.0,
                    x1: 306.0,
                    y1: 240.0,
                    is_horizontal: false,
                },
                GridSegment {
                    x0: 540.0,
                    y0: 200.0,
                    x1: 540.0,
                    y1: 240.0,
                    is_horizontal: false,
                },
            ],
            graphic_bboxes: Vec::new(),
            image_bboxes: Vec::new(),
            links: Vec::new(),
        };

        let tables = extract_page_tables(&mut page);
        assert!(tables.is_empty());
        assert!(page.spans.iter().all(|s| !s.consumed));
    }

    #[test]
    fn test_reject_uncaptioned_note_callout_box() {
        let mut page = RawPageData {
            page_number: 1,
            width: 612.0,
            height: 792.0,
            spans: vec![
                TextSpan {
                    text: "Note:".to_string(),
                    bbox: BBox::new(80.0, 310.0, 110.0, 320.0),
                    font_size: 9.0,
                    is_bold: true,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
                TextSpan {
                    text: "Do not modify this register while the module is active.".to_string(),
                    bbox: BBox::new(120.0, 310.0, 480.0, 320.0),
                    font_size: 9.0,
                    is_bold: false,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
                TextSpan {
                    text: "Clear EN".to_string(),
                    bbox: BBox::new(80.0, 326.0, 130.0, 336.0),
                    font_size: 9.0,
                    is_bold: false,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
                TextSpan {
                    text: "Wait for BUSY = 0 before writing.".to_string(),
                    bbox: BBox::new(150.0, 326.0, 420.0, 336.0),
                    font_size: 9.0,
                    is_bold: false,
                    is_mono: false,
                    is_vertical: false,
                    consumed: false,
                },
            ],
            grid_segments: vec![
                GridSegment {
                    x0: 72.0,
                    y0: 300.0,
                    x1: 520.0,
                    y1: 300.0,
                    is_horizontal: true,
                },
                GridSegment {
                    x0: 72.0,
                    y0: 345.0,
                    x1: 520.0,
                    y1: 345.0,
                    is_horizontal: true,
                },
            ],
            graphic_bboxes: Vec::new(),
            image_bboxes: Vec::new(),
            links: Vec::new(),
        };

        let tables = extract_page_tables(&mut page);
        assert!(tables.is_empty());
    }

    #[test]
    fn test_condition_preamble_stripping_and_caption_validation() {
        let rows = vec![
            vec![
                "over operating free-air temperature range (unless otherwise noted)".to_string(),
                "".to_string(),
                "".to_string(),
                "".to_string(),
            ],
            vec![
                "PARAMETER".to_string(),
                "MIN".to_string(),
                "TYP".to_string(),
                "MAX".to_string(),
            ],
            vec![
                "Supply voltage".to_string(),
                "1.62".to_string(),
                "3.3".to_string(),
                "3.6".to_string(),
            ],
        ];
        let (headers, body) = split_and_flatten_headers(rows);
        assert_eq!(headers, vec!["PARAMETER", "MIN", "TYP", "MAX"]);
        assert_eq!(body.len(), 1);

        assert!(is_table_caption("Table 6-1. Pin Attributes"));
        assert!(!is_table_caption("Table 21-2 gives the register summary."));
        assert!(!is_table_caption(
            "Table 56: ADC characteristics: major update."
        ));
        assert!(!is_table_caption("Table 1-1. Pin Attributes ... 14"));
    }

    #[test]
    fn test_bitfield_header_synthesis_and_sliced_prose_rejection() {
        let rows = vec![vec![
            "31:0".to_string(),
            "Full-width counter value".to_string(),
            "RW".to_string(),
            "0x00000000".to_string(),
        ]];
        let (headers, body) = split_and_flatten_headers(rows);
        assert_eq!(headers, vec!["Bits", "Description", "Type", "Reset"]);
        assert_eq!(body.len(), 1);

        let prose_lines = vec![TextLine {
            text: "The RPi Pico pinout is shown in Figure 2, or see Appendix B.".to_string(),
            bbox: BBox::new(50.0, 100.0, 450.0, 112.0),
            font_size: 10.0,
            is_bold: false,
            spans: Vec::new(),
        }];
        let fake_headers = vec![
            "Col 1".to_string(),
            "Figure 2".to_string(),
            ", or".to_string(),
            "Appendix B".to_string(),
        ];
        let fake_rows = vec![vec![
            "is shown in".to_string(),
            "".to_string(),
            "for the".to_string(),
            ".".to_string(),
        ]];
        assert!(looks_like_sliced_prose_table(
            &prose_lines,
            &fake_headers,
            &fake_rows
        ));
    }
}
