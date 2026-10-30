use chipdoc_core::cleaner::{assemble_text_lines, clean_pages};
use chipdoc_core::emitter::{build_section_files, write_agent_bundle};
use chipdoc_core::figures::detect_page_figures;
use chipdoc_core::model::{
    BBox, ConvertConfig, DocMetadata, GridSegment, PageBlock, RawPageData, TextSpan, TocEntry,
};
use chipdoc_core::query::{parallel_bundle_search, query_registers_formatted};
use chipdoc_core::registers::suppress_visual_register_bitboxes;
use chipdoc_core::sanity::{compute_sanity_report, SanityInputs};
use chipdoc_core::stitcher::{
    assemble_page_blocks, compute_section_shards, stitch_multipage_tables,
};
use chipdoc_core::tables::extract_page_tables;
use chipdoc_core::xref::build_xref_graph;
use std::fs;
use std::hint::black_box;
use std::time::Instant;

struct BenchStats {
    name: &'static str,
    iterations: usize,
    mean_us: f64,
    p95_us: f64,
    pages_per_sec: f64,
}

impl BenchStats {
    fn compute(name: &'static str, samples_us: &mut [f64], page_count: usize) -> Self {
        samples_us.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let iterations = samples_us.len();
        let sum: f64 = samples_us.iter().sum();
        let mean_us = if iterations > 0 {
            sum / (iterations as f64)
        } else {
            0.0
        };
        let p95_idx = ((iterations as f64) * 0.95).floor() as usize;
        let p95_us = samples_us
            .get(p95_idx.min(iterations.saturating_sub(1)))
            .copied()
            .unwrap_or(0.0);
        let pages_per_sec = if mean_us > 0.0 {
            (page_count as f64) * 1_000_000.0 / mean_us
        } else {
            0.0
        };
        Self {
            name,
            iterations,
            mean_us,
            p95_us,
            pages_per_sec,
        }
    }

    fn print(&self) {
        println!(
            "  {:<44} | iters: {:>3} | mean: {:>8.1} us | p95: {:>8.1} us | {:>9.1} pages/sec",
            self.name, self.iterations, self.mean_us, self.p95_us, self.pages_per_sec
        );
    }
}

fn span(text: &str, x0: f32, y0: f32, x1: f32, y1: f32, font_size: f32, is_bold: bool) -> TextSpan {
    TextSpan {
        text: text.to_string(),
        bbox: BBox::new(x0, y0, x1, y1),
        font_size,
        is_bold,
        is_mono: false,
        consumed: false,
        is_vertical: false,
    }
}

fn h_seg(x0: f32, x1: f32, y: f32) -> GridSegment {
    GridSegment {
        x0,
        y0: y,
        x1,
        y1: y,
        is_horizontal: true,
    }
}

fn v_seg(x: f32, y0: f32, y1: f32) -> GridSegment {
    GridSegment {
        x0: x,
        y0,
        x1: x,
        y1,
        is_horizontal: false,
    }
}

