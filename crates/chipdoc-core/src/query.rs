use crate::error::{ChipdocError, Result};
use crate::model::{BBox, DocMetadata, SanityReport};
use crate::pdf_loader::{bind_pdfium, parse_page_range_expr, render_single_figure_crop_from_doc};
use memchr::memmem;
use rayon::prelude::*;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Summary of a discovered Agent Documentation Bundle on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleStatus {
    pub bundle_dir: PathBuf,
    pub metadata: DocMetadata,
    pub sanity: SanityReport,
}

/// Workspace status combining converted bundles and unconverted PDF files.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceStatus {
    pub bundles: Vec<BundleStatus>,
    pub unconverted_pdfs: Vec<PathBuf>,
}

/// Normalized hardware query supporting C hex (`0x400`), datasheet hex (`400h`),
/// and peripheral-prefixed identifiers (`GPIO.FSUB_0`, `GPIO->FSUB_0`, `GPIO_FSUB_0`).
#[derive(Debug, Clone)]
pub struct NormalizedHwQuery {
    pub raw: String,
    pub peripheral_hint: Option<String>,
    pub symbol: String,
    pub hex_value: Option<u64>,
    pub explicit_sep: bool,
}

impl NormalizedHwQuery {
    pub fn parse(raw_query: &str) -> Self {
        let trimmed = raw_query.trim();
        let hex_value = parse_hw_hex(trimmed);

        // Check explicit separators first: `GPIO.FSUB_0`, `GPIO->FSUB_0`, `GPIO::FSUB_0`
        if let Some((p, s)) = trimmed
            .split_once("->")
            .or_else(|| trimmed.split_once("::"))
            .or_else(|| trimmed.split_once('.'))
        {
            if !p.is_empty() && !s.is_empty() {
                return Self {
                    raw: trimmed.to_string(),
                    peripheral_hint: Some(p.trim().to_ascii_uppercase()),
                    symbol: s.trim().to_string(),
                    hex_value,
                    explicit_sep: true,
                };
            }
        }

        // Also check `PERIPH_REG` (e.g. `GPIO_FSUB_0` or `UART0_CTL0`)
        if let Some((prefix, rest)) = trimmed.split_once('_') {
            if prefix.len() >= 2
                && rest.len() >= 2
                && prefix.chars().all(|c| c.is_ascii_alphanumeric())
            {
                return Self {
                    raw: trimmed.to_string(),
                    peripheral_hint: Some(prefix.to_ascii_uppercase()),
                    symbol: rest.to_string(),
                    hex_value,
                    explicit_sep: false,
                };
            }
        }

        Self {
            raw: trimmed.to_string(),
            peripheral_hint: None,
            symbol: trimmed.to_string(),
            hex_value,
            explicit_sep: false,
        }
    }
}

/// Splits a hardware identifier token into `(canonical_stem, optional_instance)`.
/// Examples:
/// - `SYSCTL_C1105_C1106` -> `("SYSCTL", None)`
/// - `GPIOx` / `TIMx` / `CCRx` -> `("GPIO", None)` / `("TIM", None)` / `("CCR", None)`
/// - `GPIOA`..`GPIOK` -> `("GPIO", Some("A"))`..`("GPIO", Some("K"))`
/// - `TIM14` -> `("TIM", Some("14"))`, `USART1` -> `("USART", Some("1"))`, `CCR1` -> `("CCR", Some("1"))`
/// - `TIMA0` / `TIMG14` -> `("TIM", Some("A0"))` / `("TIM", Some("G14"))`
pub fn split_hw_stem_instance(raw_token: &str) -> (String, Option<String>) {
    let trimmed = raw_token.trim();
    if trimmed.is_empty() {
        return (String::new(), None);
    }

    // Strip peripheral variant suffixes after `_` (e.g., `SYSCTL_C1105_C1106` -> `SYSCTL`)
    let base = if let Some((prefix, rest)) = trimmed.split_once('_') {
        let is_variant_suffix = prefix.len() >= 2
            && !rest.is_empty()
            && rest.split('_').all(|seg| {
                seg.len() >= 3
                    && seg.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                    && seg.chars().filter(|c| c.is_ascii_digit()).count() >= 2
            });
        if is_variant_suffix {
            prefix
        } else {
            trimmed
        }
    } else {
        trimmed
    };

    // Check template placeholder ending with lowercase 'x', 'n', 'y'
    // or uppercase 'X' when length >= 4 and not ending in MUX, IDX, BOX, MAX, AUX, TX, RX
    if base.len() >= 3 {
        let last_ch = base.chars().last().unwrap_or('\0');
        let upper = base.to_ascii_uppercase();
        let is_lower_placeholder = matches!(last_ch, 'x' | 'n' | 'y')
            && base[..base.len() - 1]
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
        let is_upper_x_placeholder = last_ch == 'X'
            && upper.len() >= 4
            && !["MUX", "IDX", "BOX", "MAX", "AUX", "TX", "RX"]
                .iter()
                .any(|s| upper.ends_with(s));

        if is_lower_placeholder || is_upper_x_placeholder {
            let stem = upper[..upper.len() - 1].trim_end_matches('_').to_string();
            if stem.len() >= 2 {
                return (stem, None);
            }
        }
    }

    let upper = base.to_ascii_uppercase();

    // Check trailing digits after >= 2 letters (e.g. TIM14, USART1, CCR1, EXTICR1, TIMA0, TIMG14)
    if !upper.contains('_') {
        let digit_start = upper
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(upper.len());
        if digit_start >= 2 && digit_start < upper.len() {
            let alpha_part = &upper[..digit_start];
            let rest_part = &upper[digit_start..];
            if alpha_part.chars().all(|c| c.is_ascii_alphabetic())
                && rest_part.chars().all(|c| c.is_ascii_digit())
            {
                if (alpha_part.starts_with("TIM") && alpha_part.len() == 4)
                    || (alpha_part.starts_with("GPIO") && alpha_part.len() == 5)
                {
                    let stem_len = if alpha_part.starts_with("TIM") { 3 } else { 4 };
                    return (
                        alpha_part[..stem_len].to_string(),
                        Some(upper[stem_len..].to_string()),
                    );
                }
                return (alpha_part.to_string(), Some(rest_part.to_string()));
            }
        }
    }

    // Port-letter instance of length >= 5 like GPIOA..GPIOK
    if upper.len() == 5 && upper.starts_with("GPIO") && matches!(upper.as_bytes()[4], b'A'..=b'K') {
        return ("GPIO".to_string(), Some(upper[4..].to_string()));
    }

    (upper, None)
}

/// Checks whether a document hardware token and a query hardware token are compatible.
/// Returns `Some(4)` for exact match, `Some(3)` for template/instance/short-suffix match, or `None`.
pub fn hw_tokens_compatible(doc_tok: &str, query_tok: &str) -> Option<u8> {
    let d_trim = doc_tok.trim();
    let q_trim = query_tok.trim();
    if d_trim.is_empty() || q_trim.is_empty() {
        return None;
    }
    if d_trim.eq_ignore_ascii_case(q_trim) {
        return Some(4);
    }

    let (d_stem, d_inst) = split_hw_stem_instance(d_trim);
    let (q_stem, q_inst) = split_hw_stem_instance(q_trim);
    if !d_stem.is_empty() && d_stem == q_stem {
        let d_has_placeholder = d_trim.ends_with(['x', 'n', 'y', 'X']);
        let q_has_placeholder = q_trim.ends_with(['x', 'n', 'y', 'X']);
        match (d_inst, q_inst) {
            (Some(di), Some(qi)) if di == qi => return Some(4),
            (None, Some(_)) if d_stem.len() >= 3 || d_has_placeholder => return Some(3),
            (Some(_), None) if d_stem.len() >= 3 || q_has_placeholder => return Some(3),
            (None, None) => return Some(3),
            _ => return None,
        }
    }

    fn split_periph_reg(s: &str) -> Option<(&str, &str)> {
        s.split_once('.').or_else(|| s.split_once('_'))
    }

    if let (Some((dp, dr)), Some((qp, qr))) = (split_periph_reg(d_trim), split_periph_reg(q_trim)) {
        if let (Some(_), Some(_)) = (hw_tokens_compatible(dp, qp), hw_tokens_compatible(dr, qr)) {
            return Some(3);
        }
    }

    if !q_trim.contains('_') && !q_trim.contains('.') {
        if let Some((_, doc_short_reg)) = split_periph_reg(d_trim) {
            if hw_tokens_compatible(doc_short_reg, q_trim).is_some() {
                return Some(3);
            }
        }
    }

    None
}

