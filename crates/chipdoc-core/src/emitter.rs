use crate::error::{ChipdocError, Result};
use crate::model::{
    ConversionBundle, ConvertConfig, DocMetadata, ExtractedTable, FigureRegion, PageBlock,
    PageIndexEntry, RegisterBitfield, SanityReport, SectionFile, TocEntry, XrefEntry,
};
use crate::profile::{merged_aliases, DocProfile};
use crate::registers::{
    extract_bitfield_from_paragraph, extract_bitfields_from_table_with_profile,
    extract_offset_and_reset_from_text, extract_peripheral_and_register_from_heading,
    extract_register_summary_entries, infer_peripheral_from_register_name,
    infer_peripheral_from_registers_heading, infer_peripheral_name,
};
use crate::tables::render_table_markdown;
use crate::xref::build_xref_graph;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

/// Intermediate indexed records collected across all shards for TSV emission.
#[derive(Debug, Default)]
pub struct BundleIndexes {
    pub sections: Vec<SectionFile>,
    pub tables: Vec<ExtractedTable>,
    pub registers: Vec<RegisterBitfield>,
    pub figures: Vec<FigureRegion>,
    pub xrefs: Vec<XrefEntry>,
    pub pages: Vec<PageIndexEntry>,
    pub aliases: BTreeMap<String, Vec<String>>,
    pub unique_registers_count: usize,
}

/// Builds the Markdown content for each `SectionFile` shard and populates `BundleIndexes`.
pub fn build_section_files(
    shards: &[TocEntry],
    blocks: &[PageBlock],
    doc_meta: &DocMetadata,
) -> BundleIndexes {
    build_section_files_with_profile(shards, blocks, doc_meta, &DocProfile::default())
}

/// Collect blocks belonging to a shard, respecting shared-page split boundaries.
fn collect_shard_blocks<'a>(
    shards: &[TocEntry],
    shard_idx: usize,
    blocks: &'a [PageBlock],
) -> (Vec<&'a PageBlock>, usize) {
    let shard = &shards[shard_idx];
    let start_split_idx = if shard_idx > 0 && shard.start_page > shards[shard_idx - 1].start_page {
        find_shard_split_index_on_page(blocks, shard.start_page, shard).filter(|&idx| idx > 0)
    } else {
        None
    };

    let next_shard_opt = shards
        .get(shard_idx + 1)
        .filter(|ns| ns.start_page > shard.start_page);
    let end_split_idx = next_shard_opt
        .and_then(|ns| find_shard_split_index_on_page(blocks, ns.start_page, ns))
        .filter(|&idx| idx > 0);

    let effective_end_page = match (next_shard_opt, end_split_idx) {
        (Some(ns), Some(_)) => ns.start_page,
        (Some(ns), None) => ns.start_page - 1,
        (None, _) => shard.end_page,
    };

    let boundary_page = next_shard_opt.and_then(|ns| end_split_idx.map(|_| ns.start_page));
    let mut shard_blocks: Vec<&PageBlock> = Vec::new();
    let mut start_page_seen = 0usize;
    let mut boundary_page_seen = 0usize;

    for b in blocks {
        let p = b.page();
        if p < shard.start_page || p > effective_end_page {
            continue;
        }
        if p == shard.start_page {
            let cur_idx = start_page_seen;
            start_page_seen += 1;
            if start_split_idx.is_some_and(|skip_before| cur_idx < skip_before) {
                continue;
            }
        }
        if Some(p) == boundary_page {
            let cur_idx = boundary_page_seen;
            boundary_page_seen += 1;
            if end_split_idx.is_some_and(|limit| cur_idx >= limit) {
                continue;
            }
        }
        shard_blocks.push(b);
    }

    (shard_blocks, effective_end_page)
}