#[allow(clippy::too_many_lines)]
fn build_synthetic_50_page_datasheet() -> (DocMetadata, Vec<TocEntry>, Vec<RawPageData>) {
    let total_pages = 50usize;
    let metadata = DocMetadata {
        file_name: "bench_mcu_50p.pdf".to_string(),
        doc_stem: "bench_mcu_50p".to_string(),
        source_hash: "bench50p01234567".to_string(),
        source_size_bytes: 524_288,
        title: Some("BENCH-MCU 50-Page Synthetic Datasheet & TRM".to_string()),
        author: Some("Chipdoc Benchmark Suite".to_string()),
        subject: Some("Performance Benchmark".to_string()),
        keywords: Some("GPIO, UART, SPI, TIM, Memory Map".to_string()),
        creator: Some("chipdoc-bench".to_string()),
        producer: Some("chipdoc-bench".to_string()),
        total_pages,
        converted_pages: total_pages,
    };

    let mut toc = Vec::new();
    for chap in 1..=5usize {
        let start_page = (chap - 1) * 10 + 1;
        let end_page = chap * 10;
        toc.push(TocEntry {
            id: format!("{chap:02}"),
            level: 0,
            title: format!("{chap} Peripheral Module GPIO{chap} and Control"),
            start_page,
            end_page,
            slug: format!("{chap:02}-peripheral-module-gpio{chap}"),
        });
    }

    let mut pages = Vec::with_capacity(total_pages);
    for page_num in 1..=total_pages {
        let chap = (page_num - 1) / 10 + 1;
        let offset_val = 0x400 + (page_num * 4);
        let is_continued = (page_num & 1) == 0;
        let table_caption = if is_continued {
            format!("Table {chap}-1. GPIO{chap} Register Field Descriptions (continued)")
        } else {
            format!("Table {chap}-1. GPIO{chap} Register Field Descriptions")
        };

        let spans = vec![
            span(
                "BENCH-MCU Technical Reference Manual",
                72.0,
                25.0,
                320.0,
                35.0,
                8.5,
                false,
            ),
            span(
                "Submit Document Feedback",
                72.0,
                755.0,
                240.0,
                765.0,
                8.5,
                false,
            ),
            span(&page_num.to_string(), 520.0, 755.0, 540.0, 765.0, 8.5, false),
            span(
                &format!("{chap} Peripheral Module GPIO{chap} and Control"),
                72.0,
                70.0,
                420.0,
                85.0,
                13.5,
                true,
            ),
            span(
                &format!(
                    "{chap}.1.{page_num} DOUT_{page_num} (Offset = {offset_val:X}h) [Reset = 00000000h]"
                ),
                72.0,
                105.0,
                450.0,
                119.0,
                11.5,
                true,
            ),
            span(
                "Operating range –40℃ to 125℃ with VIInput protection on PA27 and PB14.",
                72.0,
                130.0,
                510.0,
                142.0,
                10.0,
                false,
            ),
            span(&table_caption, 60.0, 182.0, 420.0, 194.0, 10.0, true),
            span("Bit", 65.0, 206.0, 105.0, 218.0, 9.5, true),
            span("Field", 120.0, 206.0, 185.0, 218.0, 9.5, true),
            span("Type", 200.0, 206.0, 245.0, 218.0, 9.5, true),
            span("Reset", 260.0, 206.0, 305.0, 218.0, 9.5, true),
            span("Description", 320.0, 206.0, 440.0, 218.0, 9.5, true),
            span("31-16", 65.0, 231.0, 105.0, 243.0, 9.0, false),
            span("RESERVED", 120.0, 231.0, 185.0, 243.0, 9.0, false),
            span("RO", 200.0, 231.0, 245.0, 243.0, 9.0, false),
            span("0h", 260.0, 231.0, 305.0, 243.0, 9.0, false),
            span(
                "Reserved bitfield read as zero",
                320.0,
                231.0,
                520.0,
                243.0,
                9.0,
                false,
            ),
            span("15-0", 65.0, 256.0, 105.0, 268.0, 9.0, false),
            span(
                &format!("PIN_OUT_{page_num}"),
                120.0,
                256.0,
                185.0,
                268.0,
                9.0,
                false,
            ),
            span("R/W", 200.0, 256.0, 245.0, 268.0, 9.0, false),
            span("0h", 260.0, 256.0, 305.0, 268.0, 9.0, false),
            span(
                "Output pin drive value for PA27 high-speed peripheral",
                320.0,
                256.0,
                530.0,
                268.0,
                9.0,
                false,
            ),
        ];

        let grid_segments = vec![
            h_seg(60.0, 540.0, 200.0),
            h_seg(60.0, 540.0, 225.0),
            h_seg(60.0, 540.0, 250.0),
            h_seg(60.0, 540.0, 275.0),
            v_seg(60.0, 200.0, 275.0),
            v_seg(115.0, 200.0, 275.0),
            v_seg(195.0, 200.0, 275.0),
            v_seg(255.0, 200.0, 275.0),
            v_seg(315.0, 200.0, 275.0),
            v_seg(540.0, 200.0, 275.0),
        ];

        pages.push(RawPageData {
            page_number: page_num,
            width: 612.0,
            height: 792.0,
            spans,
            grid_segments,
            graphic_bboxes: Vec::new(),
            image_bboxes: Vec::new(),
            links: Vec::new(),
        });
    }

    (metadata, toc, pages)
}