/// Checks whether `haystack` contains `needle` at hardware identifier boundaries,
/// ensuring a trailing digit or short token does not match a longer number (e.g. `PA1` never matches `PA10`).
pub fn contains_hw_token_bounded(haystack: &str, needle: &str) -> bool {
    let h = haystack.to_ascii_uppercase();
    let n = needle.trim().to_ascii_uppercase();
    if n.is_empty() || n.len() > h.len() {
        return false;
    }
    for (start, _) in h.match_indices(&n) {
        let prev_ok = h[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        let tail = &h[start + n.len()..];
        if tail.starts_with("...") {
            continue;
        }
        let next_ch = tail.chars().next();
        let next_ok = if n.ends_with(|c: char| c.is_ascii_digit()) || n.len() <= 4 {
            next_ch.is_none_or(|c| !c.is_ascii_alphanumeric())
        } else {
            next_ch.is_none_or(|c| !c.is_ascii_digit())
        };
        if prev_ok && next_ok {
            return true;
        }
    }
    false
}

/// Parses either C-style hex (`0x41C00004`, `0x400`) or vendor-style hex (`41C00004h`, `400h`)
/// into a canonical `u64` integer for exact numerical address/offset comparison.
pub fn parse_hw_hex(token: &str) -> Option<u64> {
    let clean = token.trim().replace('_', "");
    let hex = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
        .or_else(|| clean.strip_suffix('h'))
        .or_else(|| clean.strip_suffix('H'))?;
    (!hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| u64::from_str_radix(hex, 16).ok())?
}

/// Resolves `target` into one or more converted bundle directories.
/// If `target` is itself a bundle (contains `meta.json`), returns `[target]`.
/// Otherwise searches `target` (and `target/output` if `target` is `.`) for subdirectories with `meta.json`.
pub fn resolve_bundles(target: &Path) -> Result<Vec<PathBuf>> {
    let is_bundle = |p: &Path| p.join("meta.json").exists() && p.join("INDEX.md").exists();
    if is_bundle(target) {
        return Ok(vec![target.to_path_buf()]);
    }
    let output_candidate = Path::new("output").join(target);
    if is_bundle(&output_candidate) {
        return Ok(vec![output_candidate]);
    }

    let mut bundles = Vec::new();
    let mut search_roots = vec![target.to_path_buf()];
    if target.join("output").is_dir() {
        search_roots.push(target.join("output"));
    }
    for root in search_roots {
        for entry in fs::read_dir(&root).into_iter().flatten().flatten() {
            let p = entry.path();
            if p.is_dir() && is_bundle(&p) && !bundles.contains(&p) {
                bundles.push(p);
            }
        }
    }

    bundles.sort();
    if bundles.is_empty() {
        return Err(ChipdocError::BundleNotFound(target.to_path_buf()));
    }
    Ok(bundles)
}

/// Loads `BundleStatus` from a bundle directory's `meta.json`.
pub fn load_bundle_status(bundle_dir: &Path) -> Option<BundleStatus> {
    #[derive(Deserialize)]
    struct MetaFile {
        metadata: DocMetadata,
        sanity: SanityReport,
    }
    let content = fs::read_to_string(bundle_dir.join("meta.json")).ok()?;
    let parsed: MetaFile = serde_json::from_str(&content).ok()?;
    Some(BundleStatus {
        bundle_dir: bundle_dir.to_path_buf(),
        metadata: parsed.metadata,
        sanity: parsed.sanity,
    })
}

/// Scans a workspace root for converted bundles and unconverted `.pdf` files.
pub fn scan_workspace_status(workspace_root: &Path) -> WorkspaceStatus {
    let mut bundles = Vec::new();
    let mut converted_stems = std::collections::HashSet::new();

    for d in resolve_bundles(workspace_root).into_iter().flatten() {
        if let Some(st) = load_bundle_status(&d) {
            converted_stems.insert(st.metadata.doc_stem.clone());
            bundles.push(st);
        }
    }

    let mut pdfs = Vec::new();
    collect_pdfs_bounded(workspace_root, 0, 3, &mut pdfs);
    pdfs.sort();
    let unconverted_pdfs = pdfs
        .into_iter()
        .filter(|p| {
            !converted_stems.contains(p.file_stem().and_then(|s| s.to_str()).unwrap_or_default())
        })
        .collect();
    WorkspaceStatus {
        bundles,
        unconverted_pdfs,
    }
}

fn collect_pdfs_bounded(dir: &Path, depth: usize, max_depth: usize, out: &mut Vec<PathBuf>) {
    if depth > max_depth {
        return;
    }
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if p.is_dir() {
            if !name_str.starts_with('.')
                && !matches!(
                    name_str.as_ref(),
                    "target" | "node_modules" | "output" | "bin"
                )
            {
                collect_pdfs_bounded(&p, depth + 1, max_depth, out);
            }
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
        {
            out.push(p);
        }
    }
}

fn bundle_display_name(bundle_dir: &Path) -> String {
    bundle_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("bundle")
        .to_string()
}

fn append_md_preview(
    out: &mut String,
    file_path: &str,
    all_lines: &[&str],
    start_idx: usize,
    max_lines: usize,
) {
    if max_lines == 0 {
        return;
    }
    out.push_str("---\n");
    for l in all_lines.iter().skip(start_idx).take(max_lines) {
        out.push_str(l);
        out.push('\n');
    }
    if all_lines.len() > start_idx + max_lines {
        out.push_str(&format!(
            "\n... (+{} more lines in `{file_path}`; pass `--max-lines` or Read with offset={})\n",
            all_lines.len() - (start_idx + max_lines),
            start_idx + max_lines + 1
        ));
    }
}

fn split_batch_queries(raw: &str) -> Vec<&str> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Queries registers and bitfields across one or more bundles with hardware hex/symbol normalization,
/// comma-separated batch queries (`"A, B, C"`), and hardware concept alias expansion (`aliases.tsv`).
#[allow(clippy::too_many_lines)]
pub fn query_registers_formatted(
    bundles: &[PathBuf],
    raw_query: &str,
    limit: usize,
    compact: bool,
) -> Result<String> {
    let parts = split_batch_queries(raw_query);
    if parts.len() > 1 {
        let mut combined = String::new();
        for part in parts {
            combined.push_str(&query_single_register_formatted(
                bundles, part, limit, compact,
            )?);
        }
        return Ok(combined);
    }
    query_single_register_formatted(bundles, raw_query, limit, compact)
}

#[allow(clippy::too_many_lines)]
fn query_single_register_formatted(
    bundles: &[PathBuf],
    raw_query: &str,
    limit: usize,
    compact: bool,
) -> Result<String> {
    let q = NormalizedHwQuery::parse(raw_query);
    let sym_upper = q.symbol.to_ascii_uppercase();
    let raw_upper = q.raw.to_ascii_uppercase();
    let alias_targets: Vec<String> = crate::profile::expand_query_with_aliases(bundles, raw_query)
        .into_iter()
        .skip(1)
        .map(|s| s.to_ascii_uppercase())
        .collect();

    #[derive(Clone)]
    struct RegCard {
        bundle_name: String,
        peripheral: String,
        register: String,
        offset: String,
        reset: String,
        location: String,
        start_page: usize,
        end_page: usize,
        page: String,
        fields: Vec<(String, String, String, String, String)>,
        match_score: u8,
    }

    let per_bundle: Vec<Vec<RegCard>> = bundles
        .par_iter()
        .map(|bundle_dir| {
            let Ok(content) = fs::read_to_string(bundle_dir.join("index").join("registers.tsv"))
            else {
                return Vec::new();
            };
            let bundle_name = bundle_display_name(bundle_dir);
            let mut cards: Vec<RegCard> = Vec::new();

            for line in content.lines().skip(1) {
                let cols: Vec<&str> = line.split('\t').collect();
                if cols.len() < 11 {
                    continue;
                }
                let (periph, reg, offset, reset) = (cols[0], cols[1], cols[2], cols[3]);
                let (bits, field, access, f_reset, desc) =
                    (cols[4], cols[5], cols[6], cols[7], cols[8]);
                let (loc, page_str) = (cols[9], cols[10]);
                let page_num = page_str.parse::<usize>().unwrap_or(0);
                let field_tuple = (
                    bits.into(),
                    field.into(),
                    access.into(),
                    f_reset.into(),
                    desc.into(),
                );
                if let Some(card) = cards.last_mut().filter(|last| {
                    last.peripheral == periph
                        && last.register == reg
                        && last.offset == offset
                        && (last.start_page..=last.end_page + 1).contains(&page_num)
                }) {
                    if page_num > card.end_page {
                        card.end_page = page_num;
                        card.page = format!("{}-{}", card.start_page, card.end_page);
                    }
                    if !card
                        .fields
                        .iter()
                        .any(|(b, f, _, _, _)| b == bits && f == field)
                    {
                        card.fields.push(field_tuple);
                    }
                } else {
                    cards.push(RegCard {
                        bundle_name: bundle_name.clone(),
                        peripheral: periph.into(),
                        register: reg.into(),
                        offset: offset.into(),
                        reset: reset.into(),
                        location: loc.into(),
                        start_page: page_num,
                        end_page: page_num,
                        page: page_str.into(),
                        fields: vec![field_tuple],
                        match_score: 0,
                    });
                }
            }

            for card in &mut cards {
                let (periph_u, reg_u) = (
                    card.peripheral.to_ascii_uppercase(),
                    card.register.to_ascii_uppercase(),
                );
                let (reg_prefix, short_reg) = card
                    .register
                    .split_once('_')
                    .unwrap_or(("", &card.register));
                let short_reg_u = short_reg.to_ascii_uppercase();
                let (combined_dot, combined_under) =
                    (format!("{periph_u}.{reg_u}"), format!("{periph_u}_{reg_u}"));
                let (combined_short_dot, combined_short_under) = (
                    format!("{periph_u}.{short_reg_u}"),
                    format!("{periph_u}_{short_reg_u}"),
                );
                let hex_match = q
                    .hex_value
                    .zip(parse_hw_hex(&card.offset))
                    .is_some_and(|(a, b)| a == b);

                let periph_filter_ok = q.peripheral_hint.as_ref().is_none_or(|ph| {
                    periph_u.contains(ph)
                        || reg_u.starts_with(ph)
                        || hw_tokens_compatible(&card.peripheral, ph).is_some()
                        || (!reg_prefix.is_empty()
                            && hw_tokens_compatible(reg_prefix, ph).is_some())
                });

                let exact_reg_match = reg_u == raw_upper
                    || (!q.explicit_sep && short_reg_u == raw_upper)
                    || (periph_filter_ok
                        && (combined_dot == raw_upper
                            || combined_under == raw_upper
                            || combined_short_dot == raw_upper
                            || combined_short_under == raw_upper
                            || (q
                                .peripheral_hint
                                .as_deref()
                                .is_some_and(|ph| periph_u == ph)
                                && (reg_u == sym_upper || short_reg_u == sym_upper))));

                let template_reg_match = periph_filter_ok
                    && (hw_tokens_compatible(&card.register, &q.raw).is_some()
                        || hw_tokens_compatible(&combined_under, &q.raw).is_some()
                        || hw_tokens_compatible(&combined_short_under, &q.raw).is_some()
                        || hw_tokens_compatible(&card.register, &q.symbol).is_some()
                        || hw_tokens_compatible(short_reg, &q.symbol).is_some());

                let exact_bitfield_match = card.fields.iter().any(|(_, f, _, _, _)| {
                    let fu = f.to_ascii_uppercase();
                    let fb = fu.split('[').next().unwrap_or(&fu);
                    (!q.explicit_sep
                        && (fu == raw_upper
                            || fb == raw_upper
                            || hw_tokens_compatible(fb, &q.raw).is_some()))
                        || (periph_filter_ok
                            && (fu == sym_upper
                                || fb == sym_upper
                                || hw_tokens_compatible(fb, &q.symbol).is_some()))
                });

                let alias_match = alias_targets.iter().any(|at| {
                    periph_u == *at
                        || reg_u == *at
                        || short_reg_u == *at
                        || hw_tokens_compatible(&card.peripheral, at).is_some()
                        || hw_tokens_compatible(&card.register, at).is_some()
                });
                let periph_match = alias_match
                    || (q.peripheral_hint.is_none()
                        && hw_tokens_compatible(&card.peripheral, &q.raw).is_some());

                let substring_match = (periph_filter_ok
                    && (reg_u.contains(&sym_upper)
                        || (sym_upper.len() >= 4
                            && card.fields.iter().any(|(_, f, _, _, _)| {
                                f.to_ascii_uppercase().contains(&sym_upper)
                            }))
                        || combined_dot.contains(&raw_upper)
                        || combined_under.contains(&raw_upper)))
                    || (!q.explicit_sep
                        && (reg_u.contains(&raw_upper)
                            || (raw_upper.len() >= 4
                                && card.fields.iter().any(|(_, f, _, _, _)| {
                                    f.to_ascii_uppercase().contains(&raw_upper)
                                }))));

                card.match_score = if hex_match || exact_reg_match {
                    5
                } else if template_reg_match || exact_bitfield_match {
                    4
                } else if periph_match {
                    3
                } else if substring_match {
                    2
                } else {
                    0
                };
            }

            cards.into_iter().filter(|c| c.match_score > 0).collect()
        })
        .collect();

    let mut all_cards: Vec<RegCard> = per_bundle.into_iter().flatten().collect();
    all_cards.sort_by_key(|a| std::cmp::Reverse(a.match_score));
    if let Some(best_score) = all_cards.first().map(|c| c.match_score).filter(|&s| s >= 4) {
        all_cards.retain(|c| c.match_score == best_score);
    }

    let total_found = all_cards.len();
    if total_found == 0 {
        return Ok(format!(
            "No register or bitfield matches for '{raw_query}'. Try `chipdoc search \"{raw_query}\"` or `chipdoc table \"{raw_query}\"`.\n"
        ));
    }

    let mut out = String::new();
    let mut total_shown = 0usize;

    for card in all_cards.into_iter().take(limit) {
        total_shown += 1;
        let hex_norm = parse_hw_hex(&card.offset)
            .map(|v| format!(" (0x{v:X})"))
            .unwrap_or_default();
        out.push_str(&format!(
            "[{}] {}.{} | Offset: {}{hex_norm} | Reset: {} | p. {} ({})\n",
            card.bundle_name,
            card.peripheral,
            card.register,
            card.offset,
            card.reset,
            card.page,
            card.location,
        ));
        for (bits, fname, acc, frst, desc) in &card.fields {
            let short_desc = if compact && desc.len() > 120 {
                format!("{}...", &desc[..117])
            } else {
                desc.clone()
            };
            out.push_str(&format!(
                "  [{bits:>5}] {fname:<18} ({acc}, reset={frst}): {short_desc}\n"
            ));
        }
        out.push('\n');
    }

    if total_found > total_shown {
        out.push_str(&format!(
            "... +{} more matching registers omitted (pass `--limit {}` to view all).\n",
            total_found - total_shown,
            total_found
        ));
    }

    Ok(out)
}

fn has_exact_number_boundary(text: &str, pat: &str) -> bool {
    if pat.is_empty() || pat.len() > text.len() {
        return false;
    }
    for (idx, _) in text.match_indices(pat) {
        let prev_ok = text[..idx]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        let next_ch = text[idx + pat.len()..].chars().next();
        let next_ok = next_ch.is_none_or(|c| !c.is_ascii_digit() && c != '-');
        if prev_ok && next_ok {
            return true;
        }
    }
    false
}

fn score_caption_or_id_hit(id: &str, caption: &str, q_lower: &str) -> u8 {
    if q_lower.is_empty() {
        return 1;
    }
    let id_lower = id.to_ascii_lowercase();
    let cap_lower = caption.to_ascii_lowercase();

    let id_target = if let Some(rest) = q_lower.strip_prefix("table ") {
        Some(format!("table-{}", rest.trim()))
    } else if let Some(rest) = q_lower.strip_prefix("figure ") {
        Some(format!("fig-{}", rest.trim()))
    } else {
        q_lower
            .strip_prefix("fig.")
            .or_else(|| q_lower.strip_prefix("fig "))
            .map(|rest| format!("fig-{}", rest.trim()))
    };

    if id_lower == q_lower
        || cap_lower == q_lower
        || has_exact_number_boundary(&cap_lower, q_lower)
        || id_target
            .as_deref()
            .is_some_and(|t| id_lower == t || has_exact_number_boundary(&id_lower, t))
    {
        3
    } else if cap_lower.contains(q_lower)
        || id_lower.contains(q_lower)
        || id_target.as_deref().is_some_and(|t| id_lower.contains(t))
    {
        2
    } else {
        1
    }
}

/// Queries tables across one or more bundles, optionally rendering the full Markdown table directly.
pub fn query_tables_formatted(
    bundles: &[PathBuf],
    query: &str,
    show_markdown: bool,
    max_rows: usize,
    limit: usize,
) -> Result<String> {
    query_tables_formatted_with_filter(bundles, query, show_markdown, max_rows, limit, None)
}

/// Queries tables across one or more bundles with optional inline row filtering (`--row-filter`)
/// and hardware concept alias expansion.
pub fn query_tables_formatted_with_filter(
    bundles: &[PathBuf],
    query: &str,
    show_markdown: bool,
    max_rows: usize,
    limit: usize,
    row_filter: Option<&str>,
) -> Result<String> {
    if let Some(pat) = row_filter {
        RegexBuilder::new(pat)
            .case_insensitive(true)
            .build()
            .map_err(|e| ChipdocError::InvalidRegex {
                pattern: pat.to_string(),
                message: e.to_string(),
            })?;
    }
    let q_lower = query.trim().to_ascii_lowercase();
    let expanded_queries: Vec<String> = crate::profile::expand_query_with_aliases(bundles, query)
        .into_iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let hits_per_bundle: Vec<Vec<(u8, PathBuf, String, String)>> = bundles
        .par_iter()
        .map(|bundle_dir| {
            let Ok(content) = fs::read_to_string(bundle_dir.join("index").join("tables.tsv"))
            else {
                return Vec::new();
            };
            let bundle_name = bundle_display_name(bundle_dir);
            let mut hits = Vec::new();
            for line in content.lines().skip(1) {
                let line_low = line.to_ascii_lowercase();
                let Some(matched_q) = expanded_queries
                    .iter()
                    .find(|cand_q| line_low.contains(cand_q.as_str()))
                else {
                    continue;
                };
                let cols: Vec<&str> = line.split('\t').collect();
                if cols.len() < 6 {
                    continue;
                }
                let mut score = score_caption_or_id_hit(cols[0], cols[1], matched_q);
                if matched_q != &q_lower {
                    score = score.min(2);
                }
                hits.push((
                    score,
                    bundle_dir.clone(),
                    bundle_name.clone(),
                    line.to_string(),
                ));
            }
            hits
        })
        .collect();

    let mut all_hits: Vec<(u8, PathBuf, String, String)> =
        hits_per_bundle.into_iter().flatten().collect();
    all_hits.sort_by_key(|a| std::cmp::Reverse(a.0));

    if all_hits.is_empty() {
        return Ok(format!(
            "No tables matched '{query}'. Try `chipdoc search \"{query}\"` to search inside table cells.\n"
        ));
    }

    let total = all_hits.len();
    let should_show_md = show_markdown || row_filter.is_some() || total <= 2;
    let mut out = String::new();

    for (idx, (_, bdir, bname, raw_line)) in all_hits.into_iter().take(limit).enumerate() {
        let c: Vec<&str> = raw_line.split('\t').collect();
        out.push_str(&format!(
            "[{bname}] {} | {} | {} rows | pp. {} ({})\n  Columns: {}\n",
            c[0], c[1], c[3], c[5], c[4], c[2]
        ));

        if should_show_md && idx < 5 {
            if let Some(md_table) =
                extract_markdown_table_at_location(&bdir, c[4], max_rows, row_filter)
            {
                out.push('\n');
                for l in md_table {
                    out.push_str("  ");
                    out.push_str(&l);
                    out.push('\n');
                }
            }
        }
        out.push('\n');
    }

    if total > limit {
        out.push_str(&format!(
            "... +{} more tables matched (refine query or pass `--limit`).\n",
            total - limit
        ));
    }

    Ok(out)
}

fn extract_markdown_table_at_location(
    bundle_dir: &Path,
    location: &str,
    max_rows: usize,
    row_filter: Option<&str>,
) -> Option<Vec<String>> {
    let (rel_file, line_str) = location.rsplit_once(':')?;
    let start_line: usize = line_str.parse().ok()?;
    let full_path = bundle_dir.join(rel_file);
    let content = fs::read_to_string(full_path).ok()?;

    let filter_re =
        row_filter.and_then(|pat| RegexBuilder::new(pat).case_insensitive(true).build().ok());
    let filter_lit = row_filter.map(|s| s.to_ascii_lowercase());

    let mut out = Vec::new();
    let mut pipe_row_idx = 0usize;
    let mut total_body_rows = 0usize;
    let mut matched_body_rows = 0usize;
    let mut truncated = false;
    let mut seen_pipe_row = false;

    for line in content.lines().skip(start_line.saturating_sub(1)) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if seen_pipe_row {
                break;
            }
            continue;
        }
        if seen_pipe_row && !trimmed.starts_with('|') {
            break;
        }
        if !trimmed.starts_with('|') {
            out.push(line.to_string());
            continue;
        }

        seen_pipe_row = true;
        pipe_row_idx += 1;
        // Row 1 is the header row (`| Col1 | Col2 |`), Row 2 is the separator row (`| --- | --- |`)
        if pipe_row_idx <= 2 || trimmed.contains("---") {
            out.push(line.to_string());
            continue;
        }

        total_body_rows += 1;
        let row_matches = if let Some(ref re) = filter_re {
            re.is_match(line)
        } else if let Some(ref lit) = filter_lit {
            line.to_ascii_lowercase().contains(lit)
        } else {
            true
        };

        if row_matches {
            matched_body_rows += 1;
            if matched_body_rows <= max_rows {
                out.push(line.to_string());
            } else {
                truncated = true;
            }
        }
    }

    if let Some(pat) = row_filter {
        out.push(format!(
            "| ... (Showing {matched_body_rows} of {total_body_rows} rows matching '{pat}') |"
        ));
    } else if truncated {
        out.push(format!(
            "| ... (truncated at {max_rows} rows; read `{location}` for full table) |"
        ));
    }
    Some(out)
}