/// Profile-aware section file and TSV index builder.
#[allow(clippy::too_many_lines)]
pub fn build_section_files_with_profile(
    shards: &[TocEntry],
    blocks: &[PageBlock],
    doc_meta: &DocMetadata,
    profile: &DocProfile,
) -> BundleIndexes {
    let mut indexes = BundleIndexes {
        aliases: merged_aliases(profile),
        ..BundleIndexes::default()
    };
    let mut seen_registers = std::collections::HashSet::new();

    for (shard_idx, shard) in shards.iter().enumerate() {
        let (shard_blocks, effective_end_page) = collect_shard_blocks(shards, shard_idx, blocks);

        if shard_blocks.is_empty() {
            continue;
        }

        let file_rel_path = format!("sections/{}.md", shard.slug);
        let mut md_lines: Vec<String> = Vec::new();

        // YAML frontmatter for agent context
        md_lines.push("---".to_string());
        md_lines.push(format!(
            "document: \"{}\"",
            doc_meta
                .title
                .as_deref()
                .unwrap_or(&doc_meta.file_name)
                .replace('"', "\\\"")
        ));
        md_lines.push(format!("section_id: \"{}\"", shard.id));
        md_lines.push(format!(
            "section_title: \"{}\"",
            shard.title.replace('"', "\\\"")
        ));
        md_lines.push(format!(
            "pages: \"{}-{}\"",
            shard.start_page, effective_end_page
        ));
        md_lines.push("---".to_string());
        md_lines.push(String::new());
        md_lines.push(format!(
            "# {} (pp. {}-{})",
            shard.title, shard.start_page, effective_end_page
        ));
        md_lines.push(String::new());

        let shard_peripheral = infer_peripheral_name(&shard.title);
        let mut active_peripheral = shard_peripheral.clone();
        let mut active_register = String::new();
        let mut active_offset = String::new();
        let mut active_reset = String::new();
        let mut active_section_heading = shard.title.clone();
        let (summary_offsets, summary_groups) = collect_section_register_summary(&shard_blocks);
        let mut reg_first_offset: HashMap<(String, String), String> = HashMap::new();

        let mut shard_tables = 0usize;
        let mut shard_regs = 0usize;
        let mut shard_figs = 0usize;
        let mut current_page_span: Option<(usize, usize)> = None;

        for block in shard_blocks {
            let blk_page = block.page();
            if current_page_span.map(|(p, _)| p) != Some(blk_page) {
                if let Some((prev_page, start_line)) = current_page_span {
                    indexes.pages.push(PageIndexEntry {
                        page_number: prev_page,
                        section_file: file_rel_path.clone(),
                        start_line,
                        end_line: md_lines.len(),
                    });
                }
                md_lines.push(format!("<!-- page: {blk_page} -->"));
                current_page_span = Some((blk_page, md_lines.len()));
            }
            match block {
                PageBlock::Heading {
                    level, text, page, ..
                } => {
                    if let Some((explicit_periph, reg_cand)) =
                        extract_peripheral_and_register_from_heading(text)
                    {
                        let periph = resolve_register_peripheral(
                            &shard_peripheral,
                            &active_peripheral,
                            explicit_periph.as_deref().unwrap_or(""),
                            &reg_cand,
                        );
                        let off = summary_offsets
                            .get(&reg_cand.to_ascii_uppercase())
                            .cloned()
                            .unwrap_or_else(|| "N/A".to_string());
                        let eff_reg = disambiguate_register_name(
                            &periph,
                            &reg_cand,
                            &off,
                            &summary_groups,
                            &mut reg_first_offset,
                        );
                        active_peripheral = periph.clone();
                        active_register = eff_reg.clone();
                        active_offset = off.clone();
                        active_reset = "N/A".to_string();
                        if seen_registers.insert(format!("{periph}.{eff_reg}@{off}")) {
                            shard_regs += 1;
                        }
                        md_lines.push(format!(
                            "### [{periph}.{eff_reg}] Offset: {off} | Reset: N/A (p. {page})"
                        ));
                        md_lines.push(String::new());
                        continue;
                    }

                    if looks_like_mini_toc_heading(text, *page) {
                        md_lines.push(text.clone());
                        md_lines.push(String::new());
                        continue;
                    }

                    let hashes = "#".repeat((*level + 1).clamp(2, 6));
                    active_register.clear();
                    active_offset.clear();
                    active_reset.clear();
                    active_section_heading = text.clone();
                    update_peripheral_from_heading(
                        *level,
                        text,
                        &shard_peripheral,
                        &mut active_peripheral,
                    );
                    md_lines.push(format!("{hashes} {text} (p. {page})"));
                    md_lines.push(String::new());
                }
                PageBlock::RegisterHeading {
                    section_num,
                    peripheral,
                    register,
                    offset,
                    reset,
                    page,
                    ..
                } => {
                    let periph = resolve_register_peripheral(
                        &shard_peripheral,
                        &active_peripheral,
                        peripheral,
                        register,
                    );
                    let eff_off = if offset.is_empty() || offset == "N/A" {
                        summary_offsets
                            .get(&register.to_ascii_uppercase())
                            .cloned()
                            .unwrap_or_else(|| offset.clone())
                    } else {
                        offset.clone()
                    };
                    let eff_reg = disambiguate_register_name(
                        &periph,
                        register,
                        &eff_off,
                        &summary_groups,
                        &mut reg_first_offset,
                    );
                    active_peripheral = periph.clone();
                    active_register = eff_reg.clone();
                    active_offset = eff_off.clone();
                    active_reset = reset.clone();
                    if seen_registers.insert(format!("{periph}.{eff_reg}@{eff_off}")) {
                        shard_regs += 1;
                    }

                    let sec_prefix = if section_num.is_empty() {
                        String::new()
                    } else {
                        format!("{section_num} ")
                    };
                    md_lines.push(format!(
                        "### {sec_prefix}[{periph}.{eff_reg}] Offset: {eff_off} | Reset: {reset} (p. {page})"
                    ));
                    md_lines.push(String::new());
                }
                PageBlock::BitMapSummary { summary, .. } => {
                    md_lines.push(summary.clone());
                    md_lines.push(String::new());
                }
                PageBlock::Paragraph { text, page, .. } => {
                    let (para_off, para_rst) = extract_offset_and_reset_from_text(text);
                    if let Some(off) = para_off {
                        if !active_register.is_empty()
                            && (active_offset.is_empty() || active_offset == "N/A")
                        {
                            active_offset = off;
                        } else if !active_offset.is_empty()
                            && active_offset != "N/A"
                            && off != active_offset
                        {
                            // A new Address offset appeared without a RegisterHeading; clear stale active_register
                            active_register.clear();
                            active_offset.clear();
                            active_reset.clear();
                        }
                    }
                    if let Some(rst) = para_rst {
                        if !active_register.is_empty()
                            && (active_reset.is_empty() || active_reset == "N/A")
                        {
                            active_reset = rst;
                        }
                    }
                    let para_line = md_lines.len() + 1;
                    if let Some(bf) = extract_bitfield_from_paragraph(
                        text,
                        &active_peripheral,
                        &active_register,
                        &active_offset,
                        &active_reset,
                        &file_rel_path,
                        para_line,
                        *page,
                    ) {
                        indexes.registers.push(bf);
                    }
                    md_lines.push(text.clone());
                    md_lines.push(String::new());
                }
                PageBlock::Table { table, .. } => {
                    let mut indexed_table = table.clone();
                    if indexed_table.caption.is_none() && !active_section_heading.is_empty() {
                        indexed_table.caption =
                            Some(format!("{} ({})", active_section_heading, indexed_table.id));
                    }
                    if let Some((explicit_periph, cap_reg)) = indexed_table
                        .caption
                        .as_deref()
                        .and_then(extract_peripheral_and_register_from_heading)
                    {
                        if active_register.is_empty()
                            || !active_register.eq_ignore_ascii_case(&cap_reg)
                        {
                            let periph = resolve_register_peripheral(
                                &shard_peripheral,
                                &active_peripheral,
                                explicit_periph.as_deref().unwrap_or(""),
                                &cap_reg,
                            );
                            let off = summary_offsets
                                .get(&cap_reg.to_ascii_uppercase())
                                .cloned()
                                .unwrap_or_else(|| "N/A".to_string());
                            let eff_reg = disambiguate_register_name(
                                &periph,
                                &cap_reg,
                                &off,
                                &summary_groups,
                                &mut reg_first_offset,
                            );
                            active_peripheral = periph.clone();
                            active_register = eff_reg.clone();
                            active_offset = off.clone();
                            active_reset = "N/A".to_string();
                            if seen_registers.insert(format!("{periph}.{eff_reg}@{off}")) {
                                shard_regs += 1;
                            }
                            md_lines.push(format!(
                                "### [{periph}.{eff_reg}] Offset: {off} | Reset: N/A (p. {})",
                                indexed_table.page_start
                            ));
                            md_lines.push(String::new());
                        }
                    }

                    let table_start_line = md_lines.len() + 1;
                    let rendered = render_table_markdown(&indexed_table);
                    md_lines.extend(rendered);
                    md_lines.push(String::new());

                    indexed_table.section_file = file_rel_path.clone();
                    indexed_table.line_number = table_start_line;

                    // Extract bitfields if this is a register field description table
                    let reg_name = if !active_register.is_empty() {
                        active_register.clone()
                    } else {
                        indexed_table
                            .caption
                            .as_deref()
                            .and_then(|c| c.split_whitespace().nth(2))
                            .unwrap_or("REG")
                            .to_string()
                    };
                    let eff_offset = if active_offset.is_empty() {
                        summary_offsets
                            .get(&reg_name.to_ascii_uppercase())
                            .map(String::as_str)
                            .unwrap_or("N/A")
                    } else {
                        &active_offset
                    };
                    let bitfields = extract_bitfields_from_table_with_profile(
                        &indexed_table,
                        &active_peripheral,
                        &reg_name,
                        eff_offset,
                        if active_reset.is_empty() {
                            "N/A"
                        } else {
                            &active_reset
                        },
                        &file_rel_path,
                        table_start_line,
                        &profile.registers,
                    );
                    if !bitfields.is_empty()
                        && seen_registers
                            .insert(format!("{}.{reg_name}@{eff_offset}", active_peripheral))
                    {
                        shard_regs += 1;
                    }
                    indexes.registers.extend(bitfields);
                    indexes.tables.push(indexed_table);
                    shard_tables += 1;
                }
                PageBlock::Figure { figure, .. } => {
                    let fig_line = md_lines.len() + 1;
                    if let Some(rel_img) = &figure.image_rel_path {
                        md_lines.push(format!("![{}](../{})", figure.caption, rel_img));
                    }
                    md_lines.push(format!("*{} (p. {})*", figure.caption, figure.page_number));
                    md_lines.push(String::new());

                    let mut indexed_fig = figure.clone();
                    indexed_fig.section_file = file_rel_path.clone();
                    indexed_fig.line_number = fig_line;
                    indexes.figures.push(indexed_fig);
                    shard_figs += 1;
                }
            }
        }

        if let Some((prev_page, start_line)) = current_page_span {
            indexes.pages.push(PageIndexEntry {
                page_number: prev_page,
                section_file: file_rel_path.clone(),
                start_line,
                end_line: md_lines.len(),
            });
        }

        let line_count = md_lines.len();
        let markdown = md_lines.join("\n");

        indexes.sections.push(SectionFile {
            index: shard_idx + 1,
            section_id: shard.id.clone(),
            title: shard.title.clone(),
            level: shard.level,
            start_page: shard.start_page,
            end_page: effective_end_page,
            file_rel_path,
            markdown,
            line_count,
            table_count: shard_tables,
            register_count: shard_regs,
            figure_count: shard_figs,
        });
    }

    indexes.unique_registers_count = seen_registers.len();
    indexes.xrefs = build_xref_graph(&indexes);
    indexes
}

