use crate::model::{GridSegment, RawPageData, TextSpan};
use crate::PdfExtractError;
use chipdoc_contracts::SectionOutlineSpec;
use pdfium_render::prelude::*;
use std::path::{Path, PathBuf};

/// Binds the PDFium dynamic library from explicit dir, env vars, cwd `./bin`, or exe dirs.
pub fn bind_pdfium(explicit_dir: Option<&Path>) -> Result<Pdfium, PdfExtractError> {
    let mut candidate_dirs: Vec<PathBuf> = Vec::new();
    if let Some(dir) = explicit_dir {
        candidate_dirs.push(dir.to_path_buf());
    }
    if let Ok(env_dir) = std::env::var("PDFIUM_DYNAMIC_LIB_PATH") {
        candidate_dirs.push(PathBuf::from(env_dir));
    }
    if let Ok(env_dir) = std::env::var("PDFIUM_LIB_PATH") {
        candidate_dirs.push(PathBuf::from(env_dir));
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidate_dirs.push(cwd.join("bin"));
        candidate_dirs.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            candidate_dirs.push(exe_dir.to_path_buf());
            candidate_dirs.push(exe_dir.join("bin"));
            if let Some(p1) = exe_dir.parent() {
                candidate_dirs.push(p1.join("bin"));
                if let Some(p2) = p1.parent() {
                    candidate_dirs.push(p2.join("bin"));
                }
            }
        }
    }

    for dir in &candidate_dirs {
        let lib_path = Pdfium::pdfium_platform_library_name_at_path(dir);
        if lib_path.exists() {
            if let Ok(bindings) = Pdfium::bind_to_library(&lib_path) {
                return Ok(Pdfium::new(bindings));
            }
        }
    }

    let bindings = Pdfium::bind_to_system_library()
        .map_err(|err| PdfExtractError::PdfiumBind(format!("{err:?}")))?;
    Ok(Pdfium::new(bindings))
}

/// Loads PDF metadata, bookmark outline, and raw page spans/grid lines via PDFium.
pub fn load_pdf_document(
    pdfium: &Pdfium,
    input_pdf: &Path,
) -> Result<
    (
        String,
        Option<String>,
        usize,
        Vec<SectionOutlineSpec>,
        Vec<RawPageData>,
    ),
    PdfExtractError,
> {
    let doc =
        pdfium
            .load_pdf_from_file(input_pdf, None)
            .map_err(|err| PdfExtractError::Pdfium {
                path: input_pdf.display().to_string(),
                message: format!("{err:?}"),
            })?;

    let file_name = input_pdf
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("document.pdf")
        .to_owned();
    let total_pages = usize::from(doc.pages().len());
    let title = doc
        .metadata()
        .get(PdfDocumentMetadataTagType::Title)
        .map(|t| t.value().trim().to_owned())
        .filter(|s| !s.is_empty());

    let sections = extract_bookmarks(&doc, total_pages);
    let mut raw_pages = Vec::with_capacity(total_pages);

    for page_idx in 0..doc.pages().len() {
        let page_num = usize::from(page_idx) + 1;
        let page = doc
            .pages()
            .get(page_idx)
            .map_err(|err| PdfExtractError::Pdfium {
                path: input_pdf.display().to_string(),
                message: format!("page {page_num}: {err:?}"),
            })?;
        raw_pages.push(extract_single_page(&page, page_num));
    }

    Ok((file_name, title, total_pages, sections, raw_pages))
}

fn extract_bookmarks(doc: &PdfDocument<'_>, total_pages: usize) -> Vec<SectionOutlineSpec> {
    let mut out: Vec<SectionOutlineSpec> = Vec::new();
    for bm in doc.bookmarks().iter() {
        let Some(raw_title) = bm.title() else {
            continue;
        };
        let title = raw_title.split_whitespace().collect::<Vec<_>>().join(" ");
        if title.is_empty() {
            continue;
        }
        let low = title.to_ascii_lowercase();
        if low.starts_with("table ") || low.starts_with("figure ") || low.starts_with("fig.") {
            continue;
        }
        let start_page = bm
            .destination()
            .and_then(|d| d.page_index().ok())
            .or_else(|| {
                bm.action().and_then(|a| {
                    a.as_local_destination_action()
                        .and_then(|la| la.destination().ok())
                        .and_then(|d| d.page_index().ok())
                })
            })
            .map(|p| usize::from(p) + 1)
            .unwrap_or(1)
            .clamp(1, total_pages.max(1));

        let level = infer_heading_level(&title);
        out.push(SectionOutlineSpec {
            level,
            title,
            start_page,
            end_page: total_pages.max(start_page),
        });
    }

    for i in 0..out.len() {
        let lvl = out[i].level;
        let start = out[i].start_page;
        let mut end = total_pages.max(start);
        for next in out.iter().skip(i + 1) {
            if next.level <= lvl {
                end = if next.start_page > start {
                    next.start_page - 1
                } else {
                    start
                };
                break;
            }
        }
        out[i].end_page = end.clamp(start, total_pages.max(start));
    }

    out
}

fn infer_heading_level(title: &str) -> usize {
    if title.starts_with("Register ") {
        return 3;
    }
    let first = title.split_whitespace().next().unwrap_or("");
    let cleaned = first.trim_end_matches('.');
    if !cleaned.is_empty() && cleaned.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return cleaned.matches('.').count();
    }
    if title.starts_with("Appendix ") {
        return 0;
    }
    2
}

