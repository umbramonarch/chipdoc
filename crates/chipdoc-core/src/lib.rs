pub mod cleaner;
pub mod emitter;
pub mod error;
pub mod error_tracking;
pub mod features;
pub mod figures;
pub mod logging;
pub mod model;
pub mod pdf_loader;
pub mod profile;
pub mod query;
pub mod registers;
pub mod sanity;
pub mod stitcher;
pub mod tables;
pub mod telemetry;
pub mod xref;

use crate::cleaner::{assemble_text_lines, clean_pages_with_profile};
use crate::emitter::{
    build_section_files_with_profile, ensure_claudeignore_entry, write_agent_bundle,
};
use crate::error::Result;
use crate::error_tracking::ErrorTracker;
use crate::features::{FeatureFlag, FeatureFlags};
use crate::figures::{detect_page_figures_with_options, FigureDetectStats};
use crate::logging::global_logger;
use crate::model::{
    ConversionBundle, ConvertConfig, DocMetadata, ExtractedTable, FigureRegion, PageBlock,
    RawPageData, TocEntry,
};
use crate::pdf_loader::{
    bind_pdfium, compute_pdf_fingerprint, load_pdf_document, load_pdf_document_with_fingerprint,
    render_detected_figures,
};
use crate::profile::{
    discover_profile_for_document, evaluate_calibration, infer_vendor_signature, load_raw_ir,
    save_calibration_probe, save_profile_to_bundle_and_workspace, save_raw_ir, CachedRawIr,
    CalibrationStatus, DocProfile,
};
use crate::query::load_bundle_status;
use crate::registers::{
    infer_peripheral_from_registers_heading, infer_peripheral_name,
    suppress_visual_register_bitboxes_with_profile,
};
use crate::sanity::{compute_sanity_report, SanityInputs};
use crate::stitcher::{
    assemble_page_blocks_with_profile, compute_section_shards_with_profile,
    promote_cross_page_register_headings, stitch_multipage_tables_with_profile,
};
use crate::tables::extract_page_tables_with_profile;
use crate::telemetry::{MetricsRegistry, PipelineStage, TraceContext, TraceSpan};
use rayon::prelude::*;
use std::path::Path;
use std::time::Instant;

/// Summary returned by `inspect_pdf`.
#[derive(Debug, Clone)]
pub struct PdfInspection {
    pub metadata: DocMetadata,
    pub toc: Vec<TocEntry>,
    pub total_spans: usize,
    pub total_grid_segments: usize,
    pub total_graphics: usize,
    pub total_images: usize,
}

/// Inspects a PDF file and returns its metadata, bookmark tree, and object statistics.
pub fn inspect_pdf(
    input_pdf: &Path,
    page_filter: Option<&[usize]>,
    pdfium_lib_dir: Option<&Path>,
) -> Result<PdfInspection> {
    let flags = FeatureFlags::from_env_and_overrides(None);
    let telemetry_on = flags.is_enabled(FeatureFlag::StructuredTelemetry);
    let trace_ctx = TraceContext::from_env();
    let root_span = TraceSpan::start_with_context("inspect_pdf", trace_ctx.clone());
    let mut metrics = MetricsRegistry::new();
    let mut tracker = ErrorTracker::from_env();
    tracker.set_trace_id(&trace_ctx.trace_id);
    tracker.set_source_file(input_pdf.display().to_string());
    tracker.set_stage(PipelineStage::PdfLoad.as_str());

    let load_span = root_span.start_stage(PipelineStage::PdfLoad);
    let pdfium = bind_pdfium(pdfium_lib_dir).inspect_err(|e| {
        tracker.capture_error(e);
        let _ = tracker.flush_if_configured();
    })?;
    let (_doc, metadata, toc, raw_pages) = load_pdf_document(&pdfium, input_pdf, page_filter)
        .inspect_err(|e| {
            tracker.capture_error(e);
            let _ = tracker.flush_if_configured();
        })?;
    if telemetry_on {
        metrics.record_span(&load_span.finish());
    }

    let total_spans = raw_pages.iter().map(|p| p.spans.len()).sum();
    let total_grid_segments = raw_pages.iter().map(|p| p.grid_segments.len()).sum();
    let total_graphics = raw_pages.iter().map(|p| p.graphic_bboxes.len()).sum();
    let total_images = raw_pages.iter().map(|p| p.image_bboxes.len()).sum();

    if telemetry_on {
        metrics.set_gauge("chipdoc_total_pages", metadata.total_pages as f64);
        metrics.set_gauge("chipdoc_converted_pages", metadata.converted_pages as f64);
        metrics.record_span(&root_span.finish());
        let _ = metrics.export_if_configured();
    }

    Ok(PdfInspection {
        metadata,
        toc,
        total_spans,
        total_grid_segments,
        total_graphics,
        total_images,
    })
}