type SectionRegisterSummaryMap = (HashMap<String, String>, HashMap<(String, String), String>);

fn collect_section_register_summary(shard_blocks: &[&PageBlock]) -> SectionRegisterSummaryMap {
    let mut offsets: HashMap<String, String> = HashMap::new();
    let mut groups: HashMap<(String, String), String> = HashMap::new();
    for blk in shard_blocks {
        if let PageBlock::Table { table, .. } = blk {
            for entry in extract_register_summary_entries(table) {
                let reg_up = entry.register_name.to_ascii_uppercase();
                offsets
                    .entry(reg_up.clone())
                    .or_insert_with(|| entry.offset.clone());
                if let Some(grp) = entry.group {
                    groups.insert((reg_up, entry.offset.to_ascii_lowercase()), grp);
                }
            }
        }
    }
    (offsets, groups)
}

fn update_peripheral_from_heading(
    level: usize,
    text: &str,
    shard_peripheral: &str,
    active_peripheral: &mut String,
) {
    if level <= 2 {
        let inferred = infer_peripheral_name(text);
        if inferred != "SYS" {
            *active_peripheral = inferred;
        }
    } else if level == 3 {
        if let Some(inferred) = infer_peripheral_from_registers_heading(text) {
            if shard_peripheral == "SYS"
                || inferred.starts_with(shard_peripheral)
                || shard_peripheral.starts_with(inferred.as_str())
            {
                *active_peripheral = inferred;
            }
        }
    }
}

