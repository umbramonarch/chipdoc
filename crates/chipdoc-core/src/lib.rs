pub mod cleaner;
pub mod emitter;
pub mod error;
pub mod error_tracking;
pub mod features;
pub mod figures;
pub mod logging;
pub mod model;
pub mod pdf_loader;
pub mod query;
pub mod registers;
pub mod sanity;
pub mod stitcher;
pub mod tables;
pub mod telemetry;
pub mod xref;

use crate::cleaner::{assemble_text_lines, clean_pages};
use crate::emitter::{build_section_files, ensure_claudeignore_entry, write_agent_bundle};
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
    bind_pdfium, compute_pdf_fingerprint, load_pdf_document, render_detected_figures,
};
use crate::query::load_bundle_status;
use crate::registers::{
    infer_peripheral_from_registers_heading, infer_peripheral_name,
    suppress_visual_register_bitboxes,
};
use crate::sanity::{compute_sanity_report, SanityInputs};
use crate::stitcher::{assemble_page_blocks, compute_section_shards, stitch_multipage_tables};
use crate::tables::extract_page_tables;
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
    let pdfium = bind_pdfium(pdfium_lib_dir)?;
    let (_doc, metadata, toc, raw_pages) = load_pdf_document(&pdfium, input_pdf, page_filter)?;

    let total_spans = raw_pages.iter().map(|p| p.spans.len()).sum();
    let total_grid_segments = raw_pages.iter().map(|p| p.grid_segments.len()).sum();
    let total_graphics = raw_pages.iter().map(|p| p.graphic_bboxes.len()).sum();
    let total_images = raw_pages.iter().map(|p| p.image_bboxes.len()).sum();

    Ok(PdfInspection {
        metadata,
        toc,
        total_spans,
        total_grid_segments,
        total_graphics,
        total_images,
    })
}

