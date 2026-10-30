use chipdoc_core::emitter::{build_section_files, write_agent_bundle};
use chipdoc_core::model::{
    BBox, ConvertConfig, DocMetadata, ExtractedTable, FigureRegion, PageBlock, TocEntry,
};
use chipdoc_core::sanity::{compute_sanity_report, SanityInputs};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static CLI_TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempWorkspace {
    root: PathBuf,
    bundle_dir: PathBuf,
}

impl TempWorkspace {
    #[allow(clippy::too_many_lines)]
    fn create(name: &str) -> Self {
        let id = CLI_TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "chipdoc_cli_it_{}_{}_{}",
            name,
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp workspace");

        let output_root = root.join("output");
        let metadata = DocMetadata {
            file_name: "demo_mcu_datasheet.pdf".to_string(),
            doc_stem: "demo_mcu_datasheet".to_string(),
            source_hash: "0123456789abcdef".to_string(),
            source_size_bytes: 65536,
            title: Some("DEMO-MCU Datasheet and Register Reference".to_string()),
            author: Some("Chipdoc Test Suite".to_string()),
            subject: Some("Microcontroller Datasheet".to_string()),
            keywords: Some("DEMO-MCU, GPIO, Memory Map, PA27".to_string()),
            creator: Some("chipdoc-cli-test".to_string()),
            producer: Some("chipdoc-cli-test".to_string()),
            total_pages: 2,
            converted_pages: 2,
        };

        let toc = vec![
            TocEntry {
                id: "01".to_string(),
                level: 0,
                title: "1 Memory Map and Pinout".to_string(),
                start_page: 1,
                end_page: 1,
                slug: "01-1-memory-map-and-pinout".to_string(),
            },
            TocEntry {
                id: "02".to_string(),
                level: 0,
                title: "2 General-Purpose Input/Output (GPIO)".to_string(),
                start_page: 2,
                end_page: 2,
                slug: "02-2-general-purpose-input-output-gpio".to_string(),
            },
        ];

        let mem_table = ExtractedTable {
            id: "table-1-1".to_string(),
            caption: Some("Table 1-1. System Memory Map".to_string()),
            page_start: 1,
            page_end: 1,
            bbox: BBox::new(60.0, 160.0, 520.0, 240.0),
            headers: vec![
                "Region".to_string(),
                "Start".to_string(),
                "Pin".to_string(),
                "Description".to_string(),
            ],
            rows: vec![
                vec![
                    "FLASH_ROM".to_string(),
                    "0x00000000".to_string(),
                    "PA27".to_string(),
                    "Main program flash memory".to_string(),
                ],
                vec![
                    "SRAM_MAIN".to_string(),
                    "0x20000000".to_string(),
                    "PA10".to_string(),
                    "On-chip parity SRAM".to_string(),
                ],
            ],
            section_file: String::new(),
            line_number: 0,
        };

        let fig = FigureRegion {
            id: "fig-1-1".to_string(),
            caption: "Figure 1-1. Clock Tree Architecture".to_string(),
            page_number: 1,
            bbox: BBox::new(80.0, 260.0, 480.0, 360.0),
            image_rel_path: Some("assets/figures/p001-figure-1-1-clock-tree.png".to_string()),
            section_file: String::new(),
            line_number: 0,
        };

        let reg_table = ExtractedTable {
            id: "table-2-1".to_string(),
            caption: Some("Table 2-1. FSUB_0 Field Descriptions".to_string()),
            page_start: 2,
            page_end: 2,
            bbox: BBox::new(60.0, 180.0, 520.0, 260.0),
            headers: vec![
                "Bit".to_string(),
                "Field".to_string(),
                "Type".to_string(),
                "Reset".to_string(),
                "Description".to_string(),
            ],
            rows: vec![
                vec![
                    "31-4".to_string(),
                    "RESERVED".to_string(),
                    "RO".to_string(),
                    "0h".to_string(),
                    "Reserved bits".to_string(),
                ],
                vec![
                    "3-0".to_string(),
                    "CHANID".to_string(),
                    "R/W".to_string(),
                    "0h".to_string(),
                    "Subscriber channel identifier for event routing".to_string(),
                ],
            ],
            section_file: String::new(),
            line_number: 0,
        };

        let blocks = vec![
            PageBlock::Heading {
                level: 1,
                text: "1 Memory Map and Pinout".to_string(),
                page: 1,
                y0: 70.0,
            },
            PageBlock::Paragraph {
                text: "Pin PA27 provides the primary SWD_CLK and boot configuration interface."
                    .to_string(),
                page: 1,
                y0: 100.0,
            },
            PageBlock::Table {
                table: mem_table,
                y0: 160.0,
            },
            PageBlock::Figure {
                figure: fig,
                y0: 260.0,
            },
            PageBlock::Heading {
                level: 1,
                text: "2 General-Purpose Input/Output (GPIO)".to_string(),
                page: 2,
                y0: 70.0,
            },
            PageBlock::RegisterHeading {
                section_num: "2.1.1".to_string(),
                peripheral: "GPIO".to_string(),
                register: "FSUB_0".to_string(),
                offset: "400h".to_string(),
                reset: "00000000h".to_string(),
                description: None,
                page: 2,
                y0: 110.0,
            },
            PageBlock::BitMapSummary {
                summary: "> **Bit Map**: `[31-4] RESERVED (RO, 0h)` | `[3-0] CHANID (R/W, 0h)`"
                    .to_string(),
                page: 2,
                y0: 150.0,
            },
            PageBlock::Table {
                table: reg_table,
                y0: 180.0,
            },
        ];

        let indexes = build_section_files(&toc, &blocks, &metadata);
        let sanity = compute_sanity_report(
            &indexes,
            SanityInputs {
                elapsed_ms: 8,
                total_pages: 2,
                converted_pages: 2,
                multi_page_tables_stitched: 0,
                visual_bitboxes_deduplicated: 1,
                figures_detected: 1,
                figures_rendered: 0,
                figure_text_spans_suppressed: 2,
                header_footer_spans_stripped: 4,
            },
        );

        let mut cfg = ConvertConfig::new(root.join("demo_mcu_datasheet.pdf"), output_root);
        cfg.render_figures = false;
        cfg.update_claudeignore = false;

        let bundle =
            write_agent_bundle(&cfg, &metadata, &toc, &indexes, &sanity).expect("write bundle");

        // Also create an unconverted PDF stub in the workspace to verify `status` pending PDF reporting
        fs::write(root.join("pending_appnote.pdf"), b"%PDF-1.4 stub").expect("write stub pdf");

        Self {
            root,
            bundle_dir: bundle.bundle_dir,
        }
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn bundle_dir(&self) -> &Path {
        &self.bundle_dir
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn resolve_chipdoc_exe() -> PathBuf {
    if let Ok(exe) = std::env::var("CARGO_BIN_EXE_chipdoc") {
        let path = PathBuf::from(exe);
        if path.exists() {
            return path;
        }
    }
    let compile_time = PathBuf::from(env!("CARGO_BIN_EXE_chipdoc"));
    if compile_time.exists() {
        return compile_time;
    }
    if let Ok(current) = std::env::current_exe() {
        let bin_name = if cfg!(windows) {
            "chipdoc.exe"
        } else {
            "chipdoc"
        };
        if let Some(profile_dir) = current.parent().and_then(Path::parent) {
            let candidate = profile_dir.join(bin_name);
            if candidate.exists() {
                return candidate;
            }
        }
    }
    compile_time
}

fn run_chipdoc(args: &[&str]) -> String {
    let exe = resolve_chipdoc_exe();
    let output = Command::new(&exe)
        .args(args)
        .output()
        .expect("failed to execute chipdoc binary");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "chipdoc {:?} exited with {:?}\nstdout:\n{}\nstderr:\n{}",
        args,
        output.status.code(),
        stdout,
        stderr
    );
    stdout
}

#[test]
fn test_cli_help_and_version() {
    let help_out = run_chipdoc(&["--help"]);
    assert!(help_out.contains("Agent Document Intelligence CLI"));
    assert!(help_out.contains("convert"));
    assert!(help_out.contains("reg"));
    assert!(help_out.contains("table"));
    assert!(help_out.contains("xref"));

    let version_out = run_chipdoc(&["--version"]);
    assert!(version_out.contains("chipdoc"));
}

#[test]
fn test_cli_end_to_end_subcommands() {
    let ws = TempWorkspace::create("subcommands");
    let ws_str = ws.root().to_str().expect("utf8 workspace path");
    let bundle_str = ws.bundle_dir().to_str().expect("utf8 bundle path");

    // 1. status & status --compact
    let status_out = run_chipdoc(&["status", ws_str]);
    assert!(status_out.contains("demo_mcu_datasheet"));
    assert!(status_out.contains("pending_appnote.pdf"));

    let status_compact = run_chipdoc(&["status", ws_str, "--compact"]);
    assert!(status_compact.contains("chipdoc bundles ready:"));
    assert!(status_compact.contains("demo_mcu_datasheet"));
    assert!(status_compact.contains("unconverted PDFs"));

    // 2. reg <bundle_dir> <query> & reg <bundle_dir> 0x400 --compact
    let reg_name_out = run_chipdoc(&["reg", bundle_str, "FSUB_0"]);
    assert!(reg_name_out.contains("GPIO.FSUB_0"));
    assert!(reg_name_out.contains("Offset: 400h (0x400)"));
    assert!(reg_name_out.contains("CHANID"));

    let reg_hex_compact = run_chipdoc(&["reg", bundle_str, "0x400", "--compact"]);
    assert!(reg_hex_compact.contains("GPIO.FSUB_0"));
    assert!(reg_hex_compact.contains("CHANID"));

    // 3. table <bundle_dir> <query> --show
    let table_out = run_chipdoc(&["table", bundle_str, "Memory Map", "--show"]);
    assert!(table_out.contains("table-1-1"));
    assert!(table_out.contains("Table 1-1. System Memory Map"));
    assert!(table_out.contains("FLASH_ROM"));
    assert!(table_out.contains("PA27"));

    // 4. section <bundle_dir> <query>
    let section_out = run_chipdoc(&["section", bundle_str, "GPIO"]);
    assert!(section_out.contains("General-Purpose Input/Output (GPIO)"));
    assert!(section_out.contains("[GPIO.FSUB_0]"));

    // 5. page <bundle_dir> 1
    let page_out = run_chipdoc(&["page", bundle_str, "1"]);
    assert!(page_out.contains("1 Memory Map and Pinout"));
    assert!(page_out.contains("PA27"));

    // 6. xref <bundle_dir> <symbol>
    let xref_out = run_chipdoc(&["xref", bundle_str, "PA27"]);
    assert!(xref_out.contains("Cross-Reference Graph"));
    assert!(xref_out.contains("PA27"));
    assert!(xref_out.contains("table_row"));

    // 7. figure <bundle_dir> <query>
    let fig_out = run_chipdoc(&["figure", bundle_str, "Clock Tree"]);
    assert!(fig_out.contains("fig-1-1"));
    assert!(fig_out.contains("Figure 1-1. Clock Tree Architecture"));

    // 8. search <bundle_dir> <pattern> --compact
    let search_out = run_chipdoc(&["search", bundle_str, "CHANID", "--compact"]);
    assert!(search_out.contains("registers.tsv"));
    assert!(search_out.contains("CHANID"));

    // 9. table --row-filter, multi-symbol reg/xref batch queries, and calibrate subcommand
    let filtered_table_out = run_chipdoc(&[
        "table",
        bundle_str,
        "Memory Map",
        "--show",
        "--row-filter",
        "PA27",
    ]);
    assert!(filtered_table_out.contains("PA27"));
    assert!(!filtered_table_out.contains("PA10"));
    assert!(filtered_table_out.contains("Showing 1 of 2 rows matching 'PA27'"));

    let batch_xref_out = run_chipdoc(&["xref", bundle_str, "PA27, PA10"]);
    assert!(batch_xref_out.contains("PA27"));
    assert!(batch_xref_out.contains("PA10"));

    let calibrate_out = run_chipdoc(&[
        "--features",
        "-visual_bitbox_dedup,+strict_table_grid",
        "--log-format",
        "json",
        "calibrate",
        bundle_str,
        "--profile-json",
        r#"{"vendor_signature":"demo_vendor","aliases":{"EVENT_BUS":["FSUB_0"]}}"#,
    ]);
    assert!(calibrate_out.contains("[calibrated]"));

    let alias_reg_out = run_chipdoc(&["reg", bundle_str, "EVENT_BUS"]);
    assert!(alias_reg_out.contains("GPIO.FSUB_0"));

    let status_after_cal = run_chipdoc(&[
        "--features",
        "-visual_bitbox_dedup",
        "status",
        ws_str,
        "--compact",
    ]);
    assert!(status_after_cal.contains("[calibrated]"));
}