fn looks_like_mini_toc_heading(text: &str, current_page: usize) -> bool {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() < 3 || !words[0].contains('.') {
        return false;
    }
    let Some(last) = words.last() else {
        return false;
    };
    let Ok(target_page) = last.parse::<usize>() else {
        return false;
    };
    if target_page == current_page || target_page == 0 {
        return false;
    }
    let prev_low = words[words.len() - 2].to_ascii_lowercase();
    if matches!(
        prev_low.as_str(),
        "register" | "channel" | "timer" | "mode" | "port" | "bank" | "group" | "level" | "part"
    ) && last.len() == 1
    {
        return false;
    }
    last.len() >= 2
        || matches!(
            prev_low.as_str(),
            "overview"
                | "registers"
                | "operation"
                | "introduction"
                | "summary"
                | "architecture"
                | "description"
                | "features"
                | "configuration"
        )
}

fn resolve_register_peripheral(
    shard_peripheral: &str,
    active_peripheral: &str,
    block_peripheral: &str,
    register: &str,
) -> String {
    let reg_prefix = infer_peripheral_from_register_name(register);
    if shard_peripheral != "SYS" && reg_prefix.as_deref() == Some(shard_peripheral) {
        shard_peripheral.to_string()
    } else if block_peripheral != "SYS" && !block_peripheral.is_empty() {
        if active_peripheral != "SYS"
            && active_peripheral.len() > block_peripheral.len()
            && active_peripheral.starts_with(block_peripheral)
        {
            active_peripheral.to_string()
        } else {
            block_peripheral.to_string()
        }
    } else if active_peripheral != "SYS" && !active_peripheral.is_empty() {
        active_peripheral.to_string()
    } else if shard_peripheral != "SYS" {
        shard_peripheral.to_string()
    } else {
        reg_prefix.unwrap_or_else(|| "SYS".to_string())
    }
}