fn contains_word_bounded(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    for (idx, _) in haystack.match_indices(needle) {
        let prev_ok = haystack[..idx]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        let next_ok = haystack[idx + needle.len()..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        if prev_ok && next_ok {
            return true;
        }
    }
    false
}

/// Queries section shards by ID, slug, or title keyword and prints either the section summary or content.
pub fn query_sections_formatted(
    bundles: &[PathBuf],
    query: &str,
    max_lines: usize,
) -> Result<String> {
    let q_lower = query.trim().to_ascii_lowercase();
    let alias_queries: Vec<String> = crate::profile::expand_query_with_aliases(bundles, query)
        .into_iter()
        .skip(1)
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let mut out = String::new();
    let mut matches = Vec::new();

    for bundle_dir in bundles {
        let Ok(content) = fs::read_to_string(bundle_dir.join("index").join("sections.tsv")) else {
            continue;
        };
        let bundle_name = bundle_display_name(bundle_dir);

        for line in content.lines().skip(1) {
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() < 8 {
                continue;
            }
            let (sec_id, title, file_path) = (cols[0], cols[1], cols[2]);
            let title_lower = title.to_ascii_lowercase();
            let fpath_lower = file_path.to_ascii_lowercase();

            let score: u8 = if q_lower.is_empty() {
                1
            } else if title_lower.starts_with(&format!("{q_lower} "))
                || title_lower.starts_with(&format!("{q_lower}. "))
            {
                4
            } else if sec_id.eq_ignore_ascii_case(&q_lower) || title_lower == q_lower {
                3
            } else if contains_word_bounded(&title_lower, &q_lower)
                || contains_word_bounded(&fpath_lower, &q_lower)
            {
                2
            } else if title_lower.contains(&q_lower)
                || fpath_lower.contains(&q_lower)
                || alias_queries.iter().any(|aq| {
                    contains_word_bounded(&title_lower, aq)
                        || contains_word_bounded(&fpath_lower, aq)
                })
            {
                1
            } else {
                0
            };

            if score > 0 {
                matches.push((
                    score,
                    bundle_dir.clone(),
                    bundle_name.clone(),
                    line.to_string(),
                ));
            }
        }
    }

    matches.sort_by_key(|a| std::cmp::Reverse(a.0));

    // Dotted sub-section lookup (`10.3`, `3.7`, `6.4.1`) inside `sections/*.md`
    static RE_DOTTED_SEC: OnceLock<Regex> = OnceLock::new();
    let re_dotted =
        RE_DOTTED_SEC.get_or_init(|| Regex::new(r"^(\d+(?:\.\d+)+)").expect("valid regex"));

    if matches.is_empty() {
        if let Some(caps) = re_dotted.captures(&q_lower) {
            let dotted_num = caps.get(1).expect("group 1").as_str();
            for bundle_dir in bundles {
                let bundle_name = bundle_display_name(bundle_dir);
                let Ok(content) = fs::read_to_string(bundle_dir.join("index").join("sections.tsv"))
                else {
                    continue;
                };
                for line in content.lines().skip(1) {
                    let cols: Vec<&str> = line.split('\t').collect();
                    if cols.len() < 8 {
                        continue;
                    }
                    let (sec_id, title, file_path) = (cols[0], cols[1], cols[2]);
                    let (lines_cnt, pages, tables, regs) = (cols[3], cols[4], cols[5], cols[6]);

                    let Ok(md) = fs::read_to_string(bundle_dir.join(file_path)) else {
                        continue;
                    };
                    let all_lines: Vec<&str> = md.lines().collect();
                    let matches_dotted_heading = |l: &str| {
                        l.trim_start()
                            .strip_prefix("##")
                            .and_then(|s| {
                                s.trim_start_matches('#')
                                    .trim_start()
                                    .to_ascii_lowercase()
                                    .strip_prefix(dotted_num)
                                    .and_then(|r| {
                                        r.chars()
                                            .next()
                                            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '.')
                                            .then_some(())
                                    })
                            })
                            .is_some()
                    };
                    let has_mini_toc_page_suffix = |l: &str| {
                        let head = l.rsplit_once(" (p. ").map_or(l, |(h, _)| h).trim();
                        let words: Vec<&str> = head.split_whitespace().collect();
                        words.len() >= 3
                            && words.last().is_some_and(|w| {
                                (2..=4).contains(&w.len()) && w.chars().all(|c| c.is_ascii_digit())
                            })
                    };
                    let found_idx = all_lines
                        .iter()
                        .position(|l| matches_dotted_heading(l) && !has_mini_toc_page_suffix(l))
                        .or_else(|| all_lines.iter().position(|l| matches_dotted_heading(l)));

                    if let Some(start_idx) = found_idx {
                        out.push_str(&format!(
                            "[{bundle_name}] Section {sec_id}: {title} | pp. {pages} | {lines_cnt} lines, {tables} tables, {regs} regs | `{file_path}:{}`\n",
                            start_idx + 1
                        ));
                        append_md_preview(&mut out, file_path, &all_lines, start_idx, max_lines);
                        return Ok(out);
                    }
                }
            }
        }

        return Ok(format!(
            "No sections matched '{query}'. Run `chipdoc section \"\"` to list all sections.\n"
        ));
    }

    for (idx, (score, bdir, bname, raw_line)) in matches.iter().enumerate() {
        let c: Vec<&str> = raw_line.split('\t').collect();
        let (sid, title, fpath, lcnt, pages, tabs, regs) =
            (c[0], c[1], c[2], c[3], c[4], c[5], c[6]);
        out.push_str(&format!(
            "[{bname}] Section {sid}: {title} | pp. {pages} | {lcnt} lines, {tabs} tables, {regs} regs | `{fpath}`\n"
        ));

        // If 1 or 2 sections matched (or top match is an exact chapter/ID hit) and max_lines > 0, print the section content preview
        if (matches.len() <= 2 || *score >= 3) && max_lines > 0 && idx == 0 {
            if let Ok(md) = fs::read_to_string(bdir.join(fpath)) {
                let all_lines: Vec<&str> = md.lines().collect();
                append_md_preview(&mut out, fpath, &all_lines, 0, max_lines);
            }
        }
    }

    Ok(out)
}