fn try_load_cached_bundle(
    config: &ConvertConfig,
    start_ts: Instant,
) -> (Option<ConversionBundle>, Option<(String, u64)>) {
    if config.force || config.page_filter.is_some() {
        return (None, None);
    }
    let Some(stem) = config.input_pdf.file_stem().and_then(|s| s.to_str()) else {
        return (None, None);
    };
    let candidate_dir = config.output_root.join(stem);
    let index_md_path = candidate_dir.join("INDEX.md");
    let index_dir = candidate_dir.join("index");
    let xref_tsv_path = index_dir.join("xref.tsv");
    let pages_tsv_path = index_dir.join("pages.tsv");
    let aliases_tsv_path = index_dir.join("aliases.tsv");
    if !index_md_path.exists()
        || !xref_tsv_path.exists()
        || !pages_tsv_path.exists()
        || !aliases_tsv_path.exists()
    {
        return (None, None);
    }
    let Ok((hash, file_len)) = compute_pdf_fingerprint(&config.input_pdf) else {
        return (None, None);
    };
    let fp = Some((hash.clone(), file_len));
    let Some(mut status) = load_bundle_status(&candidate_dir) else {
        return (None, fp);
    };
    if status.metadata.source_hash.is_empty() || status.metadata.source_hash != hash {
        return (None, fp);
    }
    if config.update_claudeignore {
        let _ = ensure_claudeignore_entry(&config.output_root);
    }
    status.sanity.cache_hit = true;
    status.sanity.elapsed_ms = start_ts.elapsed().as_millis();
    let single_md_path = config
        .single_file
        .then(|| candidate_dir.join(format!("{stem}.md")))
        .filter(|p| p.exists());
    (
        Some(ConversionBundle {
            bundle_dir: candidate_dir,
            index_md_path,
            single_md_path,
            metadata: status.metadata,
            sanity: status.sanity,
        }),
        fp,
    )
}

type PageExtractionOutput = (
    Vec<ExtractedTable>,
    Vec<FigureRegion>,
    usize,
    FigureDetectStats,
);

fn extract_single_page(
    page: &mut RawPageData,
    flags: &FeatureFlags,
    profile: &DocProfile,
) -> PageExtractionOutput {
    let tables = extract_page_tables_with_profile(page, profile);
    let lines_after_tables = assemble_text_lines(&page.spans, 2.5);
    let bitboxes_removed = if flags.is_enabled(FeatureFlag::VisualBitboxDedup) {
        suppress_visual_register_bitboxes_with_profile(
            &mut page.spans,
            &lines_after_tables,
            &tables,
            &profile.registers,
        )
    } else {
        0
    };
    let (figures, fig_stats) = detect_page_figures_with_options(
        page,
        &tables,
        flags.is_enabled(FeatureFlag::DiagramLabelSuppression),
    );
    (tables, figures, bitboxes_removed, fig_stats)
}

fn extract_all_pages(
    raw_pages: &mut [RawPageData],
    flags: &FeatureFlags,
    profile: &DocProfile,
) -> Vec<PageExtractionOutput> {
    if flags.is_enabled(FeatureFlag::ParallelPageExtraction) {
        raw_pages
            .par_iter_mut()
            .map(|page| extract_single_page(page, flags, profile))
            .collect()
    } else {
        raw_pages
            .iter_mut()
            .map(|page| extract_single_page(page, flags, profile))
            .collect()
    }
}