fn disambiguate_register_name(
    periph: &str,
    register: &str,
    offset: &str,
    summary_groups: &HashMap<(String, String), String>,
    reg_first_offset: &mut HashMap<(String, String), String>,
) -> String {
    let reg_up = register.to_ascii_uppercase();
    let off_low = offset.to_ascii_lowercase();
    if let Some(group) = summary_groups.get(&(reg_up.clone(), off_low)) {
        let grp_up = group.to_ascii_uppercase();
        if !reg_up.starts_with(&grp_up) {
            return format!("{group}_{register}");
        }
    }
    let key = (periph.to_ascii_uppercase(), reg_up);
    if let Some(first_off) = reg_first_offset.get(&key) {
        if !offset.is_empty() && offset != "N/A" && !first_off.eq_ignore_ascii_case(offset) {
            return format!("{register}_{offset}");
        }
    } else if !offset.is_empty() && offset != "N/A" {
        reg_first_offset.insert(key, offset.to_string());
    }
    register.to_string()
}

fn find_shard_split_index_on_page(
    blocks: &[PageBlock],
    page: usize,
    target_shard: &TocEntry,
) -> Option<usize> {
    let page_blocks: Vec<&PageBlock> = blocks.iter().filter(|b| b.page() == page).collect();
    if page_blocks.is_empty() {
        return None;
    }

    // Pass 1: exact chapter number match or normalized title match
    for (idx, b) in page_blocks.iter().enumerate() {
        if let PageBlock::Heading { text, .. } = b {
            if heading_matches_shard_title(text, &target_shard.title, false) {
                return Some(idx);
            }
        }
    }

    // Pass 2: subsection prefix match (e.g. "11.1 ..." for shard "11 ...")
    for (idx, b) in page_blocks.iter().enumerate() {
        if let PageBlock::Heading { text, .. } = b {
            if heading_matches_shard_title(text, &target_shard.title, true) {
                return Some(idx);
            }
        }
    }

    None
}

fn heading_matches_shard_title(
    heading_text: &str,
    shard_title: &str,
    allow_subchapter: bool,
) -> bool {
    let h_trim = heading_text.trim();
    let h_first_tok = h_trim.split_whitespace().next().unwrap_or("");
    let h_is_numbered =
        !h_first_tok.is_empty() && h_first_tok.chars().all(|c| c.is_ascii_digit() || c == '.');
    let h_rest = if h_is_numbered {
        h_trim[h_first_tok.len()..].trim()
    } else {
        h_trim
    };
    let h_norm = normalize_heading_words(h_rest);

    for part in shard_title.split(" / ") {
        let s_trim = part.trim();
        let s_first_tok = s_trim.split_whitespace().next().unwrap_or("");
        let s_is_numbered =
            !s_first_tok.is_empty() && s_first_tok.chars().all(|c| c.is_ascii_digit() || c == '.');
        let s_rest = if s_is_numbered {
            s_trim[s_first_tok.len()..].trim()
        } else {
            s_trim
        };
        let s_norm = normalize_heading_words(s_rest);

        if !allow_subchapter {
            if h_is_numbered && s_is_numbered && h_first_tok == s_first_tok {
                return true;
            }
            if !h_norm.is_empty()
                && !s_norm.is_empty()
                && h_norm.len() >= 4
                && s_norm.len() >= 4
                && (!h_is_numbered || !s_is_numbered || h_first_tok == s_first_tok)
                && (h_norm.starts_with(&s_norm) || s_norm.starts_with(&h_norm))
            {
                return true;
            }
        } else if h_is_numbered
            && s_is_numbered
            && h_first_tok.starts_with(&format!("{s_first_tok}."))
        {
            return true;
        }
    }

    false
}

fn normalize_heading_words(s: &str) -> String {
    s.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}

fn leading_chapter_number(title: &str) -> Option<&str> {
    let first_tok = title.split_whitespace().next()?;
    let chap = first_tok.split('.').next()?;
    if !chap.is_empty() && chap.chars().all(|c| c.is_ascii_digit()) {
        Some(chap)
    } else {
        None
    }
}