/// Extracts Markdown content corresponding to specific 1-based PDF page number(s) from a bundle.
pub fn query_pages_formatted(
    bundle_dir: &Path,
    page_expr: &str,
    max_lines: usize,
) -> Result<String> {
    let target_pages = parse_page_range_expr(page_expr)?;

    // Fast exact lookup via `index/pages.tsv` when present
    if let Ok(pages_content) = fs::read_to_string(bundle_dir.join("index").join("pages.tsv")) {
        let ranges: Vec<(usize, String, usize, usize)> = pages_content
            .lines()
            .skip(1)
            .filter_map(|line| {
                let c: Vec<&str> = line.split('\t').collect();
                (c.len() >= 4).then(|| {
                    Some((
                        c[0].parse().ok()?,
                        c[1].to_string(),
                        c[2].parse().ok()?,
                        c[3].parse().ok()?,
                    ))
                })?
            })
            .filter(|(p, _, _, _)| target_pages.contains(p))
            .collect();
        if !ranges.is_empty() {
            let mut out = String::new();
            let mut printed_lines = 0usize;
            for (page_num, rel_path, start_line, end_line) in ranges {
                let Ok(md) = fs::read_to_string(bundle_dir.join(&rel_path)) else {
                    continue;
                };
                let all_lines: Vec<&str> = md.lines().collect();
                out.push_str(&format!(
                    "=== `{rel_path}` (page {page_num}, lines {start_line}-{end_line}) ===\n"
                ));
                for (idx, line) in all_lines
                    .iter()
                    .enumerate()
                    .take(end_line.min(all_lines.len()))
                    .skip(start_line.saturating_sub(1))
                    .filter(|(_, l)| !l.starts_with("<!-- page:"))
                {
                    out.push_str(&format!("{:>4}: {}\n", idx + 1, line));
                    printed_lines += 1;
                    if printed_lines >= max_lines {
                        out.push_str(&format!(
                            "... (truncated at {max_lines} lines; pass `--max-lines` or inspect `{rel_path}:{}`)\n",
                            idx + 2
                        ));
                        return Ok(out);
                    }
                }
                out.push('\n');
            }
            if printed_lines > 0 {
                return Ok(out);
            }
        }
    }

    let sec_tsv = bundle_dir.join("index").join("sections.tsv");
    let content = fs::read_to_string(&sec_tsv).map_err(|source| ChipdocError::Io {
        path: sec_tsv,
        source,
    })?;

    let mut matching_files = Vec::new();
    for line in content.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 5 {
            continue;
        }
        let file_path = cols[2];
        let pages_str = cols[4].trim();
        let page_bounds = if let Some((s, e)) = pages_str.split_once('-') {
            s.parse::<usize>().ok().zip(e.parse::<usize>().ok())
        } else {
            pages_str.parse::<usize>().ok().map(|p| (p, p))
        };
        if let Some((sp, ep)) = page_bounds {
            if target_pages.iter().any(|&p| p >= sp && p <= ep) {
                matching_files.push((file_path.to_string(), sp, ep));
            }
        }
    }

    if matching_files.is_empty() {
        return Ok(format!(
            "No converted section covers page(s) '{page_expr}'.\n"
        ));
    }

    let re_page_marker =
        Regex::new(r"(?:<!--\s*page:\s*(\d+)\s*-->|\(p\.\s*(\d+)\))").expect("valid regex");
    let mut out = String::new();
    let mut printed_lines = 0usize;

    for (rel_path, sp, ep) in matching_files {
        let full_path = bundle_dir.join(&rel_path);
        let Ok(md) = fs::read_to_string(&full_path) else {
            continue;
        };

        out.push_str(&format!("=== `{rel_path}` (shard pp. {sp}-{ep}) ===\n"));
        let mut current_page_in_target =
            (ep.saturating_sub(sp)) <= 1 && target_pages.iter().any(|&p| p >= sp && p <= ep);

        for (line_idx, line) in md.lines().enumerate() {
            if let Some(caps) = re_page_marker.captures(line) {
                if let Some(m) = caps.get(1).or_else(|| caps.get(2)) {
                    if let Ok(pnum) = m.as_str().parse::<usize>() {
                        current_page_in_target = target_pages.contains(&pnum);
                    }
                }
            }
            if line.starts_with("<!-- page:") {
                continue;
            }
            if current_page_in_target {
                out.push_str(&format!("{:>4}: {}\n", line_idx + 1, line));
                printed_lines += 1;
                if printed_lines >= max_lines {
                    out.push_str(&format!(
                        "... (truncated at {max_lines} lines; pass `--max-lines` or inspect `{rel_path}:{}`)\n",
                        line_idx + 2
                    ));
                    return Ok(out);
                }
            }
        }
        out.push('\n');
    }

    if printed_lines == 0 {
        out.push_str(
            "No explicit `(p. N)` markers found for that exact page inside the shard; use `chipdoc section` to view the full shard.\n",
        );
    }

    Ok(out)
}