fn try_load_cached_bundle(config: &ConvertConfig, start_ts: Instant) -> Option<ConversionBundle> {
    if config.force || config.page_filter.is_some() {
        return None;
    }
    let stem = config.input_pdf.file_stem()?.to_str()?;
    let candidate_dir = config.output_root.join(stem);
    let index_md_path = candidate_dir.join("INDEX.md");
    let xref_tsv_path = candidate_dir.join("index").join("xref.tsv");
    if !index_md_path.exists() || !xref_tsv_path.exists() {
        return None;
    }
    let (hash, _) = compute_pdf_fingerprint(&config.input_pdf).ok()?;
    let mut status = load_bundle_status(&candidate_dir)?;
    if status.metadata.source_hash.is_empty() || status.metadata.source_hash != hash {
        return None;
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
    Some(ConversionBundle {
        bundle_dir: candidate_dir,
        index_md_path,
        single_md_path,
        metadata: status.metadata,
        sanity: status.sanity,
    })
}

type PageExtractionOutput = (
    Vec<ExtractedTable>,
    Vec<FigureRegion>,
    usize,
    FigureDetectStats,
);

fn extract_single_page(page: &mut RawPageData, flags: &FeatureFlags) -> PageExtractionOutput {
    let tables = extract_page_tables(page);
    let lines_after_tables = assemble_text_lines(&page.spans, 2.5);
    let bitboxes_removed = if flags.is_enabled(FeatureFlag::VisualBitboxDedup) {
        suppress_visual_register_bitboxes(&mut page.spans, &lines_after_tables, &tables)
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
) -> Vec<PageExtractionOutput> {
    if flags.is_enabled(FeatureFlag::ParallelPageExtraction) {
        raw_pages
            .par_iter_mut()
            .map(|page| extract_single_page(page, flags))
            .collect()
    } else {
        raw_pages
            .iter_mut()
            .map(|page| extract_single_page(page, flags))
            .collect()
    }
}

/// Executes the full `chipdoc` conversion pipeline on a PDF and writes an Agent Documentation Bundle.
/// When `!config.force` and `config.page_filter.is_none()`, returns an existing up-to-date bundle
/// in <2ms if the source PDF fingerprint matches `meta.json`.
pub fn convert_pdf(config: &ConvertConfig) -> Result<ConversionBundle> {
    let start_ts = Instant::now();
    let flags = FeatureFlags::from_env_and_overrides(config.feature_overrides.as_deref());
    let trace_ctx = TraceContext::from_env();
    let root_span = TraceSpan::start_with_context("convert_pdf", trace_ctx.clone());
    let mut metrics = MetricsRegistry::new();
    let mut tracker = ErrorTracker::from_env();
    tracker.set_trace_id(&trace_ctx.trace_id);
    tracker.set_source_file(config.input_pdf.display().to_string());

    if let Some(cached) = try_load_cached_bundle(config, start_ts) {
        metrics.inc_counter("chipdoc_cache_hits_total", 1);
        metrics.record_span(&root_span.finish());
        let _ = metrics.export_if_configured();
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
    let (doc, metadata, toc, mut raw_pages) =
        load_pdf_document(&pdfium, &config.input_pdf, config.page_filter.as_deref()).inspect_err(
            |e| {
                tracker.capture_error(e);
                let _ = tracker.flush_if_configured();
            },
        )?;
    metrics.record_span(&load_span.finish());

    // 2. Clean running headers/footers, boilerplate, and normalize Unicode/subscripts
    tracker.set_stage(PipelineStage::CleanPages.as_str());
    let clean_span = root_span.start_stage(PipelineStage::CleanPages);
    let clean_stats = clean_pages(&mut raw_pages);
    metrics.record_span(&clean_span.finish());

    // 3. Process each page (parallel via Rayon when enabled):
    //    a) Reconstruct geometric tables
    //    b) Deduplicate visual 16-/32-bit register bit-boxes
    //    c) Detect vector/raster figures and suppress scrambled diagram labels
    tracker.set_stage(PipelineStage::ExtractTables.as_str());
    let extract_span = root_span.start_stage(PipelineStage::ExtractTables);
    let per_page_extracted = extract_all_pages(&mut raw_pages, &flags);
    metrics.record_span(&extract_span.finish());

    // 4. Assemble ordered page blocks and collect figure regions for rendering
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

        let page_blocks = assemble_page_blocks(page, tables, figures, &mut current_peripheral);
        all_blocks.extend(page_blocks);
    }

    // 5. Stitch multi-page `(continued)` tables across consecutive pages
    tracker.set_stage(PipelineStage::StitchTables.as_str());
    let stitch_span = root_span.start_stage(PipelineStage::StitchTables);
    let multi_page_tables_stitched = if flags.is_enabled(FeatureFlag::MultipageTableStitching) {
        stitch_multipage_tables(&mut all_blocks)
    } else {
        0
    };
    metrics.record_span(&stitch_span.finish());

    // 6. Compute bookmark-driven section shards and build section Markdown + TSV indexes
    tracker.set_stage(PipelineStage::BuildSections.as_str());
    let build_span = root_span.start_stage(PipelineStage::BuildSections);
    let shards = compute_section_shards(&toc, metadata.total_pages);
    let mut indexes = build_section_files(&shards, &all_blocks, &metadata);
    if !flags.is_enabled(FeatureFlag::HardwareXrefGraph) {
        indexes.xrefs.clear();
    }
    metrics.record_span(&build_span.finish());

    // 7. Render cropped PNGs for detected figures
    tracker.set_stage(PipelineStage::RenderFigures.as_str());
    let render_span = root_span.start_stage(PipelineStage::RenderFigures);
    let figures_rendered = render_detected_figures(&doc, config, &metadata.doc_stem, &all_figures)
        .inspect_err(|e| {
            tracker.capture_error(e);
            let _ = tracker.flush_if_configured();
        })?;
    metrics.record_span(&render_span.finish());

    let elapsed_ms = start_ts.elapsed().as_millis();
    let sanity = compute_sanity_report(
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

    // 8. Emit bundle files to disk
    tracker.set_stage(PipelineStage::EmitBundle.as_str());
    let emit_span = root_span.start_stage(PipelineStage::EmitBundle);
    let bundle =
        write_agent_bundle(config, &metadata, &toc, &indexes, &sanity).inspect_err(|e| {
            tracker.capture_error(e);
            let _ = tracker.flush_if_configured();
        })?;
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

    global_logger().info(
        "chipdoc::convert",
        &format!(
            "Converted {} ({} pages, sanity={}/100) in {}ms",
            metadata.doc_stem, sanity.converted_pages, sanity.sanity_score, sanity.elapsed_ms
        ),
    );

    Ok(bundle)
}
