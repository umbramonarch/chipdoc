pub mod cleaner;
pub mod electrical;
pub mod errata;
pub mod golden_gen;
pub mod loader;
pub mod model;
pub mod pins;
pub mod registers;
pub mod tables;

use crate::cleaner::{clean_pages, normalize_technical_text};
use crate::electrical::extract_electrical_rows;
use crate::errata::extract_errata_items;
use crate::loader::{bind_pdfium, load_pdf_document};
use crate::model::RawPageData;
use crate::pins::extract_pins;
use crate::registers::{count_register_clues_and_bitboxes, extract_registers_from_pages};
use crate::tables::{extract_all_tables, stitch_multipage_tables};
use chipdoc_contracts::{
    ArtifactKind, DocumentKind, PdfDeviceData, SectionOutlineSpec, SourceArtifact,
};
use std::path::Path;
use thiserror::Error;

/// Typed errors returned by `chipdoc-pdf`.
#[derive(Debug, Error)]
pub enum PdfExtractError {
    /// Input PDF file does not exist.
    #[error("PDF file not found: {0}")]
    NotFound(String),
    /// PDFium runtime library could not be bound.
    #[error("failed to bind PDFium library: {0}")]
    PdfiumBind(String),
    /// PDFium failed to open or decode the document.
    #[error("PDFium error on '{path}': {message}")]
    Pdfium { path: String, message: String },
    /// Underlying IO error.
    #[error("IO error on '{path}': {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    /// Regex compilation error.
    #[error("contract error: {0}")]
    Contract(#[from] chipdoc_contracts::ContractError),
}

/// Classifies an ingested PDF document based on title, file name, and page count.
pub fn classify_document_kind(
    file_name: &str,
    title: Option<&str>,
    page_count: usize,
) -> DocumentKind {
    let combined = format!(
        "{} {}",
        file_name.to_ascii_lowercase(),
        title.unwrap_or("").to_ascii_lowercase()
    );
    if combined.contains("errata") {
        return DocumentKind::Errata;
    }
    if combined.contains("userguide")
        || combined.contains("user's guide")
        || combined.contains("launchpad")
        || combined.contains("evaluation kit")
    {
        return DocumentKind::UserGuide;
    }
    if combined.contains("trm")
        || combined.contains("reference manual")
        || combined.contains("technical reference")
    {
        return DocumentKind::Trm;
    }
    if page_count <= 120
        && (combined.contains("sensor")
            || combined.contains("bme280")
            || combined.contains("bmp280")
            || combined.contains("ina226")
            || combined.contains("monitor")
            || combined.contains("humidity")
            || combined.contains("pressure"))
    {
        return DocumentKind::SensorDatasheet;
    }
    DocumentKind::Datasheet
}

/// Extracts registers, pin-mux alternate functions, electrical rows, tables, errata, and
/// oracle density signals from a PDF file using PDFium.
pub fn extract_pdf_device(
    input_pdf: &Path,
    blake3_hex: String,
    size_bytes: u64,
    pdfium_lib_dir: Option<&Path>,
) -> Result<PdfDeviceData, PdfExtractError> {
    if !input_pdf.is_file() {
        return Err(PdfExtractError::NotFound(input_pdf.display().to_string()));
    }

    let pdfium = bind_pdfium(pdfium_lib_dir)?;
    let (file_name, title, total_pages, toc, mut raw_pages) =
        load_pdf_document(&pdfium, input_pdf)?;
    let doc_kind = classify_document_kind(&file_name, title.as_deref(), total_pages);

    clean_pages(&mut raw_pages);
    let data = extract_from_raw_pages(
        &raw_pages,
        &toc,
        SourceArtifact {
            kind: ArtifactKind::Pdf,
            doc_kind: Some(doc_kind),
            file_name,
            blake3_hex,
            size_bytes,
            page_count: Some(total_pages),
        },
        doc_kind,
    )?;

    Ok(data)
}

/// Runs the pure-Rust geometric extraction pipeline over pre-loaded raw PDF pages.
pub fn extract_from_raw_pages(
    raw_pages: &[RawPageData],
    sections: &[SectionOutlineSpec],
    artifact: SourceArtifact,
    doc_kind: DocumentKind,
) -> Result<PdfDeviceData, PdfExtractError> {
    let raw_tables = extract_all_tables(raw_pages)?;
    let tables = stitch_multipage_tables(raw_tables);
    let (visual_bitboxes_detected, register_clue_lines, register_summary_rows) =
        count_register_clues_and_bitboxes(raw_pages, &tables)?;
    let registers = extract_registers_from_pages(raw_pages, &tables, sections)?;
    let pins = extract_pins(&tables)?;
    let electrical_params = extract_electrical_rows(&tables)?;
    let errata = extract_errata_items(raw_pages, &tables, sections)?;

    let cleaned_sections: Vec<SectionOutlineSpec> = sections
        .iter()
        .map(|s| SectionOutlineSpec {
            level: s.level,
            title: normalize_technical_text(&s.title),
            start_page: s.start_page,
            end_page: s.end_page,
        })
        .collect();

    Ok(PdfDeviceData {
        artifact,
        doc_kind,
        registers,
        pins,
        electrical_params,
        tables,
        errata,
        sections: cleaned_sections,
        visual_bitboxes_detected,
        register_clue_lines,
        register_summary_rows,
    })
}