/// Queries the Hardware Cross-Reference Graph (`index/xref.tsv`) across bundles,
/// supporting comma-separated multi-symbol queries (`"PA0, PA1"`) and alias expansion.
pub fn query_xref_formatted(bundles: &[PathBuf], symbol: &str, limit: usize) -> Result<String> {
    let parts = split_batch_queries(symbol);
    if parts.len() > 1 {
        let mut combined = String::new();
        for part in parts {
            combined.push_str(&query_single_xref_formatted(bundles, part, limit)?);
        }
        return Ok(combined);
    }
    query_single_xref_formatted(bundles, symbol, limit)
}

fn query_single_xref_formatted(bundles: &[PathBuf], symbol: &str, limit: usize) -> Result<String> {
    type XrefRow = (String, String, String, String, String, String);
    let to_xref_row = |c: &[&str]| -> XrefRow {
        (
            c[0].into(),
            c[1].into(),
            c[2].into(),
            c[3].into(),
            c[4].into(),
            c[5].into(),
        )
    };
    let q = NormalizedHwQuery::parse(symbol);
    let (sym_upper, raw_upper) = (q.symbol.to_ascii_uppercase(), q.raw.to_ascii_uppercase());
    let alias_targets: Vec<String> = crate::profile::expand_query_with_aliases(bundles, symbol)
        .into_iter()
        .skip(1)
        .map(|s| s.to_ascii_uppercase())
        .collect();

    let per_bundle: Vec<(String, Vec<XrefRow>)> = bundles
        .par_iter()
        .map(|bundle_dir| {
            let bundle_name = bundle_display_name(bundle_dir);
            let xref_tsv = bundle_dir.join("index").join("xref.tsv");
            let mut scored_hits: Vec<(u8, XrefRow)> = Vec::new();

            if let Ok(content) = fs::read_to_string(&xref_tsv) {
                let mut seen_loc = std::collections::HashSet::new();
                for line in content.lines().skip(1) {
                    let cols: Vec<&str> = line.split('\t').collect();
                    if cols.len() < 6 {
                        continue;
                    }
                    let (xsym, xperiph) = (cols[0], cols[2]);
                    let (xsym_u, xperiph_u) =
                        (xsym.to_ascii_uppercase(), xperiph.to_ascii_uppercase());
                    let periph_hint_ok = q.peripheral_hint.as_ref().is_none_or(|ph| {
                        hw_tokens_compatible(xperiph, ph).is_some()
                            || contains_hw_token_bounded(&xsym_u, ph)
                    });
                    let score: u8 = if xsym_u == raw_upper
                        || (!q.explicit_sep && xsym_u == sym_upper)
                    {
                        4
                    } else if hw_tokens_compatible(xsym, &q.raw).is_some()
                        || (q.peripheral_hint.is_none()
                            && (xperiph_u == raw_upper
                                || hw_tokens_compatible(xperiph, &q.raw).is_some()))
                        || (periph_hint_ok && hw_tokens_compatible(xsym, &q.symbol).is_some())
                    {
                        3
                    } else if contains_hw_token_bounded(&xsym_u, &raw_upper)
                        || (periph_hint_ok && contains_hw_token_bounded(&xsym_u, &sym_upper))
                        || alias_targets.iter().any(|at| {
                            xsym_u == *at
                                || xperiph_u == *at
                                || hw_tokens_compatible(xsym, at).is_some()
                        })
                    {
                        2
                    } else if contains_hw_token_bounded(&cols[3].to_ascii_uppercase(), &raw_upper) {
                        1
                    } else {
                        0
                    };
                    if score > 0 && seen_loc.insert((cols[1].to_string(), cols[4].to_string())) {
                        scored_hits.push((score, to_xref_row(&cols)));
                    }
                }
            } else {
                for (kind, file) in [
                    ("section", "sections.tsv"),
                    ("register", "registers.tsv"),
                    ("table", "tables.tsv"),
                    ("figure", "figures.tsv"),
                ] {
                    let Ok(c) = fs::read_to_string(bundle_dir.join("index").join(file)) else {
                        continue;
                    };
                    for line in c
                        .lines()
                        .skip(1)
                        .filter(|l| contains_hw_token_bounded(&l.to_ascii_uppercase(), &sym_upper))
                    {
                        let summary = line.replace('\t', " | ");
                        scored_hits.push((
                            1,
                            to_xref_row(&[q.symbol.as_str(), kind, "-", &summary, "-", "-"]),
                        ));
                    }
                }
            }

            scored_hits.sort_by_key(|a| std::cmp::Reverse(a.0));
            if scored_hits.iter().any(|(s, _)| *s >= 2) {
                scored_hits.retain(|(s, _)| *s >= 2);
            }
            (
                bundle_name,
                scored_hits.into_iter().map(|(_, row)| row).collect(),
            )
        })
        .collect();

    let mut out = String::new();
    let mut total_hits = 0usize;

    for (bundle_name, hits) in per_bundle {
        if hits.is_empty() {
            continue;
        }
        total_hits += hits.len();
        out.push_str(&format!(
            "=== Cross-Reference Graph (`{bundle_name}`) for '{symbol}' ({} connections) ===\n",
            hits.len()
        ));
        for (sym, kind, periph, summary, loc, page) in hits.iter().take(limit) {
            out.push_str(&format!(
                "  [{kind:<9}] {sym:<16} ({periph}) -> {summary} | p. {page} ({loc})\n"
            ));
        }
        if hits.len() > limit {
            out.push_str(&format!(
                "  ... +{} more connections in `{bundle_name}` (pass `--limit` to expand)\n",
                hits.len() - limit
            ));
        }
        out.push('\n');
    }

    if total_hits == 0 {
        return Ok(format!(
            "No cross-reference graph connections found for '{symbol}'.\n"
        ));
    }

    Ok(out)
}