pub fn main() {
    let (metadata, toc, template_pages) = build_synthetic_50_page_datasheet();
    let page_count = template_pages.len();
    let iterations = 12usize;

    println!("=== chipdoc-core Pipeline Benchmark Suite ({page_count} pages) ===");

    // 1. Benchmark `clean_pages` on a 50-page synthetic datasheet
    let mut clean_samples = Vec::with_capacity(iterations);
    let mut cleaned_pages = template_pages.clone();
    for _ in 0..iterations {
        let mut pages = template_pages.clone();
        let t0 = Instant::now();
        let stats = clean_pages(black_box(&mut pages));
        black_box(stats);
        clean_samples.push(t0.elapsed().as_secs_f64() * 1_000_000.0);
        cleaned_pages = pages;
    }
    let clean_bench = BenchStats::compute("clean_pages (50p)", &mut clean_samples, page_count);
    clean_bench.print();

    // 2. Benchmark `extract_page_tables` + `stitch_multipage_tables`
    let mut table_samples = Vec::with_capacity(iterations);
    let mut assembled_blocks: Vec<PageBlock> = Vec::new();
    for _ in 0..iterations {
        let mut pages = cleaned_pages.clone();
        let t0 = Instant::now();
        let mut blocks = Vec::new();
        let mut current_periph = String::from("GPIO");
        for page in &mut pages {
            let tables = extract_page_tables(page);
            let lines = assemble_text_lines(&page.spans, 2.5);
            let _ = suppress_visual_register_bitboxes(&mut page.spans, &lines, &tables);
            let (figures, _) = detect_page_figures(page, &tables);
            blocks.extend(assemble_page_blocks(
                page,
                tables,
                figures,
                &mut current_periph,
            ));
        }
        let stitched = stitch_multipage_tables(&mut blocks);
        black_box(stitched);
        table_samples.push(t0.elapsed().as_secs_f64() * 1_000_000.0);
        assembled_blocks = blocks;
    }
    let table_bench = BenchStats::compute(
        "extract_page_tables + stitch_multipage_tables",
        &mut table_samples,
        page_count,
    );
    table_bench.print();

    // 3. Benchmark `build_section_files` + `build_xref_graph`
    let shards = compute_section_shards(&toc, metadata.total_pages);
    let mut section_samples = Vec::with_capacity(iterations);
    let mut final_indexes = None;
    for _ in 0..iterations {
        let t0 = Instant::now();
        let mut indexes = build_section_files(
            black_box(&shards),
            black_box(&assembled_blocks),
            black_box(&metadata),
        );
        indexes.xrefs = build_xref_graph(black_box(&indexes));
        section_samples.push(t0.elapsed().as_secs_f64() * 1_000_000.0);
        final_indexes = Some(indexes);
    }
    let section_bench = BenchStats::compute(
        "build_section_files + build_xref_graph",
        &mut section_samples,
        page_count,
    );
    section_bench.print();

    // 4. Benchmark `parallel_bundle_search` and `query_registers_formatted`
    let indexes = final_indexes.expect("indexes built");
    let sanity = compute_sanity_report(
        &indexes,
        SanityInputs {
            elapsed_ms: 10,
            total_pages: metadata.total_pages,
            converted_pages: metadata.converted_pages,
            multi_page_tables_stitched: 25,
            visual_bitboxes_deduplicated: 0,
            figures_detected: 0,
            figures_rendered: 0,
            figure_text_spans_suppressed: 0,
            header_footer_spans_stripped: 150,
        },
    );

    let temp_dir = std::env::temp_dir().join(format!("chipdoc_bench_{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).expect("create bench temp dir");

    let mut cfg = ConvertConfig::new(temp_dir.join("bench_mcu_50p.pdf"), temp_dir.join("output"));
    cfg.render_figures = false;
    cfg.update_claudeignore = false;
    let bundle = write_agent_bundle(&cfg, &metadata, &toc, &indexes, &sanity)
        .expect("write benchmark bundle");
    let bundles = vec![bundle.bundle_dir];

    let mut query_samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let t0 = Instant::now();
        let reg_res = query_registers_formatted(black_box(&bundles), black_box("0x404"), 10, false)
            .expect("query_registers_formatted");
        let search_res = parallel_bundle_search(
            black_box(&bundles),
            black_box("PIN_OUT_25"),
            "all",
            false,
            20,
            true,
        )
        .expect("parallel_bundle_search");
        black_box((reg_res, search_res));
        query_samples.push(t0.elapsed().as_secs_f64() * 1_000_000.0);
    }
    let query_bench = BenchStats::compute(
        "query_registers + parallel_bundle_search",
        &mut query_samples,
        page_count,
    );
    query_bench.print();

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn run_pipeline_bench_smoke() {
    main();
}