/// Writes the complete Agent Documentation Bundle (`INDEX.md`, `sections/*.md`, `index/*.tsv`,
/// `meta.json`, and optional `<doc_stem>.md`) to `<output_root>/<doc_stem>/`.
pub fn write_agent_bundle(
    config: &ConvertConfig,
    doc_meta: &DocMetadata,
    toc: &[TocEntry],
    indexes: &BundleIndexes,
    sanity: &SanityReport,
) -> Result<ConversionBundle> {
    let bundle_dir = config.output_root.join(&doc_meta.doc_stem);
    let sections_dir = bundle_dir.join("sections");
    let index_dir = bundle_dir.join("index");
    let figures_dir = bundle_dir.join("assets").join("figures");

    create_dir(&bundle_dir)?;
    create_dir(&sections_dir)?;
    create_dir(&index_dir)?;
    if config.render_figures {
        create_dir(&figures_dir)?;
    }

    // 1. Write `sections/*.md` (remove any stale `.md` files from prior runs first)
    if let Ok(entries) = fs::read_dir(&sections_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("md") {
                let _ = fs::remove_file(p);
            }
        }
    }
    if let Ok(entries) = fs::read_dir(&figures_dir) {
        let valid_png_names: std::collections::HashSet<&str> = indexes
            .figures
            .iter()
            .filter_map(|f| f.image_rel_path.as_deref())
            .filter_map(|rel| rel.rsplit('/').next())
            .collect();
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("png") {
                let keep = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| valid_png_names.contains(name));
                if !keep {
                    let _ = fs::remove_file(p);
                }
            }
        }
    }
    for sec in &indexes.sections {
        let out_path = bundle_dir.join(&sec.file_rel_path);
        write_file(&out_path, &sec.markdown)?;
    }

    // 2. Write `index/sections.tsv`
    let mut sec_tsv =
        String::from("section_id\ttitle\tfile_path\tlines\tpages\ttables\tregisters\tfigures\n");
    for sec in &indexes.sections {
        sec_tsv.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}-{}\t{}\t{}\t{}\n",
            sec.section_id,
            sanitize_tsv(&sec.title),
            sec.file_rel_path,
            sec.line_count,
            sec.start_page,
            sec.end_page,
            sec.table_count,
            sec.register_count,
            sec.figure_count,
        ));
    }
    write_file(&index_dir.join("sections.tsv"), &sec_tsv)?;

    // 3. Write `index/tables.tsv`
    let mut tab_tsv = String::from("table_id\tcaption\tcolumns\trows\tlocation\tpages\n");
    for tb in &indexes.tables {
        let cap = tb.caption.as_deref().unwrap_or(&tb.id);
        let cols = tb.headers.join(" | ");
        let pages = if tb.page_start == tb.page_end {
            format!("{}", tb.page_start)
        } else {
            format!("{}-{}", tb.page_start, tb.page_end)
        };
        tab_tsv.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}:{}\t{}\n",
            tb.id,
            sanitize_tsv(cap),
            sanitize_tsv(&cols),
            tb.rows.len(),
            tb.section_file,
            tb.line_number,
            pages
        ));
    }
    write_file(&index_dir.join("tables.tsv"), &tab_tsv)?;

    // 4. Write `index/registers.tsv`
    let mut reg_tsv = String::from(
        "peripheral\tregister\toffset\treset\tbits\tfield\taccess\tfield_reset\tdescription\tlocation\tpage\n",
    );
    for r in &indexes.registers {
        reg_tsv.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}:{}\t{}\n",
            sanitize_tsv(&r.peripheral),
            sanitize_tsv(&r.register),
            sanitize_tsv(&r.offset),
            sanitize_tsv(&r.reset_value),
            sanitize_tsv(&r.bits),
            sanitize_tsv(&r.field_name),
            sanitize_tsv(&r.access),
            sanitize_tsv(&r.field_reset),
            sanitize_tsv(&r.description),
            r.section_file,
            r.line_number,
            r.page_number
        ));
    }
    write_file(&index_dir.join("registers.tsv"), &reg_tsv)?;

    // 5. Write `index/figures.tsv`
    let mut fig_tsv = String::from("figure_id\tcaption\timage_path\tlocation\tpage\tbbox\n");
    for f in &indexes.figures {
        fig_tsv.push_str(&format!(
            "{}\t{}\t{}\t{}:{}\t{}\t{:.1},{:.1},{:.1},{:.1}\n",
            f.id,
            sanitize_tsv(&f.caption),
            f.image_rel_path.as_deref().unwrap_or(""),
            f.section_file,
            f.line_number,
            f.page_number,
            f.bbox.x0,
            f.bbox.y0,
            f.bbox.x1,
            f.bbox.y1,
        ));
    }
    write_file(&index_dir.join("figures.tsv"), &fig_tsv)?;

    // 6. Write `index/xref.tsv` (Hardware Cross-Reference Graph)
    let mut xref_tsv = String::from("symbol\tkind\tperipheral\tsummary\tlocation\tpage\n");
    for x in &indexes.xrefs {
        xref_tsv.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\n",
            sanitize_tsv(&x.symbol),
            sanitize_tsv(&x.kind),
            sanitize_tsv(&x.peripheral),
            sanitize_tsv(&x.summary),
            x.location,
            x.page_number,
        ));
    }
    write_file(&index_dir.join("xref.tsv"), &xref_tsv)?;

    // 6b. Write `index/pages.tsv` (Exact Page-to-Section Line Map)
    let mut pages_tsv = String::from("page\tsection_file\tstart_line\tend_line\n");
    for p in &indexes.pages {
        pages_tsv.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            p.page_number, p.section_file, p.start_line, p.end_line
        ));
    }
    write_file(&index_dir.join("pages.tsv"), &pages_tsv)?;

    // 6c. Write `index/aliases.tsv` (Hardware Concept Alias Map)
    let alias_map = if indexes.aliases.is_empty() {
        crate::profile::default_hardware_aliases()
    } else {
        indexes.aliases.clone()
    };
    let mut aliases_tsv = String::from("alias\ttargets\n");
    for (alias, targets) in &alias_map {
        aliases_tsv.push_str(&format!(
            "{}\t{}\n",
            sanitize_tsv(alias),
            sanitize_tsv(&targets.join(","))
        ));
    }
    write_file(&index_dir.join("aliases.tsv"), &aliases_tsv)?;

    // 7. Ensure `.claudeignore` protects prompt cache if requested
    if config.update_claudeignore {
        let _ = ensure_claudeignore_entry(&config.output_root);
    }

    // 8. Write `INDEX.md`
    let index_md = build_master_index_markdown(doc_meta, toc, indexes, sanity);
    let index_md_path = bundle_dir.join("INDEX.md");
    write_file(&index_md_path, &index_md)?;

    // 9. Write `meta.json`
    let meta_json = serde_json::to_string_pretty(&serde_json::json!({
        "metadata": doc_meta,
        "sanity": sanity,
    }))?;
    write_file(&bundle_dir.join("meta.json"), &meta_json)?;

    // 8. Optionally write single consolidated `.md` file
    let single_md_path = if config.single_file {
        let mut combined = String::new();
        combined.push_str(&index_md);
        combined.push_str("\n---\n\n");
        for sec in &indexes.sections {
            combined.push_str(&sec.markdown);
            combined.push_str("\n\n---\n\n");
        }
        let path = bundle_dir.join(format!("{}.md", doc_meta.doc_stem));
        write_file(&path, &combined)?;
        Some(path)
    } else {
        None
    };

    Ok(ConversionBundle {
        bundle_dir,
        index_md_path,
        single_md_path,
        metadata: doc_meta.clone(),
        sanity: sanity.clone(),
    })
}