/// Queries figures across bundles and optionally renders cropped PNGs on demand (`--render`).
pub fn query_figures_formatted(
    bundles: &[PathBuf],
    query: &str,
    render_pdf: Option<&Path>,
    dpi: f32,
    pdfium_dir: Option<&Path>,
    limit: usize,
) -> Result<String> {
    let q_lower = query.trim().to_ascii_lowercase();

    let mut hits: Vec<(u8, PathBuf, String, String)> = Vec::new();

    for bundle_dir in bundles {
        let Ok(content) = fs::read_to_string(bundle_dir.join("index").join("figures.tsv")) else {
            continue;
        };
        let bundle_name = bundle_display_name(bundle_dir);

        for line in content.lines().skip(1) {
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() < 5 {
                continue;
            }
            let sec_file = cols[3].rsplit_once(':').map_or(cols[3], |(f, _)| f);
            let cap_low = cols[1].to_ascii_lowercase();
            let id_low = cols[0].to_ascii_lowercase();
            let sec_low = sec_file.to_ascii_lowercase();
            let is_pin_query = q_lower == "pin diagram" || q_lower == "pinout";
            let matched = q_lower.is_empty()
                || if q_lower.chars().all(|c| c.is_ascii_digit()) {
                    id_low == format!("fig-{q_lower}") || contains_word_bounded(&cap_low, &q_lower)
                } else {
                    id_low.contains(&q_lower)
                        || cap_low.contains(&q_lower)
                        || sec_low.contains(&q_lower)
                        || (is_pin_query
                            && (cap_low.contains("-pin")
                                || cap_low.contains("pinout")
                                || sec_low.contains("pin-configuration")))
                };
            if !matched {
                continue;
            }
            let score = score_caption_or_id_hit(cols[0], cols[1], &q_lower).max(1);
            hits.push((
                score,
                bundle_dir.clone(),
                bundle_name.clone(),
                line.to_string(),
            ));
        }
    }

    if hits.is_empty() {
        return Ok(format!("No figures matched '{query}'.\n"));
    }

    hits.sort_by_key(|a| std::cmp::Reverse(a.0));

    let top_hits: Vec<(u8, PathBuf, String, String)> = hits.into_iter().take(limit).collect();
    let needs_render = render_pdf.is_some()
        && top_hits.iter().any(|(_, bdir, _, line)| {
            let img_rel = line.split('\t').nth(2).unwrap_or("");
            !img_rel.is_empty() && !bdir.join(img_rel).exists()
        });
    let pdfium = needs_render.then(|| bind_pdfium(pdfium_dir)).transpose()?;
    let open_doc = match (&pdfium, render_pdf) {
        (Some(p), Some(pdf_path)) => {
            let doc = p
                .load_pdf_from_file(pdf_path, None)
                .map_err(|e| ChipdocError::Pdfium {
                    path: pdf_path.display().to_string(),
                    message: format!("{e:?}"),
                })?;
            Some((doc, pdf_path))
        }
        _ => None,
    };

    let mut out = String::new();
    for (_, bdir, bname, raw_line) in top_hits {
        let c: Vec<&str> = raw_line.split('\t').collect();
        let (fig_id, caption, img_rel, loc, page_str) = (c[0], c[1], c[2], c[3], c[4]);
        let bbox_str = c.get(5).copied().unwrap_or("");
        let img_full = bdir.join(img_rel);
        let mut status_tag = if !img_rel.is_empty() && img_full.exists() {
            "rendered"
        } else {
            "lazy (not yet rendered)"
        };

        if let Some((ref doc, pdf_path)) = open_doc {
            if !img_rel.is_empty() && !img_full.exists() {
                if let (Ok(page_num), Some(bbox)) =
                    (page_str.parse::<usize>(), parse_bbox_csv(bbox_str))
                {
                    render_single_figure_crop_from_doc(
                        doc, pdf_path, page_num, bbox, &img_full, dpi,
                    )?;
                    status_tag = "rendered on-demand";
                }
            }
        }

        out.push_str(&format!(
            "[{bname}] {fig_id} | {caption} | p. {page_str} ({loc}) | PNG: `{}` [{status_tag}]\n",
            img_full.display(),
        ));
    }

    Ok(out)
}