fn assemble_all_page_blocks(
    raw_pages: &[RawPageData],
    per_page_extracted: Vec<PageExtractionOutput>,
    toc: &[TocEntry],
    profile: &DocProfile,
) -> (Vec<PageBlock>, Vec<FigureRegion>, usize, usize, usize) {
    let mut all_blocks: Vec<PageBlock> = Vec::new();
    let mut all_figures = Vec::new();
    let mut visual_bitboxes_deduplicated = 0usize;
    let mut figures_detected = 0usize;
    let mut figure_text_spans_suppressed = 0usize;
    let mut current_peripheral = String::from("SYS");

    for (page, (tables, figures, bitboxes, fig_stats)) in raw_pages.iter().zip(per_page_extracted) {
        visual_bitboxes_deduplicated += bitboxes;
        figures_detected += fig_stats.figures_detected;
        figure_text_spans_suppressed += fig_stats.spans_suppressed;
        all_figures.extend(figures.clone());

        for entry in toc.iter().filter(|e| e.start_page == page.page_number) {
            if entry.level <= 1 {
                let inferred = infer_peripheral_name(&entry.title);
                if inferred != "SYS" {
                    current_peripheral = inferred;
                }
            } else if entry.level == 2 {
                if let Some(inferred) = infer_peripheral_from_registers_heading(&entry.title) {
                    current_peripheral = inferred;
                }
            }
        }

        let page_blocks = assemble_page_blocks_with_profile(
            page,
            tables,
            figures,
            &mut current_peripheral,
            profile,
        );
        all_blocks.extend(page_blocks);
    }

    (
        all_blocks,
        all_figures,
        visual_bitboxes_deduplicated,
        figures_detected,
        figure_text_spans_suppressed,
    )
}

fn has_custom_extraction_rules(profile: &DocProfile) -> bool {
    profile.layout != crate::profile::LayoutProfile::default()
        || profile.registers != crate::profile::RegisterProfile::default()
        || profile.sharding != crate::profile::ShardingProfile::default()
}