fn extract_single_page(page: &PdfPage<'_>, page_number: usize) -> RawPageData {
    let width = page.width().value;
    let height = page.height().value;
    let mut spans = Vec::new();
    let mut grid_segments = Vec::new();

    if let Ok(text_page) = page.text() {
        for segment in text_page.segments().iter() {
            let raw = segment.text();
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let bounds = segment.bounds();
            let y0 = height - bounds.top().value;
            let y1 = height - bounds.bottom().value;
            let bbox = crate::model::BBox::new(bounds.left().value, y0, bounds.right().value, y1);
            let approx_h = bbox.height();
            let (font_size, is_bold) = sample_font_info(&segment, approx_h);
            spans.push(TextSpan {
                text: trimmed.to_owned(),
                bbox,
                font_size,
                is_bold,
            });
        }
    }

    for object in page.objects().iter() {
        if let Some(path_obj) = object.as_path_object() {
            collect_path_segments(path_obj, height, &mut grid_segments);
        }
    }

    RawPageData {
        page_number,
        width: if width.is_finite() && width > 0.0 {
            width
        } else {
            612.0
        },
        height: if height.is_finite() && height > 0.0 {
            height
        } else {
            792.0
        },
        spans,
        grid_segments,
    }
}

fn sample_font_info(segment: &PdfPageTextSegment<'_>, fallback_size: f32) -> (f32, bool) {
    if let Ok(chars) = segment.chars() {
        for ch in chars.iter().take(4) {
            let size = ch.scaled_font_size().value;
            let name = ch.font_name().to_ascii_lowercase();
            let is_bold = ch.font_weight().is_some_and(|w| {
                matches!(
                    w,
                    PdfFontWeight::Weight700Bold
                        | PdfFontWeight::Weight800
                        | PdfFontWeight::Weight900
                )
            }) || name.contains("bold")
                || name.contains("-bd")
                || name.contains("heavy");
            if size.is_finite() && size > 1.0 {
                return (size, is_bold);
            }
        }
    }
    (fallback_size.max(6.0), false)
}

fn collect_path_segments(
    path_obj: &PdfPagePathObject<'_>,
    page_h: f32,
    out: &mut Vec<GridSegment>,
) {
    let mut prev: Option<(f32, f32)> = None;
    let mut subpath_start: Option<(f32, f32)> = None;
    let transform = path_obj.matrix().unwrap_or(PdfMatrix::IDENTITY);

    for seg in path_obj.segments().iter() {
        let raw_pt = (seg.x().value, seg.y().value);
        let tx = transform.a() * raw_pt.0 + transform.c() * raw_pt.1 + transform.e();
        let ty = transform.b() * raw_pt.0 + transform.d() * raw_pt.1 + transform.f();
        let pt = (tx, page_h - ty);
        if !pt.0.is_finite() || !pt.1.is_finite() {
            continue;
        }
        match seg.segment_type() {
            PdfPathSegmentType::MoveTo => {
                subpath_start = Some(pt);
                prev = Some(pt);
            }
            PdfPathSegmentType::LineTo => {
                if let Some(p0) = prev {
                    push_axis_segment(p0, pt, out);
                }
                prev = Some(pt);
            }
            PdfPathSegmentType::BezierTo => {
                prev = Some(pt);
            }
            PdfPathSegmentType::Unknown => {}
        }
        if seg.is_close() {
            if let (Some(p0), Some(st)) = (prev, subpath_start) {
                push_axis_segment(p0, st, out);
            }
            prev = subpath_start;
        }
    }

    let has_fill = path_obj
        .fill_mode()
        .is_ok_and(|mode| !matches!(mode, PdfPathFillMode::None));
    if out.len() < 5000 && has_fill {
        if let Ok(bounds) = path_obj.bounds() {
            let x0 = bounds.left().value;
            let x1 = bounds.right().value;
            let y0 = page_h - bounds.top().value;
            let y1 = page_h - bounds.bottom().value;
            let w = (x1 - x0).abs();
            let h = (y1 - y0).abs();
            if w.is_finite() && h.is_finite() {
                if h <= 2.2 && w >= 10.0 {
                    let y = (y0 + y1) * 0.5;
                    out.push(GridSegment {
                        x0: x0.min(x1),
                        y0: y,
                        x1: x0.max(x1),
                        y1: y,
                        is_horizontal: true,
                    });
                } else if w <= 2.2 && h >= 8.0 {
                    let x = (x0 + x1) * 0.5;
                    out.push(GridSegment {
                        x0: x,
                        y0: y0.min(y1),
                        x1: x,
                        y1: y0.max(y1),
                        is_horizontal: false,
                    });
                }
            }
        }
    }
}

fn push_axis_segment(p0: (f32, f32), p1: (f32, f32), out: &mut Vec<GridSegment>) {
    let dx = (p1.0 - p0.0).abs();
    let dy = (p1.1 - p0.1).abs();
    if dy <= 1.2 && dx >= 6.0 {
        let y = (p0.1 + p1.1) * 0.5;
        out.push(GridSegment {
            x0: p0.0.min(p1.0),
            y0: y,
            x1: p0.0.max(p1.0),
            y1: y,
            is_horizontal: true,
        });
    } else if dx <= 1.2 && dy >= 6.0 {
        let x = (p0.0 + p1.0) * 0.5;
        out.push(GridSegment {
            x0: x,
            y0: p0.1.min(p1.1),
            x1: x,
            y1: p0.1.max(p1.1),
            is_horizontal: false,
        });
    }
}