fn parse_bbox_csv(s: &str) -> Option<BBox> {
    let parts: Vec<f32> = s
        .split(',')
        .filter_map(|p| p.trim().parse::<f32>().ok())
        .collect();
    (parts.len() == 4).then(|| BBox::new(parts[0], parts[1], parts[2], parts[3]))
}

/// High-speed parallel search across one or more bundles using SIMD (`memchr::memmem`) for literals
/// and `Regex` for pattern queries, with token-safe truncation and overflow summaries.
pub fn parallel_bundle_search(
    bundles: &[PathBuf],
    pattern: &str,
    kind: &str,
    ignore_case: bool,
    limit: usize,
    compact: bool,
) -> Result<String> {
    let re = RegexBuilder::new(pattern)
        .case_insensitive(ignore_case)
        .build()
        .map_err(|e| ChipdocError::InvalidRegex {
            pattern: pattern.to_string(),
            message: e.to_string(),
        })?;

    let is_literal = !ignore_case
        && !pattern.chars().any(|c| {
            matches!(
                c,
                '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '^' | '$' | '|' | '\\'
            )
        });
    let simd_finder = is_literal.then(|| memmem::Finder::new(pattern.as_bytes()));
    let matches_line = |line: &str| -> bool {
        simd_finder
            .as_ref()
            .map_or_else(|| re.is_match(line), |f| f.find(line.as_bytes()).is_some())
    };

    let k = kind.trim().to_ascii_lowercase();
    let mut out = String::new();

    for bundle_dir in bundles {
        let bundle_name = bundle_display_name(bundle_dir);

        // 1. TSV index searches
        for (prefix, label, filename) in [
            ("reg", "Registers (`index/registers.tsv`)", "registers.tsv"),
            ("tab", "Tables (`index/tables.tsv`)", "tables.tsv"),
            ("fig", "Figures (`index/figures.tsv`)", "figures.tsv"),
            ("xref", "Cross-Refs (`index/xref.tsv`)", "xref.tsv"),
        ] {
            if k != "all" && !k.starts_with(prefix) {
                continue;
            }
            let Ok(content) = fs::read_to_string(bundle_dir.join("index").join(filename)) else {
                continue;
            };
            let all_matches: Vec<&str> = content
                .lines()
                .skip(1)
                .filter(|line| matches_line(line))
                .collect();
            if all_matches.is_empty() {
                continue;
            }
            out.push_str(&format!(
                "=== [{bundle_name}] {label} ({} hits) ===\n",
                all_matches.len()
            ));
            for m in all_matches.iter().take(limit) {
                let row = if compact && m.len() > 180 {
                    format!("{}...", &m[..177])
                } else {
                    (*m).to_string()
                };
                out.push_str(&format!("  {row}\n"));
            }
            if all_matches.len() > limit {
                out.push_str(&format!(
                    "  ... +{} more matches in `{filename}` (pass `--limit` to expand)\n",
                    all_matches.len() - limit
                ));
            }
            out.push('\n');
        }

        // 2. Parallel scan of `sections/*.md` using Rayon
        let sections_dir = bundle_dir.join("sections");
        if (k == "all" || k.starts_with("sec") || k == "md") && sections_dir.exists() {
            let mut md_paths: Vec<PathBuf> = fs::read_dir(&sections_dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("md"))
                .collect();
            md_paths.sort();

            let file_hits: Vec<(String, Vec<(usize, String)>)> = md_paths
                .par_iter()
                .filter_map(|path| {
                    let rel_name = path.file_name()?.to_str()?.to_string();
                    let content = fs::read_to_string(path).ok()?;
                    if let Some(ref finder) = simd_finder {
                        finder.find(content.as_bytes())?;
                    }
                    let hits: Vec<(usize, String)> = content
                        .lines()
                        .enumerate()
                        .filter(|(_, line)| matches_line(line))
                        .map(|(idx, line)| (idx + 1, line.to_string()))
                        .collect();
                    (!hits.is_empty()).then_some((rel_name, hits))
                })
                .collect();

            if !file_hits.is_empty() {
                let total_md_hits: usize = file_hits.iter().map(|(_, h)| h.len()).sum();
                out.push_str(&format!(
                    "=== [{bundle_name}] Markdown Sections (`sections/*.md`, {total_md_hits} hits across {} files) ===\n",
                    file_hits.len()
                ));
                let mut shown = 0usize;
                for (rel_name, hits) in &file_hits {
                    for (line_no, line_txt) in hits.iter().take(limit.saturating_sub(shown)) {
                        let s = if compact && line_txt.len() > 160 {
                            format!("{}...", &line_txt[..157])
                        } else {
                            line_txt.clone()
                        };
                        out.push_str(&format!("  sections/{rel_name}:{line_no}: {s}\n"));
                        shown += 1;
                    }
                }
                if total_md_hits > shown {
                    out.push_str(&format!(
                        "  ... +{} more section matches omitted (refine pattern or use `chipdoc section`).\n",
                        total_md_hits - shown
                    ));
                }
                out.push('\n');
            }
        }
    }

    if out.is_empty() {
        out.push_str(&format!("No matches found for '{pattern}'.\n"));
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_hw_hex_normalizes_c_and_vendor_formats() {
        assert_eq!(parse_hw_hex("0x41C00004"), Some(0x41C0_0004));
        assert_eq!(parse_hw_hex("41C00004h"), Some(0x41C0_0004));
        assert_eq!(parse_hw_hex("0x0400"), Some(0x400));
        assert_eq!(parse_hw_hex("400h"), Some(0x400));
        assert_eq!(parse_hw_hex("FSUB_0"), None);
    }

    #[test]
    fn test_normalized_hw_query_splits_peripheral_prefixes() {
        let q1 = NormalizedHwQuery::parse("GPIO.FSUB_0");
        assert_eq!(q1.peripheral_hint.as_deref(), Some("GPIO"));
        assert_eq!(q1.symbol, "FSUB_0");
        assert!(q1.explicit_sep);

        let q2 = NormalizedHwQuery::parse("GPIO_FSUB_0");
        assert_eq!(q2.peripheral_hint.as_deref(), Some("GPIO"));
        assert_eq!(q2.symbol, "FSUB_0");
        assert!(!q2.explicit_sep);

        let q3 = NormalizedHwQuery::parse("0x400");
        assert_eq!(q3.hex_value, Some(0x400));
    }

    #[test]
    fn test_hw_template_vs_concrete_instance_matching() {
        assert_eq!(hw_tokens_compatible("GPIOx_MODER", "GPIOA_MODER"), Some(3));
        assert_eq!(hw_tokens_compatible("GPIOx_MODER", "GPIO_MODER"), Some(3));
        assert_eq!(hw_tokens_compatible("USART_CR1", "USART1_CR1"), Some(3));
        assert_eq!(hw_tokens_compatible("DMA_CCRx", "DMA1_CCR1"), Some(3));
        assert_eq!(hw_tokens_compatible("TIM1", "TIM14"), None);
        assert_eq!(hw_tokens_compatible("TIM1_CR1", "TIM14_CR1"), None);
        assert_eq!(hw_tokens_compatible("CCR1", "CCR2"), None);
    }

    #[test]
    fn test_bounded_pin_and_underscore_bitfield_queries() {
        assert!(contains_hw_token_bounded("PA1", "PA1"));
        assert!(contains_hw_token_bounded("PA1_TX", "PA1"));
        assert!(!contains_hw_token_bounded("PA10", "PA1"));
        assert!(!contains_hw_token_bounded(
            "[Table 4-1] PA10 | TIM1_CH3",
            "PA1"
        ));

        let tmp = std::env::temp_dir().join(format!("chipdoc_query_test_{}", std::process::id()));
        let idx_dir = tmp.join("index");
        let _ = fs::create_dir_all(&idx_dir);

        let regs_tsv = "peripheral\tregister\toffset\treset\tbits\tfield\taccess\tfield_reset\tdescription\tlocation\tpage\n\
SYSCTL\tSWDCFG\t0x1040\t0x0\t1-0\tSWDP_MODE\tR/W\t0h\tSWD port mode\tsections/02-sysctl.md:40\t223\n\
FLASH\tFLASH_CR\t0x0014\t0xC0000000\t27\tOBL_LAUNCH\tR/W\t0\tOption byte launch\tsections/03-flash.md:80\t95\n\
FLASH\tFLASH_CR\t0x0014\t0xC0000000\t31\tLOCK\tR/W\t1\tFLASH_CR lock\tsections/03-flash.md:92\t96\n";
        fs::write(idx_dir.join("registers.tsv"), regs_tsv).expect("write registers.tsv");

        let xref_tsv = "symbol\tkind\tperipheral\tsummary\tlocation\tpage\n\
PA10\ttable_row\tIOMUX\t[Table 12] PA10 | USART1_RX\tsections/04-pin.md:20\t25\n\
PA1\ttable_row\tIOMUX\t[Table 12] PA1 | TIM2_CH2\tsections/04-pin.md:11\t25\n";
        fs::write(idx_dir.join("xref.tsv"), xref_tsv).expect("write xref.tsv");

        let bundles = vec![tmp.clone()];
        let out_swdp =
            query_registers_formatted(&bundles, "SWDP_MODE", 10, false).expect("query SWDP_MODE");
        assert!(out_swdp.contains("SYSCTL.SWDCFG"));
        assert!(out_swdp.contains("SWDP_MODE"));

        let out_obl =
            query_registers_formatted(&bundles, "OBL_LAUNCH", 10, false).expect("query OBL_LAUNCH");
        assert!(out_obl.contains("FLASH.FLASH_CR"));
        assert!(out_obl.contains("p. 95-96"));
        assert!(out_obl.contains("OBL_LAUNCH"));
        assert!(out_obl.contains("LOCK"));

        let out_pa1 = query_xref_formatted(&bundles, "PA1", 10).expect("query xref PA1");
        assert!(out_pa1.contains("PA1"));
        assert!(!out_pa1.contains("PA10"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
