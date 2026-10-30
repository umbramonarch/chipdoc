use chipdoc_core::cleaner::{assemble_text_lines, clean_pages};
use chipdoc_core::emitter::{build_section_files, write_agent_bundle};
use chipdoc_core::error::ChipdocError;
use chipdoc_core::error_tracking::ErrorTracker;
use chipdoc_core::features::{FeatureFlag, FeatureFlags};
use chipdoc_core::figures::detect_page_figures;
use chipdoc_core::logging::{redact_sensitive, LogFormat, LogLevel, StructuredLogger};
use chipdoc_core::model::{
    BBox, ConvertConfig, DocMetadata, GridSegment, PageBlock, RawPageData, TextSpan, TocEntry,
};
use chipdoc_core::query::{
    parallel_bundle_search, query_figures_formatted, query_pages_formatted,
    query_registers_formatted, query_sections_formatted, query_tables_formatted,
    query_xref_formatted, resolve_bundles, scan_workspace_status,
};
use chipdoc_core::registers::{
    infer_peripheral_from_registers_heading, infer_peripheral_name,
    suppress_visual_register_bitboxes,
};
use chipdoc_core::sanity::{compute_sanity_report, SanityInputs};
use chipdoc_core::stitcher::{
    assemble_page_blocks, compute_section_shards, stitch_multipage_tables,
};
use chipdoc_core::tables::extract_page_tables;
use chipdoc_core::telemetry::{MetricsRegistry, PipelineStage, TraceContext, TraceSpan};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn new(prefix: &str) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "chipdoc_core_it_{}_{}_{}",
            prefix,
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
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
fn build_synthetic_trm_pages() -> (DocMetadata, Vec<TocEntry>, Vec<RawPageData>) {
    let metadata = DocMetadata {
        file_name: "synth_mcu_trm.pdf".to_string(),
        doc_stem: "synth_mcu_trm".to_string(),
        source_hash: "a1b2c3d4e5f60718".to_string(),
        source_size_bytes: 131_072,
        title: Some("SYNTH-MCU 32-Bit Microcontroller Technical Reference Manual".to_string()),
        author: Some("Chipdoc Synthetic Semiconductor".to_string()),
        subject: Some("Technical Reference Manual".to_string()),
        keywords: Some("DOCX999A, SYNTH-MCU, GPIO, Memory Map".to_string()),
        creator: Some("chipdoc-test".to_string()),
        producer: Some("chipdoc-test".to_string()),
        total_pages: 3,
        converted_pages: 3,
    };

    let toc = vec![
        TocEntry {
            id: "01".to_string(),
            level: 0,
            title: "1 System Architecture and Memory Map".to_string(),
            start_page: 1,
            end_page: 2,
            slug: "01-1-system-architecture-and-memory-map".to_string(),
        },
        TocEntry {
            id: "02".to_string(),
            level: 0,
            title: "2 General-Purpose Input/Output (GPIO)".to_string(),
            start_page: 3,
            end_page: 3,
            slug: "02-2-general-purpose-input-output-gpio".to_string(),
        },
        TocEntry {
            id: "02.1".to_string(),
            level: 1,
            title: "2.1 GPIO Registers".to_string(),
            start_page: 3,
            end_page: 3,
            slug: "02-1-gpio-registers".to_string(),
        },
    ];

    // Page 1: Running header/footer, Chapter 1 heading, technical text with Unicode & subscript traps,
    // Figure 1-1 with vector graphics + internal diagram label, and Table 1-1 (part 1)
    let page1 = RawPageData {
        page_number: 1,
        width: 612.0,
        height: 792.0,
        spans: vec![
            // Running header & footer
            span(
                "SYNTH-MCU Technical Reference Manual",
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
            span("1", 520.0, 755.0, 535.0, 765.0, 8.5, false),
            // Chapter 1 heading & prose with Unicode en-dash, Celsius glyph, and subscript kerning collision
            span(
                "1 System Architecture and Memory Map",
                72.0,
                75.0,
                420.0,
                90.0,
                14.0,
                true,
            ),
            span(
                "The device operates across –40℃ to 125℃ with VIInput voltage protection on PA27.",
                72.0,
                100.0,
                510.0,
                112.0,
                10.0,
                false,
            ),
            // Figure 1-1 caption and floating diagram label inside graphic_bboxes
            span(
                "Figure 1-1. System Bus Block Diagram",
                100.0,
                130.0,
                340.0,
                142.0,
                10.0,
                true,
            ),
            span("CPU_MATRIX_NODE", 180.0, 180.0, 270.0, 190.0, 8.0, false),
            // Table 1-1 caption & cells (Memory Map and Pin Assignments)
            span(
                "Table 1-1. System Memory Map and Pin Assignments",
                70.0,
                262.0,
                390.0,
                274.0,
                10.0,
                true,
            ),
            // Row 0: Headers (y = 280..305)
            span("Region", 75.0, 286.0, 140.0, 298.0, 9.5, true),
            span("Start", 185.0, 286.0, 260.0, 298.0, 9.5, true),
            span("Pin", 305.0, 286.0, 360.0, 298.0, 9.5, true),
            span("Description", 415.0, 286.0, 500.0, 298.0, 9.5, true),
            // Row 1 (y = 305..330)
            span("FLASH_MAIN", 75.0, 311.0, 160.0, 323.0, 9.0, false),
            span("0x00000000", 185.0, 311.0, 270.0, 323.0, 9.0, false),
            span("PA27", 305.0, 311.0, 355.0, 323.0, 9.0, false),
            span(
                "Non-volatile boot flash region",
                415.0,
                311.0,
                515.0,
                323.0,
                9.0,
                false,
            ),
            // Row 2 (y = 330..355)
            span("SRAM_DATA", 75.0, 336.0, 160.0, 348.0, 9.0, false),
            span("0x20000000", 185.0, 336.0, 270.0, 348.0, 9.0, false),
            span("PA10", 305.0, 336.0, 355.0, 348.0, 9.0, false),
            span(
                "Zero-wait-state system SRAM",
                415.0,
                336.0,
                515.0,
                348.0,
                9.0,
                false,
            ),
        ],
        grid_segments: vec![
            h_seg(70.0, 520.0, 280.0),
            h_seg(70.0, 520.0, 305.0),
            h_seg(70.0, 520.0, 330.0),
            h_seg(70.0, 520.0, 355.0),
            v_seg(70.0, 280.0, 355.0),
            v_seg(180.0, 280.0, 355.0),
            v_seg(300.0, 280.0, 355.0),
            v_seg(410.0, 280.0, 355.0),
            v_seg(520.0, 280.0, 355.0),
        ],
        graphic_bboxes: vec![BBox::new(100.0, 150.0, 460.0, 230.0)],
        image_bboxes: Vec::new(),
        links: Vec::new(),
    };

    // Page 2: Running header/footer and Table 1-1 (continued)
    let page2 = RawPageData {
        page_number: 2,
        width: 612.0,
        height: 792.0,
        spans: vec![
            span(
                "SYNTH-MCU Technical Reference Manual",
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
            span("2", 520.0, 755.0, 535.0, 765.0, 8.5, false),
            span(
                "Table 1-1. System Memory Map and Pin Assignments (continued)",
                70.0,
                72.0,
                450.0,
                84.0,
                10.0,
                true,
            ),
            // Row 0: Headers (y = 90..115)
            span("Region", 75.0, 96.0, 140.0, 108.0, 9.5, true),
            span("Start", 185.0, 96.0, 260.0, 108.0, 9.5, true),
            span("Pin", 305.0, 96.0, 360.0, 108.0, 9.5, true),
            span("Description", 415.0, 96.0, 500.0, 108.0, 9.5, true),
            // Row 1: Continued row (y = 115..140)
            span("GPIO_PORTA", 75.0, 121.0, 160.0, 133.0, 9.0, false),
            span("0x400A0000", 185.0, 121.0, 270.0, 133.0, 9.0, false),
            span("PB14", 305.0, 121.0, 355.0, 133.0, 9.0, false),
            span(
                "General-purpose I/O peripheral bank",
                415.0,
                121.0,
                515.0,
                133.0,
                9.0,
                false,
            ),
        ],
        grid_segments: vec![
            h_seg(70.0, 520.0, 90.0),
            h_seg(70.0, 520.0, 115.0),
            h_seg(70.0, 520.0, 140.0),
            v_seg(70.0, 90.0, 140.0),
            v_seg(180.0, 90.0, 140.0),
            v_seg(300.0, 90.0, 140.0),
            v_seg(410.0, 90.0, 140.0),
            v_seg(520.0, 90.0, 140.0),
        ],
        graphic_bboxes: Vec::new(),
        image_bboxes: Vec::new(),
        links: Vec::new(),
    };

    // Page 3: Chapter 2 GPIO, Register 2.1.1 DOUT (Offset = 400h), visual 32-bit bit-box to suppress,
    // and Table 2-1 DOUT Field Descriptions
    let page3 = RawPageData {
        page_number: 3,
        width: 612.0,
        height: 792.0,
        spans: vec![
            span(
                "SYNTH-MCU Technical Reference Manual",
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
            span("3", 520.0, 755.0, 535.0, 765.0, 8.5, false),
            span(
                "2 General-Purpose Input/Output (GPIO)",
                72.0,
                70.0,
                420.0,
                85.0,
                14.0,
                true,
            ),
            span("2.1 GPIO Registers", 72.0, 95.0, 260.0, 108.0, 12.0, true),
            span(
                "2.1.1 DOUT (Offset = 400h) [Reset = 00000000h]",
                72.0,
                120.0,
                410.0,
                134.0,
                11.5,
                true,
            ),
            // Visual 32-bit register bit-box lines (should be suppressed by suppress_visual_register_bitboxes)
            span(
                "31 30 29 28 27 26 25 24 23 22 21 20 19 18 17 16",
                72.0,
                145.0,
                480.0,
                155.0,
                8.5,
                false,
            ),
            span("RESERVED", 180.0, 158.0, 260.0, 168.0, 8.5, false),
            span("R/W-0h", 180.0, 171.0, 240.0, 181.0, 8.5, false),
            // Field Descriptions Table
            span(
                "Table 2-1. DOUT Field Descriptions",
                60.0,
                192.0,
                310.0,
                204.0,
                10.0,
                true,
            ),
            // Row 0: Headers (y = 210..235)
            span("Bit", 65.0, 216.0, 105.0, 228.0, 9.5, true),
            span("Field", 120.0, 216.0, 185.0, 228.0, 9.5, true),
            span("Type", 200.0, 216.0, 245.0, 228.0, 9.5, true),
            span("Reset", 260.0, 216.0, 305.0, 228.0, 9.5, true),
            span("Description", 320.0, 216.0, 440.0, 228.0, 9.5, true),
            // Row 1 (y = 235..260)
            span("31-16", 65.0, 241.0, 105.0, 253.0, 9.0, false),
            span("RESERVED", 120.0, 241.0, 185.0, 253.0, 9.0, false),
            span("RO", 200.0, 241.0, 245.0, 253.0, 9.0, false),
            span("0h", 260.0, 241.0, 305.0, 253.0, 9.0, false),
            span(
                "Reserved bits read as zero",
                320.0,
                241.0,
                520.0,
                253.0,
                9.0,
                false,
            ),
            // Row 2 (y = 260..285)
            span("15-0", 65.0, 266.0, 105.0, 278.0, 9.0, false),
            span("DIO_OUT", 120.0, 266.0, 185.0, 278.0, 9.0, false),
            span("R/W", 200.0, 266.0, 245.0, 278.0, 9.0, false),
            span("0h", 260.0, 266.0, 305.0, 278.0, 9.0, false),
            span(
                "Data output pin state for GPIO port",
                320.0,
                266.0,
                530.0,
                278.0,
                9.0,
                false,
            ),
        ],
        grid_segments: vec![
            h_seg(60.0, 540.0, 210.0),
            h_seg(60.0, 540.0, 235.0),
            h_seg(60.0, 540.0, 260.0),
            h_seg(60.0, 540.0, 285.0),
            v_seg(60.0, 210.0, 285.0),
            v_seg(115.0, 210.0, 285.0),
            v_seg(195.0, 210.0, 285.0),
            v_seg(255.0, 210.0, 285.0),
            v_seg(315.0, 210.0, 285.0),
            v_seg(540.0, 210.0, 285.0),
        ],
        graphic_bboxes: Vec::new(),
        image_bboxes: Vec::new(),
        links: Vec::new(),
    };

    (metadata, toc, vec![page1, page2, page3])
}

#[test]
#[allow(clippy::cognitive_complexity, clippy::too_many_lines)]
fn test_full_multipage_pipeline_and_bundle_queries() {
    let temp = TempTestDir::new("full_pipeline");
    let workspace_dir = temp.path();
    let output_root = workspace_dir.join("output");

    let (metadata, toc, mut raw_pages) = build_synthetic_trm_pages();

    // 1. Clean running headers/footers and normalize Unicode / subscript kerning
    let clean_stats = clean_pages(&mut raw_pages);
    assert!(
        clean_stats.header_footer_spans_stripped >= 6,
        "Expected running headers and footers to be stripped across 3 pages, got {}",
        clean_stats.header_footer_spans_stripped
    );

    // 2. Per-page table extraction, visual register bit-box suppression, and figure detection
    let mut all_blocks: Vec<PageBlock> = Vec::new();
    let mut visual_bitboxes_deduplicated = 0usize;
    let mut figures_detected = 0usize;
    let mut figure_text_spans_suppressed = 0usize;
    let mut current_peripheral = String::from("SYS");

    for page in &mut raw_pages {
        let tables = extract_page_tables(page);
        let lines_after_tables = assemble_text_lines(&page.spans, 2.5);
        let bitboxes =
            suppress_visual_register_bitboxes(&mut page.spans, &lines_after_tables, &tables);
        let (figures, fig_stats) = detect_page_figures(page, &tables);

        visual_bitboxes_deduplicated += bitboxes;
        figures_detected += fig_stats.figures_detected;
        figure_text_spans_suppressed += fig_stats.spans_suppressed;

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

    assert_eq!(
        visual_bitboxes_deduplicated, 1,
        "Expected 1 visual register bit-box suppressed on page 3"
    );
    assert_eq!(
        figures_detected, 1,
        "Expected 1 vector figure detected on page 1"
    );
    assert!(
        figure_text_spans_suppressed >= 1,
        "Expected floating figure labels to be suppressed"
    );

    // 3. Stitch multi-page `(continued)` tables and inject BitMapSummary blocks
    let multi_page_tables_stitched = stitch_multipage_tables(&mut all_blocks);
    assert_eq!(
        multi_page_tables_stitched, 1,
        "Expected Table 1-1 across pages 1 and 2 to be stitched"
    );
    assert!(
        all_blocks
            .iter()
            .any(|b| matches!(b, PageBlock::BitMapSummary { .. })),
        "Expected BitMapSummary block to be injected before DOUT Field Descriptions table"
    );

    // 4. Compute section shards and build section files + TSV/Xref indexes
    let shards = compute_section_shards(&toc, metadata.total_pages);
    assert_eq!(shards.len(), 2, "Expected 2 top-level section shards");

    let indexes = build_section_files(&shards, &all_blocks, &metadata);
    assert_eq!(indexes.sections.len(), 2);
    assert_eq!(indexes.tables.len(), 2);
    assert_eq!(
        indexes.tables[0].rows.len(),
        3,
        "Stitched table should have 3 rows"
    );
    assert_eq!(indexes.unique_registers_count, 1);
    assert_eq!(indexes.registers.len(), 2);
    assert_eq!(indexes.figures.len(), 1);
    assert!(!indexes.xrefs.is_empty());

    // 5. Compute sanity report
    let sanity = compute_sanity_report(
        &indexes,
        SanityInputs {
            elapsed_ms: 12,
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
    assert_eq!(sanity.sanity_score, 100);
    assert!(sanity.warnings.is_empty());

    // 6. Write Agent Documentation Bundle to disk
    let mut config = ConvertConfig::new(workspace_dir.join("synth_mcu_trm.pdf"), output_root);
    config.render_figures = false;
    config.single_file = true;
    config.update_claudeignore = false;

    let bundle = write_agent_bundle(&config, &metadata, &toc, &indexes, &sanity)
        .expect("write_agent_bundle");
    let bundle_dir = &bundle.bundle_dir;

    assert!(bundle_dir.join("INDEX.md").exists());
    assert!(bundle_dir.join("meta.json").exists());
    assert!(bundle_dir.join("synth_mcu_trm.md").exists());
    assert!(bundle_dir.join("index").join("sections.tsv").exists());
    assert!(bundle_dir.join("index").join("tables.tsv").exists());
    assert!(bundle_dir.join("index").join("registers.tsv").exists());
    assert!(bundle_dir.join("index").join("figures.tsv").exists());
    assert!(bundle_dir.join("index").join("xref.tsv").exists());
    assert!(bundle_dir.join("index").join("pages.tsv").exists());
    assert!(bundle_dir.join("index").join("aliases.tsv").exists());

    for sec in &indexes.sections {
        let sec_path = bundle_dir.join(&sec.file_rel_path);
        assert!(
            sec_path.exists(),
            "Expected section file {} to exist",
            sec_path.display()
        );
    }

    // Verify Unicode normalization and diagram label suppression inside emitted Markdown
    let ch1_md = fs::read_to_string(bundle_dir.join(&indexes.sections[0].file_rel_path))
        .expect("read chapter 1 md");
    assert!(ch1_md.contains("-40°C to 125°C"));
    assert!(ch1_md.contains("VI Input voltage"));
    assert!(!ch1_md.contains("CPU_MATRIX_NODE"));

    // 7. Query the generated bundle via chipdoc_core::query functions
    let resolved = resolve_bundles(bundle_dir).expect("resolve_bundles");
    assert_eq!(resolved, vec![bundle_dir.clone()]);

    // 7a. Register queries: C hex (0x400), datasheet hex (400h), and peripheral-prefixed (GPIO_DOUT / GPIO.DOUT)
    let reg_c_hex =
        query_registers_formatted(&resolved, "0x400", 10, false).expect("query reg 0x400");
    assert!(reg_c_hex.contains("GPIO.DOUT"));
    assert!(reg_c_hex.contains("Offset: 400h (0x400)"));
    assert!(reg_c_hex.contains("DIO_OUT"));

    let reg_vendor_hex =
        query_registers_formatted(&resolved, "400h", 10, false).expect("query reg 400h");
    assert!(reg_vendor_hex.contains("GPIO.DOUT"));
    assert!(reg_vendor_hex.contains("DIO_OUT"));

    let reg_underscore =
        query_registers_formatted(&resolved, "GPIO_DOUT", 10, false).expect("query reg GPIO_DOUT");
    assert!(reg_underscore.contains("GPIO.DOUT"));
    assert!(reg_underscore.contains("DIO_OUT"));

    let reg_dot =
        query_registers_formatted(&resolved, "GPIO.DOUT", 10, true).expect("query reg GPIO.DOUT");
    assert!(reg_dot.contains("GPIO.DOUT"));
    assert!(reg_dot.contains("DIO_OUT"));

    // 7b. Table query with inline Markdown rendering
    let tbl_out =
        query_tables_formatted(&resolved, "Memory Map", true, 25, 10).expect("query_tables");
    assert!(tbl_out.contains("table-1-1"));
    assert!(tbl_out.contains("3 rows"));
    assert!(tbl_out.contains("pp. 1-2"));
    assert!(tbl_out.contains("FLASH_MAIN"));
    assert!(tbl_out.contains("PB14"));

    // 7c. Section query by keyword and dotted subsection number
    let sec_out = query_sections_formatted(&resolved, "GPIO", 50).expect("query_sections GPIO");
    assert!(sec_out.contains("General-Purpose Input/Output (GPIO)"));
    assert!(sec_out.contains("### 2.1.1 [GPIO.DOUT]"));

    let subsec_out = query_sections_formatted(&resolved, "2.1", 50).expect("query_sections 2.1");
    assert!(subsec_out.contains("2.1 GPIO Registers"));

    // 7d. Page query
    let page1_out = query_pages_formatted(bundle_dir, "1", 50).expect("query_pages 1");
    assert!(page1_out.contains("1 System Architecture and Memory Map"));
    assert!(page1_out.contains("PA27"));

    let page3_out = query_pages_formatted(bundle_dir, "3", 50).expect("query_pages 3");
    assert!(page3_out.contains("GPIO.DOUT"));

    // 7e. Cross-reference graph query
    let xref_pin = query_xref_formatted(&resolved, "PA27", 20).expect("query_xref PA27");
    assert!(xref_pin.contains("PA27"));
    assert!(xref_pin.contains("table_row"));

    let xref_periph = query_xref_formatted(&resolved, "GPIO", 20).expect("query_xref GPIO");
    assert!(xref_periph.contains("GPIO"));
    assert!(xref_periph.contains("DOUT"));

    // 7f. Figure query
    let fig_out = query_figures_formatted(&resolved, "Block Diagram", None, 200.0, None, 10)
        .expect("query_figures");
    assert!(fig_out.contains("fig-1-1"));
    assert!(fig_out.contains("Figure 1-1. System Bus Block Diagram"));

    // 7g. Parallel SIMD + regex bundle search
    let search_lit =
        parallel_bundle_search(&resolved, "DIO_OUT", "all", false, 20, false).expect("search lit");
    assert!(search_lit.contains("registers.tsv"));
    assert!(search_lit.contains("xref.tsv"));
    assert!(search_lit.contains("DIO_OUT"));

    let search_re = parallel_bundle_search(&resolved, "0x[0-9A-Fa-f]{8}", "all", true, 20, true)
        .expect("search regex");
    assert!(search_re.contains("0x400A0000") || search_re.contains("0x20000000"));

    // 7h. Multi-symbol batch queries, --row-filter, and <150ms fast re-calibration from cached IR
    let batch_reg =
        query_registers_formatted(&resolved, "DOUT, 0x400", 10, true).expect("batch reg");
    assert!(batch_reg.contains("GPIO.DOUT"));

    let batch_xref = query_xref_formatted(&resolved, "PA27, PA10", 10).expect("batch xref");
    assert!(batch_xref.contains("PA27"));
    assert!(batch_xref.contains("PA10"));

    let filtered_tbl = chipdoc_core::query::query_tables_formatted_with_filter(
        &resolved,
        "Memory Map",
        true,
        25,
        10,
        Some("PA27"),
    )
    .expect("filtered table");
    assert!(filtered_tbl.contains("PA27"));
    assert!(!filtered_tbl.contains("PA10"));
    assert!(filtered_tbl.contains("Showing 1 of 3 rows matching 'PA27'"));

    // Save raw_ir.json and run calibrate_bundle with a custom alias ("PORT_IO" -> ["GPIO"])
    let (_, orig_toc, orig_pages) = build_synthetic_trm_pages();
    chipdoc_core::profile::save_raw_ir(
        bundle_dir,
        &chipdoc_core::profile::CachedRawIr {
            metadata: metadata.clone(),
            toc: orig_toc,
            raw_pages: orig_pages,
        },
    )
    .expect("save raw_ir.json");
    let accepted = chipdoc_core::calibrate_bundle(
        bundle_dir,
        chipdoc_core::profile::DocProfile::default(),
        true,
    )
    .expect("calibrate_bundle accept_defaults");
    assert_eq!(
        accepted.sanity.calibration_status,
        chipdoc_core::profile::CalibrationStatus::AgentCalibrated
    );
    assert!(bundle_dir.join("raw_ir.json").exists());

    let mut custom_profile = chipdoc_core::profile::DocProfile {
        vendor_signature: Some("synth_vendor".to_string()),
        ..Default::default()
    };
    custom_profile
        .aliases
        .insert("PORT_IO".to_string(), vec!["GPIO".to_string()]);
    let calibrated = chipdoc_core::calibrate_bundle(bundle_dir, custom_profile, false)
        .expect("re-calibrate_bundle with custom profile");
    assert_eq!(
        calibrated.sanity.calibration_status,
        chipdoc_core::profile::CalibrationStatus::AgentCalibrated
    );
    assert!(bundle_dir.join("raw_ir.json").exists());
    assert!(bundle_dir.join("profile.json").exists());
    assert!(workspace_dir
        .join(".chipdoc")
        .join("profiles")
        .join("synth_vendor.json")
        .exists());

    let alias_reg =
        query_registers_formatted(&resolved, "PORT_IO", 10, true).expect("query via alias");
    assert!(alias_reg.contains("GPIO.DOUT"));

    // 7i. Workspace status scan (with an unconverted PDF present alongside converted bundle)
    fs::write(
        workspace_dir.join("unconverted_errata.pdf"),
        b"%PDF-1.4 stub",
    )
    .expect("write stub pdf");
    let ws_status = scan_workspace_status(workspace_dir);
    assert_eq!(ws_status.bundles.len(), 1);
    assert_eq!(ws_status.bundles[0].metadata.doc_stem, "synth_mcu_trm");
    assert_eq!(ws_status.unconverted_pdfs.len(), 1);
}

#[test]
fn test_observability_and_feature_flags_integration() {
    let temp = TempTestDir::new("observability");
    let metrics_path = temp.path().join("metrics.prom");
    let error_report_path = temp.path().join("error_report.json");

    // 1. Structured logging & sensitive token redaction
    let scrubbed = redact_sensitive(
        "Bearer secret-jwt-123 user@ti.com ghp_token9876543210 AKIAIOSFODNN7EXAMPLE",
    );
    assert!(scrubbed.contains("Bearer [REDACTED]"));
    assert!(scrubbed.contains("[REDACTED_EMAIL]"));
    assert!(scrubbed.contains("[REDACTED_GH_TOKEN]"));
    assert!(scrubbed.contains("[REDACTED_AWS_KEY]"));

    let logger = StructuredLogger::new_buffered(LogLevel::Info, LogFormat::Json)
        .with_trace_id("4bf92f3577b34da6a3ce929d0e0e4736");
    let logged = logger
        .info("chipdoc::it", "Starting conversion for dev@company.com")
        .expect("log message emitted");
    assert!(logged.contains("[REDACTED_EMAIL]"));
    assert_eq!(logger.records().len(), 1);

    // 2. Distributed tracing & metrics registry
    let trace_ctx =
        TraceContext::from_traceparent("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01")
            .expect("parse traceparent");
    let root_span = TraceSpan::start_with_context("convert_pdf", trace_ctx.clone());
    let stage_span = root_span
        .start_stage(PipelineStage::ExtractTables)
        .with_attribute("pages", "3");
    let stage_rec = stage_span.finish_with_duration_ms(4.2);
    let root_rec = root_span.finish_with_duration_ms(15.0);

    let mut metrics = MetricsRegistry::new();
    metrics.record_span(&stage_rec);
    metrics.record_span(&root_rec);
    metrics.inc_counter("chipdoc_pages_converted_total", 3);
    metrics.set_gauge("chipdoc_sanity_score", 100.0);
    metrics
        .export_to_path(&metrics_path)
        .expect("export prometheus metrics");
    let prom_text = fs::read_to_string(&metrics_path).expect("read metrics.prom");
    assert!(prom_text.contains("chipdoc_pages_converted_total 3"));
    assert!(prom_text.contains("extract_tables_duration_ms"));

    // 3. Error tracking & contextual breadcrumbs
    let mut tracker = ErrorTracker::new(16);
    tracker.set_trace_id(&trace_ctx.trace_id);
    tracker.set_stage("pdf_load");
    tracker.add_breadcrumb("pdf_load", "Checking input PDF path", "info");
    let sim_err = ChipdocError::PdfNotFound(PathBuf::from("missing_datasheet.pdf"));
    let envelope = tracker.capture_error(&sim_err);
    assert_eq!(envelope.error_type, "PdfNotFoundError");
    assert_eq!(envelope.breadcrumbs.len(), 1);
    tracker
        .write_report(&envelope, &error_report_path)
        .expect("write error report");
    assert!(error_report_path.exists());

    // 4. Runtime feature flags
    let mut flags = FeatureFlags::new();
    assert!(flags.is_enabled(FeatureFlag::VisualBitboxDedup));
    let unknown = flags.apply_overrides("-visual_bitbox_dedup,+strict_table_grid");
    assert!(unknown.is_empty());
    assert!(!flags.is_enabled(FeatureFlag::VisualBitboxDedup));
    assert!(flags.is_enabled(FeatureFlag::StrictTableGrid));

    // 5. Regression checks for cleaner, registers, and claudeignore idempotency
    assert_eq!(
        chipdoc_core::cleaner::normalize_technical_text("V DDA and V DDIO1 and I DDA and V REF+"),
        "VDDA and VDDIO1 and IDDA and VREF+"
    );
    assert!(chipdoc_core::cleaner::is_boilerplate_line("MS44733V2"));
    assert!(chipdoc_core::cleaner::is_boilerplate_line("MSv40108V1"));
    assert!(chipdoc_core::registers::is_valid_bit_spec("31:0"));
    assert!(chipdoc_core::registers::is_valid_bit_spec("[15:8]"));
    assert!(!chipdoc_core::registers::is_valid_bit_spec("Bits"));
    assert!(!chipdoc_core::registers::is_valid_bit_spec("Description"));
    assert!(!chipdoc_core::registers::is_valid_bit_spec("0x0"));
    assert_eq!(
        chipdoc_core::registers::extract_register_name_from_heading_or_caption(
            "BUS_PRIORITY Register"
        )
        .as_deref(),
        Some("BUS_PRIORITY")
    );
    assert_eq!(
        chipdoc_core::registers::extract_register_name_from_heading_or_caption(
            "Table 4.MPU_RASR Register"
        )
        .as_deref(),
        Some("MPU_RASR")
    );

    let ci_dir = temp.path().join("claude_test_out");
    fs::create_dir_all(&ci_dir).expect("create ci_dir");
    let _ = chipdoc_core::emitter::ensure_claudeignore_entry(&ci_dir).expect("first claudeignore");
    fs::write(
        ci_dir.join(".claudeignore"),
        "# chipdoc generated bundles (prevents prompt cache invalidation)\nold_entry/\n",
    )
    .expect("seed claudeignore");
    let _ = chipdoc_core::emitter::ensure_claudeignore_entry(&ci_dir).expect("second claudeignore");
    let ci_text = fs::read_to_string(ci_dir.join(".claudeignore")).expect("read .claudeignore");
    assert_eq!(
        ci_text
            .lines()
            .filter(|l| l.contains("# chipdoc generated bundles"))
            .count(),
        1
    );
}