fn build_master_index_markdown(
    doc_meta: &DocMetadata,
    toc: &[TocEntry],
    indexes: &BundleIndexes,
    sanity: &SanityReport,
) -> String {
    let mut lines = Vec::new();
    let title = doc_meta.title.as_deref().unwrap_or(&doc_meta.file_name);
    lines.push(format!("# {title}"));
    lines.push(String::new());
    lines.push("> **Agent Navigation Guide**:".to_string());
    lines.push(
        "> - Prefer 1-turn CLI queries: `chipdoc reg <name|hex>`, `chipdoc table <query> --show`, `chipdoc xref <symbol>`, `chipdoc page <N>`."
            .to_string(),
    );
    lines.push(
        "> - For fast 1-line-per-bitfield register lookups, grep `index/registers.tsv`."
            .to_string(),
    );
    lines.push(
        "> - For cross-chapter hardware relationships (pins, interrupts, memory map, registers), grep `index/xref.tsv`."
            .to_string(),
    );
    lines.push(
        "> - For electrical specification or summary tables, grep `index/tables.tsv`.".to_string(),
    );
    lines.push(
        "> - For chapter/peripheral details, grep `sections/` or open the corresponding file below."
            .to_string(),
    );
    lines.push(String::new());

    lines.push("## Document Summary".to_string());
    lines.push(String::new());
    lines.push(format!("- **Source File**: `{}`", doc_meta.file_name));
    if let Some(author) = &doc_meta.author {
        lines.push(format!("- **Author**: {}", author.trim()));
    }
    if let Some(kw) = &doc_meta.keywords {
        lines.push(format!("- **Document ID / Keywords**: `{}`", kw.trim()));
    }
    lines.push(format!(
        "- **Pages Converted**: {} / {}",
        doc_meta.converted_pages, doc_meta.total_pages
    ));
    lines.push(format!(
        "- **Section Files**: {} (`sections/*.md`)",
        indexes.sections.len()
    ));
    lines.push(format!(
        "- **Tables Extracted**: {} ({} stitched across pages) -> `index/tables.tsv`",
        sanity.tables_extracted, sanity.multi_page_tables_stitched
    ));
    lines.push(format!(
        "- **Registers / Bitfields Indexed**: {} registers / {} bitfields -> `index/registers.tsv`",
        sanity.registers_indexed, sanity.bitfields_indexed
    ));
    lines.push(format!(
        "- **Figures Detected**: {} ({} rendered to `assets/figures/`) -> `index/figures.tsv`",
        sanity.figures_detected, sanity.figures_rendered
    ));
    lines.push(format!(
        "- **Cross-References Indexed**: {} symbols -> `index/xref.tsv`",
        sanity.xrefs_indexed
    ));
    lines.push(format!(
        "- **Sanity Score**: {}/100 (~{} tokens)",
        sanity.sanity_score, sanity.estimated_tokens
    ));
    lines.push(String::new());

    lines.push("## Section Shards (`sections/*.md`)".to_string());
    lines.push(String::new());
    lines.push(
        "| ID | Section Title | File | Pages | Lines | Tables | Registers | Figures |".to_string(),
    );
    lines.push("| --- | --- | --- | --- | ---: | ---: | ---: | ---: |".to_string());
    for sec in &indexes.sections {
        lines.push(format!(
            "| `{}` | {} | [{}]({}) | {}-{} | {} | {} | {} | {} |",
            sec.section_id,
            sec.title.replace('|', "\\|"),
            sec.file_rel_path,
            sec.file_rel_path,
            sec.start_page,
            sec.end_page,
            sec.line_count,
            sec.table_count,
            sec.register_count,
            sec.figure_count
        ));
    }
    lines.push(String::new());

    if !toc.is_empty() {
        lines.push("## Detailed Outline (Table of Contents)".to_string());
        lines.push(String::new());
        for entry in toc.iter().filter(|e| {
            e.level == 0
                || (e.level <= 2
                    && e.title
                        .trim_start()
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_digit()))
        }) {
            let indent = "  ".repeat(entry.level);
            let entry_chap = leading_chapter_number(&entry.title);
            let matched_sec = if let Some(ec) = entry_chap {
                indexes.sections.iter().find(|s| {
                    s.title
                        .split(" / ")
                        .any(|part| leading_chapter_number(part) == Some(ec))
                })
            } else {
                indexes.sections.iter().find(|s| {
                    s.title
                        .split(" / ")
                        .any(|part| part.trim().eq_ignore_ascii_case(entry.title.trim()))
                })
            }
            .or_else(|| {
                indexes
                    .sections
                    .iter()
                    .find(|s| entry.start_page >= s.start_page && entry.start_page <= s.end_page)
            });

            let shard_link = matched_sec
                .map(|s| format!(" (`{}`)", s.file_rel_path))
                .unwrap_or_default();
            lines.push(format!(
                "{indent}- **{}** — p. {}{shard_link}",
                entry.title, entry.start_page
            ));
        }
        lines.push(String::new());
    }

    lines.join("\n")
}