fn locate_source_pdf(bundle_dir: &Path, file_name: &str) -> Option<std::path::PathBuf> {
    if file_name.is_empty() {
        return None;
    }
    let output_root = bundle_dir.parent().unwrap_or_else(|| Path::new("."));
    let workspace_root = output_root.parent().unwrap_or(output_root);
    let candidates = [
        output_root.join(file_name),
        workspace_root.join(file_name),
        workspace_root.join("samples").join(file_name),
        std::path::PathBuf::from("samples").join(file_name),
        std::path::PathBuf::from(file_name),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

/// Executes the full `chipdoc` conversion pipeline on a PDF and writes an Agent Documentation Bundle.
/// When `!config.force` and `config.page_filter.is_none()`, returns an existing up-to-date bundle
/// in <2ms if the source PDF fingerprint matches `meta.json`.
pub fn convert_pdf(config: &ConvertConfig) -> Result<ConversionBundle> {
    let start_ts = Instant::now();
    let flags = FeatureFlags::from_env_and_overrides(config.feature_overrides.as_deref());
    let telemetry_on = flags.is_enabled(FeatureFlag::StructuredTelemetry);
    let trace_ctx = TraceContext::from_env();
    let root_span = TraceSpan::start_with_context("convert_pdf", trace_ctx.clone());
    let mut metrics = MetricsRegistry::new();
    let mut tracker = ErrorTracker::from_env();
    tracker.set_trace_id(&trace_ctx.trace_id);
    tracker.set_source_file(config.input_pdf.display().to_string());

    let (cached_bundle, precomputed_fp) = try_load_cached_bundle(config, start_ts);
    if let Some(cached) = cached_bundle {
        log::debug!(
            target: "chipdoc::convert",
            "Cache hit for {} ({}ms)",
            config.input_pdf.display(),
            cached.sanity.elapsed_ms
        );
        if telemetry_on {
            metrics.inc_counter("chipdoc_cache_hits_total", 1);
            metrics.record_span(&root_span.finish());
            let _ = metrics.export_if_configured();
        }
        return Ok(cached);
    }

    tracker.set_stage(PipelineStage::PdfLoad.as_str());
    if flags.is_enabled(FeatureFlag::ErrorBreadcrumbs) {
        tracker.add_breadcrumb(
            "pdf_load",
            format!("Binding PDFium and loading {}", config.input_pdf.display()),
            "info",
        );
    }
    let load_span = root_span.start_stage(PipelineStage::PdfLoad);
    let pdfium = bind_pdfium(config.pdfium_lib_dir.as_deref()).inspect_err(|e| {
        tracker.capture_error(e);
        let _ = tracker.flush_if_configured();
    })?;

    // 1. Load PDF metadata, outline tree, and raw page primitives
    let (doc, metadata, toc, mut raw_pages) = load_pdf_document_with_fingerprint(
        &pdfium,
        &config.input_pdf,
        config.page_filter.as_deref(),
        precomputed_fp,
    )
    .inspect_err(|e| {
        tracker.capture_error(e);
        let _ = tracker.flush_if_configured();
    })?;
    if telemetry_on {
        metrics.record_span(&load_span.finish());
    }
    log::debug!(
        target: "chipdoc::convert",
        "Loaded {} ({} pages, {} TOC entries)",
        metadata.doc_stem,
        raw_pages.len(),
        toc.len()
    );

    let vendor_sig = infer_vendor_signature(&metadata, &raw_pages);
    let (mut profile, profile_source) =
        discover_profile_for_document(&config.output_root, &metadata.doc_stem, &vendor_sig);
    if flags.is_enabled(FeatureFlag::StrictTableGrid) {
        profile.layout.strict_table_grid = true;
    }
    let uncleaned_ir = CachedRawIr {
        metadata: metadata.clone(),
        toc: toc.clone(),
        raw_pages: raw_pages.clone(),
    };

    // 2. Clean running headers/footers, boilerplate, and normalize Unicode/subscripts
    tracker.set_stage(PipelineStage::CleanPages.as_str());
    let clean_span = root_span.start_stage(PipelineStage::CleanPages);
    let clean_stats = clean_pages_with_profile(&mut raw_pages, &profile.layout);
    if telemetry_on {
        metrics.record_span(&clean_span.finish());
    }

    // 3. Process each page (parallel via Rayon when enabled)
    tracker.set_stage(PipelineStage::ExtractTables.as_str());
    let extract_span = root_span.start_stage(PipelineStage::ExtractTables);
    let dedup_span = root_span.start_stage(PipelineStage::DedupBitboxes);
    let detect_fig_span = root_span.start_stage(PipelineStage::DetectFigures);
    let per_page_extracted = extract_all_pages(&mut raw_pages, &flags, &profile);
    if telemetry_on {
        metrics.record_span(&detect_fig_span.finish());
        metrics.record_span(&dedup_span.finish());
        metrics.record_span(&extract_span.finish());
    }

    // 4. Assemble ordered page blocks and collect figure regions for rendering
    let (
        mut all_blocks,
        all_figures,
        visual_bitboxes_deduplicated,
        figures_detected,
        figure_text_spans_suppressed,
    ) = assemble_all_page_blocks(&raw_pages, per_page_extracted, &toc, &profile);

    // 5. Promote cross-page register headings and stitch multi-page `(continued)` tables
    promote_cross_page_register_headings(&mut all_blocks);
    tracker.set_stage(PipelineStage::StitchTables.as_str());
    let stitch_span = root_span.start_stage(PipelineStage::StitchTables);
    let multi_page_tables_stitched = if flags.is_enabled(FeatureFlag::MultipageTableStitching) {
        stitch_multipage_tables_with_profile(&mut all_blocks, &profile)
    } else {
        0
    };
    if telemetry_on {
        metrics.record_span(&stitch_span.finish());
    }

    // 6. Compute bookmark-driven section shards and build section Markdown + TSV indexes
    tracker.set_stage(PipelineStage::BuildSections.as_str());
    let build_span = root_span.start_stage(PipelineStage::BuildSections);
    let shards = compute_section_shards_with_profile(&toc, metadata.total_pages, &profile.sharding);
    let mut indexes = build_section_files_with_profile(&shards, &all_blocks, &metadata, &profile);
    if !flags.is_enabled(FeatureFlag::HardwareXrefGraph) {
        indexes.xrefs.clear();
    }
    if telemetry_on {
        metrics.record_span(&build_span.finish());
    }

    // 7. Render cropped PNGs for detected figures
    tracker.set_stage(PipelineStage::RenderFigures.as_str());
    let render_span = root_span.start_stage(PipelineStage::RenderFigures);
    let figures_rendered = render_detected_figures(&doc, config, &metadata.doc_stem, &all_figures)
        .inspect_err(|e| {
            tracker.capture_error(e);
            let _ = tracker.flush_if_configured();
        })?;
    if telemetry_on {
        metrics.record_span(&render_span.finish());
    }

    let elapsed_ms = start_ts.elapsed().as_millis();
    let mut sanity = compute_sanity_report(
        &indexes,
        SanityInputs {
            elapsed_ms,
            total_pages: metadata.total_pages,
            converted_pages: metadata.converted_pages,
            multi_page_tables_stitched,
            visual_bitboxes_deduplicated,
            figures_detected,
            figures_rendered,
            figure_text_spans_suppressed,
            header_footer_spans_stripped: clean_stats.header_footer_spans_stripped,
        },
    );

    let candidate_bundle_dir = config.output_root.join(&metadata.doc_stem);
    let (cal_status, cal_reasons, probe) = evaluate_calibration(
        &metadata,
        &toc,
        &uncleaned_ir.raw_pages,
        &indexes,
        profile_source.as_deref(),
        &candidate_bundle_dir,
    );
    if cal_status == CalibrationStatus::NeedsCalibration {
        sanity.sanity_score = sanity.sanity_score.saturating_sub(10);
        for reason in &cal_reasons {
            sanity
                .warnings
                .push(format!("Calibration needed: {reason}"));
        }
    }
    sanity.calibration_status = cal_status;
    sanity.vendor_signature = probe.vendor_signature.clone();
    sanity.profile_source = profile_source;
    sanity.calibration_reasons = cal_reasons;

    // 8. Emit bundle files to disk
    tracker.set_stage(PipelineStage::EmitBundle.as_str());
    let emit_span = root_span.start_stage(PipelineStage::EmitBundle);
    let bundle =
        write_agent_bundle(config, &metadata, &toc, &indexes, &sanity).inspect_err(|e| {
            tracker.capture_error(e);
            let _ = tracker.flush_if_configured();
        })?;
    let _ = save_calibration_probe(&bundle.bundle_dir, &probe);
    let _ = save_raw_ir(&bundle.bundle_dir, &uncleaned_ir);
    if telemetry_on {
        metrics.record_span(&emit_span.finish());
        metrics.inc_counter(
            "chipdoc_pages_converted_total",
            sanity.converted_pages as u64,
        );
        metrics.inc_counter(
            "chipdoc_tables_extracted_total",
            sanity.tables_extracted as u64,
        );
        metrics.inc_counter(
            "chipdoc_registers_indexed_total",
            sanity.registers_indexed as u64,
        );
        metrics.set_gauge("chipdoc_sanity_score", f64::from(sanity.sanity_score));
        metrics.record_span(&root_span.finish());
        let _ = metrics.export_if_configured();
    }

    let msg = format!(
        "Converted {} ({} pages, sanity={}/100) in {}ms",
        metadata.doc_stem, sanity.converted_pages, sanity.sanity_score, sanity.elapsed_ms
    );
    log::info!(target: "chipdoc::convert", "{msg}");
    global_logger().info("chipdoc::convert", &msg);

    Ok(bundle)
}

/// Re-runs Stages 2-8 on a bundle in `<150ms` using `raw_ir.json` (skipping PDFium completely),
/// persists `profile.json` and `.chipdoc/profiles/<vendor_sig>.json`, and marks the bundle as
/// `agent_calibrated`.
pub fn calibrate_bundle(
    bundle_dir: &Path,
    profile: DocProfile,
    accept_defaults: bool,
) -> Result<ConversionBundle> {
    calibrate_bundle_with_features(bundle_dir, profile, accept_defaults, None)
}

fn calibrate_bundle_without_raw_ir(
    bundle_dir: &Path,
    profile: &DocProfile,
    accept_defaults: bool,
    feature_overrides: Option<&str>,
    start_ts: Instant,
) -> Result<ConversionBundle> {
    let Some(mut status) = load_bundle_status(bundle_dir) else {
        return Err(crate::error::ChipdocError::BundleNotFound(
            bundle_dir.to_path_buf(),
        ));
    };
    let vendor_sig = profile
        .vendor_signature
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if status.sanity.vendor_signature.is_empty() {
                "generic_pdf".to_string()
            } else {
                status.sanity.vendor_signature.clone()
            }
        });
    save_profile_to_bundle_and_workspace(bundle_dir, profile, &vendor_sig)?;

    if !accept_defaults && has_custom_extraction_rules(profile) {
        if let Some(pdf_path) = locate_source_pdf(bundle_dir, &status.metadata.file_name) {
            let output_root = bundle_dir
                .parent()
                .unwrap_or_else(|| Path::new("output"))
                .to_path_buf();
            let mut cfg = ConvertConfig::new(pdf_path, output_root);
            cfg.force = true;
            cfg.render_figures = false;
            cfg.update_claudeignore = false;
            cfg.feature_overrides = feature_overrides.map(ToString::to_string);
            if let Ok(rebuilt) = convert_pdf(&cfg) {
                return Ok(rebuilt);
            }
        }
    }

    status.sanity.calibration_status = CalibrationStatus::AgentCalibrated;
    status.sanity.vendor_signature = vendor_sig;
    status.sanity.profile_source = Some(if accept_defaults {
        "agent:accepted_defaults".to_string()
    } else {
        "agent:profile.json".to_string()
    });
    status.sanity.calibration_reasons.clear();
    status.sanity.elapsed_ms = start_ts.elapsed().as_millis();

    let merged = crate::profile::merged_aliases(profile);
    let mut aliases_tsv = String::from("alias\ttargets\n");
    for (alias, targets) in &merged {
        aliases_tsv.push_str(&format!("{alias}\t{}\n", targets.join(",")));
    }
    let _ = std::fs::write(bundle_dir.join("index").join("aliases.tsv"), aliases_tsv);

    let meta_json = serde_json::to_string_pretty(&serde_json::json!({
        "metadata": &status.metadata,
        "sanity": &status.sanity,
    }))?;
    std::fs::write(bundle_dir.join("meta.json"), meta_json.as_bytes()).map_err(|source| {
        crate::error::ChipdocError::Io {
            path: bundle_dir.join("meta.json"),
            source,
        }
    })?;
    if let Some(mut probe) = crate::profile::load_calibration_probe(bundle_dir) {
        probe.status = CalibrationStatus::AgentCalibrated;
        probe.reasons.clear();
        let _ = save_calibration_probe(bundle_dir, &probe);
    }
    Ok(ConversionBundle {
        bundle_dir: bundle_dir.to_path_buf(),
        index_md_path: bundle_dir.join("INDEX.md"),
        single_md_path: None,
        metadata: status.metadata,
        sanity: status.sanity,
    })
}