fn sanitize_tsv(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Ensures `.claudeignore` in the workspace contains the bundle output directory so
/// generating or refreshing bundles never invalidates Claude Code's prompt cache.
pub fn ensure_claudeignore_entry(output_root: &Path) -> Result<bool> {
    let dir_name = output_root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let entry = format!("{dir_name}/");
    let claudeignore_path = output_root
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join(".claudeignore"))
        .unwrap_or_else(|| Path::new(".claudeignore").to_path_buf());

    let existing = fs::read_to_string(&claudeignore_path).unwrap_or_default();
    if existing
        .lines()
        .any(|l| l.trim() == entry || l.trim() == dir_name)
    {
        return Ok(false);
    }

    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    const HEADER: &str = "# chipdoc generated bundles (prevents prompt cache invalidation)";
    if !updated.lines().any(|l| l.trim() == HEADER) {
        updated.push_str(HEADER);
        updated.push('\n');
    }
    updated.push_str(&entry);
    updated.push('\n');
    write_file(&claudeignore_path, &updated)?;
    Ok(true)
}

fn create_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).map_err(|source| ChipdocError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn write_file(path: &Path, content: &str) -> Result<()> {
    if let Err(first_err) = fs::write(path, content.as_bytes()) {
        let _ = fs::remove_file(path);
        let bak = path.with_extension("old_mmap");
        let _ = fs::rename(path, &bak);
        let res = fs::write(path, content.as_bytes()).map_err(|source| ChipdocError::Io {
            path: path.to_path_buf(),
            source: if source.raw_os_error() == first_err.raw_os_error() {
                first_err
            } else {
                source
            },
        });
        let _ = fs::remove_file(&bak);
        return res;
    }
    Ok(())
}