/// Re-runs Stages 2-8 on a bundle with explicit runtime feature flag overrides.
pub fn calibrate_bundle_with_features(
    bundle_dir: &Path,
    mut profile: DocProfile,
    accept_defaults: bool,
    feature_overrides: Option<&str>,
) -> Result<ConversionBundle> {
    let start_ts = Instant::now();
    let flags = FeatureFlags::from_env_and_overrides(feature_overrides);
    let telemetry_on = flags.is_enabled(FeatureFlag::StructuredTelemetry);
    let trace_ctx = TraceContext::from_env();
    let root_span = TraceSpan::start_with_context("calibrate_bundle", trace_ctx.clone());
    let mut metrics = MetricsRegistry::new();
    let mut tracker = ErrorTracker::from_env();
    tracker.set_trace_id(&trace_ctx.trace_id);
    tracker.set_source_file(bundle_dir.display().to_string());
    if flags.is_enabled(FeatureFlag::StrictTableGrid) {
        profile.layout.strict_table_grid = true;
    }

    let ir_path = bundle_dir.join("raw_ir.json");
    if !ir_path.exists() {
        let res = calibrate_bundle_without_raw_ir(
            bundle_dir,
            &profile,
            accept_defaults,
            feature_overrides,
            start_ts,
        )
        .inspect_err(|e| {
            tracker.capture_error(e);
            let _ = tracker.flush_if_configured();
        })?;
        if telemetry_on {
            metrics.set_gauge("chipdoc_sanity_score", res.sanity.sanity_score as f64);
            metrics.record_span(&root_span.finish());
            let _ = metrics.export_if_configured();
        }
        return Ok(res);
    }

    let CachedRawIr {
        metadata,
        toc,
        mut raw_pages,
    } = load_raw_ir(bundle_dir).inspect_err(|e| {
        tracker.capture_error(e);
        let _ = tracker.flush_if_configured();
    })?;
    let vendor_sig = profile
        .vendor_signature
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| infer_vendor_signature(&metadata, &raw_pages));

    tracker.set_stage(PipelineStage::CleanPages.as_str());
    let clean_span = root_span.start_stage(PipelineStage::CleanPages);
    let clean_stats = clean_pages_with_profile(&mut raw_pages, &profile.layout);
    if telemetry_on {
        metrics.record_span(&clean_span.finish());
    }

    tracker.set_stage(PipelineStage::ExtractTables.as_str());
    let extract_span = root_span.start_stage(PipelineStage::ExtractTables);
    let per_page_extracted = extract_all_pages(&mut raw_pages, &flags, &profile);
    if telemetry_on {
        metrics.record_span(&extract_span.finish());
    }
    let (
        mut all_blocks,
        _all_figures,
        visual_bitboxes_deduplicated,
        figures_detected,
        figure_text_spans_suppressed,
    ) = assemble_all_page_blocks(&raw_pages, per_page_extracted, &toc, &profile);

    promote_cross_page_register_headings(&mut all_blocks);
    let multi_page_tables_stitched = if flags.is_enabled(FeatureFlag::MultipageTableStitching) {
        stitch_multipage_tables_with_profile(&mut all_blocks, &profile)
    } else {
        0
    };
    let shards = compute_section_shards_with_profile(&toc, metadata.total_pages, &profile.sharding);
    let mut indexes = build_section_files_with_profile(&shards, &all_blocks, &metadata, &profile);
    if !flags.is_enabled(FeatureFlag::HardwareXrefGraph) {
        indexes.xrefs.clear();
    }

    let elapsed_ms = start_ts.elapsed().as_millis();
    let mut sanity = compute_sanity_report(
        &indexes,
        SanityInputs {
            elapsed_ms,
            total_pages: metadata.total_pages,
            converted_pages: metadata.converted_pages,
            multi_page_tables_stitched,
            visual_bitboxes_deduplicated,
            figures_detected,
            figures_rendered: 0,
            figure_text_spans_suppressed,
            header_footer_spans_stripped: clean_stats.header_footer_spans_stripped,
        },
    );
    sanity.calibration_status = CalibrationStatus::AgentCalibrated;
    sanity.vendor_signature = vendor_sig.clone();
    sanity.profile_source = Some(if accept_defaults {
        "agent:accepted_defaults".to_string()
    } else {
        "agent:profile.json".to_string()
    });
    sanity.calibration_reasons.clear();

    let output_root = bundle_dir
        .parent()
        .unwrap_or_else(|| Path::new("output"))
        .to_path_buf();
    let mut cfg = ConvertConfig::new(output_root.join(&metadata.file_name), output_root);
    cfg.render_figures = false;
    cfg.update_claudeignore = false;

    tracker.set_stage(PipelineStage::EmitBundle.as_str());
    let emit_span = root_span.start_stage(PipelineStage::EmitBundle);
    let bundle = write_agent_bundle(&cfg, &metadata, &toc, &indexes, &sanity).inspect_err(|e| {
        tracker.capture_error(e);
        let _ = tracker.flush_if_configured();
    })?;
    save_profile_to_bundle_and_workspace(bundle_dir, &profile, &vendor_sig).inspect_err(|e| {
        tracker.capture_error(e);
        let _ = tracker.flush_if_configured();
    })?;
    if let Some(mut probe) = crate::profile::load_calibration_probe(bundle_dir) {
        probe.status = CalibrationStatus::AgentCalibrated;
        probe.reasons.clear();
        let _ = save_calibration_probe(bundle_dir, &probe);
    }
    if telemetry_on {
        metrics.record_span(&emit_span.finish());
        metrics.set_gauge("chipdoc_sanity_score", sanity.sanity_score as f64);
        metrics.record_span(&root_span.finish());
        let _ = metrics.export_if_configured();
    }
    log::info!(
        target: "chipdoc::calibrate",
        "Calibrated {} (vendor={}, registers={}, sanity={}/100) in {}ms",
        metadata.doc_stem,
        vendor_sig,
        sanity.registers_indexed,
        sanity.sanity_score,
        sanity.elapsed_ms
    );

    Ok(bundle)
}
