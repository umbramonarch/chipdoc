use anyhow::{Context, Result};
use chipdoc_core::features::FeatureFlags;
use chipdoc_core::logging::{init_global_logger, LogFormat};
use chipdoc_core::model::ConvertConfig;
use chipdoc_core::pdf_loader::parse_page_range_expr;
use chipdoc_core::profile::{load_calibration_probe, CalibrationStatus, DocProfile};
use chipdoc_core::query::{
    parallel_bundle_search, query_figures_formatted, query_pages_formatted,
    query_registers_formatted, query_sections_formatted, query_tables_formatted_with_filter,
    query_xref_formatted, resolve_bundles, scan_workspace_status,
};
use chipdoc_core::{calibrate_bundle_with_features, convert_pdf, inspect_pdf};
use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};

#[derive(Debug, Parser)]
#[command(
    name = "chipdoc",
    version,
    about = "Agent Document Intelligence CLI: convert, index, and query technical PDFs (datasheets, TRMs, errata)"
)]
struct Cli {
    /// Optional directory containing pdfium.dll / libpdfium.so / libpdfium.dylib
    #[arg(long, global = true)]
    pdfium_dir: Option<PathBuf>,

    /// Runtime feature flag overrides (e.g. `+strict_table_grid,-visual_bitbox_dedup`)
    #[arg(long, global = true, allow_hyphen_values = true)]
    features: Option<String>,

    /// Structured log output format (`compact`, `json`, or `kv`)
    #[arg(long, global = true)]
    log_format: Option<String>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Convert one or more PDF files into Hierarchical Agent Documentation Bundles
    Convert {
        /// Input PDF file path(s)
        #[arg(required = true)]
        inputs: Vec<PathBuf>,

        /// Output root directory (each PDF creates `<out>/<pdf_stem>/`)
        #[arg(short, long, default_value = "output")]
        out: PathBuf,

        /// Optional 1-based page range filter (e.g. `1-20,41,562-565`)
        #[arg(long)]
        pages: Option<String>,

        /// Also emit a single merged `<pdf_stem>.md` file alongside `sections/*.md`
        #[arg(long)]
        single_file: bool,

        /// Skip rendering cropped figure PNGs to `assets/figures/`
        #[arg(long)]
        no_figures: bool,

        /// Index figure bounding boxes in `figures.tsv` immediately and defer PNG rasterization until requested
        #[arg(long)]
        lazy_figures: bool,

        /// Force reconversion even when an up-to-date bundle already exists in `<out>`
        #[arg(long)]
        force: bool,

        /// Do not automatically add `<out>/` to `.claudeignore`
        #[arg(long)]
        no_claudeignore: bool,

        /// DPI resolution for rendering cropped figure PNGs
        #[arg(long, default_value_t = 200.0)]
        dpi: f32,
    },

    /// Ensure one or more PDFs are converted and cached (fast no-op if up to date)
    Ensure {
        /// Input PDF file path(s)
        #[arg(required = true)]
        inputs: Vec<PathBuf>,

        /// Output root directory
        #[arg(short, long, default_value = "output")]
        out: PathBuf,

        /// Defer figure PNG rendering until requested via `chipdoc figure --render`
        #[arg(long)]
        lazy_figures: bool,
    },

    /// Inspect calibration diagnostics or apply a DocProfile to rebuild a bundle from cached IR in <150ms
    Calibrate {
        /// Target bundle directory (e.g. `output/<stem>`)
        bundle: PathBuf,

        /// Display the compact calibration diagnostic probe
        #[arg(long)]
        show_probe: bool,

        /// Inline JSON `DocProfile` string to apply
        #[arg(long)]
        profile_json: Option<String>,

        /// Path to a JSON `DocProfile` file to apply
        #[arg(long)]
        profile_file: Option<PathBuf>,

        /// Accept current default extraction as verified without custom rules
        #[arg(long)]
        accept_defaults: bool,
    },

    /// Show converted bundles and unconverted PDFs in the workspace
    Status {
        /// Workspace or output directory to scan
        #[arg(default_value = ".")]
        workspace: PathBuf,

        /// Emit a single-block compact summary (ideal for SessionStart hooks)
        #[arg(long)]
        compact: bool,
    },

    /// Inspect a PDF's metadata, Table of Contents, and geometric object counts
    Inspect {
        /// Input PDF file path
        input: PathBuf,

        /// Optional 1-based page range filter (e.g. `1-10`)
        #[arg(long)]
        pages: Option<String>,

        /// Maximum TOC entries to display
        #[arg(long, default_value_t = 40)]
        max_toc: usize,
    },

    /// Look up registers and bitfields by name (`FSUB_0`, `GPIO.FSUB_0`), bitfield, or hex offset (`0x400`, `400h`)
    Reg {
        /// Either `<query>` (searches all bundles in `./output`) or `<bundle_dir>` followed by `<query>`
        arg1: String,

        /// Optional `<query>` when `arg1` is a bundle path
        arg2: Option<String>,

        /// Explicit bundle or root directory to search
        #[arg(short, long)]
        bundle: Option<PathBuf>,

        /// Maximum register cards to return
        #[arg(short, long, default_value_t = 10)]
        limit: usize,

        /// Truncate long bitfield descriptions for minimal token usage
        #[arg(long)]
        compact: bool,
    },

    /// Search tables by caption, column, or ID and optionally display the Markdown table inline
    Table {
        /// Either `<query>` or `<bundle_dir>` followed by `<query>`
        arg1: String,

        /// Optional `<query>` when `arg1` is a bundle path
        arg2: Option<String>,

        /// Explicit bundle or root directory to search
        #[arg(short, long)]
        bundle: Option<PathBuf>,

        /// Print the reconstructed Markdown table rows inline
        #[arg(long)]
        show: bool,

        /// Maximum rows to display per inline Markdown table
        #[arg(long, default_value_t = 35)]
        max_rows: usize,

        /// Filter displayed table rows by case-insensitive substring or regex pattern
        #[arg(long)]
        row_filter: Option<String>,

        /// Maximum matching tables to list
        #[arg(short, long, default_value_t = 15)]
        limit: usize,
    },

    /// List or read chapter/section shards by section number (`10.3`), slug (`gpio`), or keyword
    Section {
        /// Optional `<query>` or `<bundle_dir>` followed by `<query>`
        #[arg(default_value = "")]
        arg1: String,

        /// Optional `<query>` when `arg1` is a bundle path
        arg2: Option<String>,

        /// Explicit bundle or root directory to search
        #[arg(short, long)]
        bundle: Option<PathBuf>,

        /// Maximum Markdown lines to preview when a section matches (0 = list metadata only)
        #[arg(long, default_value_t = 100)]
        max_lines: usize,
    },

    /// Extract Markdown blocks corresponding to 1-based original PDF page numbers (e.g. `564` or `564-565`)
    Page {
        /// Either `<page_expr>` (if only 1 bundle exists) or `<bundle_dir>` followed by `<page_expr>`
        arg1: String,

        /// Optional `<page_expr>` when `arg1` is a bundle path
        arg2: Option<String>,

        /// Explicit bundle directory
        #[arg(short, long)]
        bundle: Option<PathBuf>,

        /// Maximum lines to print
        #[arg(long, default_value_t = 120)]
        max_lines: usize,
    },

    /// Traverse the Hardware Cross-Reference Graph (`index/xref.tsv`) for a peripheral, register, pin, or symbol
    #[command(visible_alias = "explain")]
    Xref {
        /// Either `<symbol>` or `<bundle_dir>` followed by `<symbol>`
        arg1: String,

        /// Optional `<symbol>` when `arg1` is a bundle path
        arg2: Option<String>,

        /// Explicit bundle or root directory to search
        #[arg(short, long)]
        bundle: Option<PathBuf>,

        /// Maximum cross-reference edges to print per bundle
        #[arg(short, long, default_value_t = 30)]
        limit: usize,
    },

    /// Search detected figures and optionally render cropped PNGs on demand (`--render <pdf>`)
    Figure {
        /// Either `<query>` or `<bundle_dir>` followed by `<query>`
        #[arg(default_value = "")]
        arg1: String,

        /// Optional `<query>` when `arg1` is a bundle path
        arg2: Option<String>,

        /// Explicit bundle or root directory to search
        #[arg(short, long)]
        bundle: Option<PathBuf>,

        /// Source PDF path to render cropped PNGs on demand (when converted with `--lazy-figures`)
        #[arg(long)]
        render: Option<PathBuf>,

        /// DPI resolution for on-demand figure rendering
        #[arg(long, default_value_t = 200.0)]
        dpi: f32,

        /// Maximum figures to list
        #[arg(short, long, default_value_t = 25)]
        limit: usize,
    },

    /// Parallel SIMD + Regex search across one or all generated Agent Documentation Bundles
    Search {
        /// Either `<pattern>` (searches `./output`) or `<bundle_or_root_dir>` followed by `<pattern>`
        arg1: String,

        /// Optional `<pattern>` when `arg1` is a bundle or root directory
        arg2: Option<String>,

        /// Explicit bundle or root directory to search
        #[arg(short, long)]
        bundle: Option<PathBuf>,

        /// Filter search target (`all`, `registers`, `tables`, `figures`, `xref`, `sections`)
        #[arg(short, long, default_value = "all")]
        kind: String,

        /// Case-insensitive matching
        #[arg(short, long)]
        ignore_case: bool,

        /// Maximum matches to print per category
        #[arg(short, long, default_value_t = 25)]
        limit: usize,

        /// Truncate long lines for minimal token usage
        #[arg(long)]
        compact: bool,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Some(ref fmt) = cli.log_format {
        std::env::set_var("CHIPDOC_LOG_FORMAT", fmt);
    }
    let logger = init_global_logger();
    let active_flags = FeatureFlags::from_env_and_overrides(cli.features.as_deref());
    let resolved_format = cli
        .log_format
        .as_deref()
        .map(LogFormat::from_str_lossy)
        .unwrap_or_else(|| logger.format());
    log::debug!(
        target: "chipdoc::cli",
        "Initialized CLI (log_format={}, features={:?})",
        resolved_format,
        active_flags.as_map()
    );

    match cli.command {
        Commands::Convert {
            inputs,
            out,
            pages,
            single_file,
            no_figures,
            lazy_figures,
            force,
            no_claudeignore,
            dpi,
        } => {
            let page_filter = match pages {
                Some(ref expr) => Some(parse_page_range_expr(expr)?),
                None => None,
            };

            for input_pdf in inputs {
                println!("==> Converting '{}' ...", input_pdf.display());
                let cfg = ConvertConfig {
                    input_pdf: input_pdf.clone(),
                    output_root: out.clone(),
                    page_filter: page_filter.clone(),
                    single_file,
                    render_figures: !no_figures,
                    lazy_figures,
                    force,
                    update_claudeignore: !no_claudeignore,
                    figure_dpi: dpi,
                    pdfium_lib_dir: cli.pdfium_dir.clone(),
                    feature_overrides: cli.features.clone(),
                };

                let bundle = convert_pdf(&cfg)
                    .with_context(|| format!("Failed to convert '{}'", input_pdf.display()))?;

                print_conversion_summary(&bundle);
            }
        }

        Commands::Ensure {
            inputs,
            out,
            lazy_figures,
        } => {
            handle_ensure(
                &inputs,
                &out,
                lazy_figures,
                cli.pdfium_dir.clone(),
                cli.features.clone(),
            )?;
        }

        Commands::Calibrate {
            bundle,
            show_probe,
            profile_json,
            profile_file,
            accept_defaults,
        } => {
            handle_calibrate(
                &bundle,
                show_probe,
                profile_json.as_deref(),
                profile_file.as_deref(),
                accept_defaults,
                cli.features.as_deref(),
            )?;
        }

        Commands::Status { workspace, compact } => {
            handle_status(&workspace, compact);
        }

        Commands::Inspect {
            input,
            pages,
            max_toc,
        } => {
            handle_inspect(&input, pages.as_deref(), max_toc, cli.pdfium_dir.as_deref())?;
        }

        Commands::Reg {
            arg1,
            arg2,
            bundle,
            limit,
            compact,
        } => {
            let (bundles, query) =
                resolve_target_and_query(&arg1, arg2.as_deref(), bundle.as_deref())?;
            let out = query_registers_formatted(&bundles, &query, limit, compact)?;
            print!("{out}");
        }

        Commands::Table {
            arg1,
            arg2,
            bundle,
            show,
            max_rows,
            row_filter,
            limit,
        } => {
            let (bundles, query) =
                resolve_target_and_query(&arg1, arg2.as_deref(), bundle.as_deref())?;
            let out = query_tables_formatted_with_filter(
                &bundles,
                &query,
                show,
                max_rows,
                limit,
                row_filter.as_deref(),
            )?;
            print!("{out}");
        }

        Commands::Section {
            arg1,
            arg2,
            bundle,
            max_lines,
        } => {
            let (bundles, query) =
                resolve_target_and_query(&arg1, arg2.as_deref(), bundle.as_deref())?;
            let out = query_sections_formatted(&bundles, &query, max_lines)?;
            print!("{out}");
        }

        Commands::Page {
            arg1,
            arg2,
            bundle,
            max_lines,
        } => {
            let (bundles, page_expr) =
                resolve_target_and_query(&arg1, arg2.as_deref(), bundle.as_deref())?;
            handle_page_query(&bundles, &page_expr, max_lines)?;
        }

        Commands::Xref {
            arg1,
            arg2,
            bundle,
            limit,
        } => {
            let (bundles, symbol) =
                resolve_target_and_query(&arg1, arg2.as_deref(), bundle.as_deref())?;
            let out = query_xref_formatted(&bundles, &symbol, limit)?;
            print!("{out}");
        }

        Commands::Figure {
            arg1,
            arg2,
            bundle,
            render,
            dpi,
            limit,
        } => {
            let (bundles, query) =
                resolve_target_and_query(&arg1, arg2.as_deref(), bundle.as_deref())?;
            let out = query_figures_formatted(
                &bundles,
                &query,
                render.as_deref(),
                dpi,
                cli.pdfium_dir.as_deref(),
                limit,
            )?;
            print!("{out}");
        }

        Commands::Search {
            arg1,
            arg2,
            bundle,
            kind,
            ignore_case,
            limit,
            compact,
        } => {
            let (bundles, pattern) =
                resolve_target_and_query(&arg1, arg2.as_deref(), bundle.as_deref())?;
            let out =
                parallel_bundle_search(&bundles, &pattern, &kind, ignore_case, limit, compact)?;
            print!("{out}");
        }
    }

    Ok(())
}

fn handle_ensure(
    inputs: &[PathBuf],
    out: &Path,
    lazy_figures: bool,
    pdfium_dir: Option<PathBuf>,
    features: Option<String>,
) -> Result<()> {
    for input_pdf in inputs {
        let mut cfg = ConvertConfig::new(input_pdf.clone(), out.to_path_buf());
        cfg.lazy_figures = lazy_figures;
        cfg.pdfium_lib_dir = pdfium_dir.clone();
        cfg.feature_overrides = features.clone();

        let bundle = convert_pdf(&cfg)
            .with_context(|| format!("Failed to ensure '{}'", input_pdf.display()))?;
        let mode_tag = if bundle.sanity.cache_hit {
            "cached"
        } else {
            "converted"
        };
        let cal_tag = bundle.sanity.calibration_status.as_tag();
        println!(
            "[{mode_tag}, {cal_tag}] {} -> {} ({} pp, {} regs, {} tables, {} xrefs in {}ms)",
            input_pdf.display(),
            bundle.bundle_dir.display(),
            bundle.sanity.converted_pages,
            bundle.sanity.registers_indexed,
            bundle.sanity.tables_extracted,
            bundle.sanity.xrefs_indexed,
            bundle.sanity.elapsed_ms,
        );
        if !bundle.sanity.cache_hit
            && bundle.sanity.calibration_status == CalibrationStatus::NeedsCalibration
        {
            if let Some(probe) = load_calibration_probe(&bundle.bundle_dir) {
                print!("{}", probe.format_compact());
            }
        }
    }
    Ok(())
}

fn handle_calibrate(
    bundle_arg: &Path,
    show_probe: bool,
    profile_json: Option<&str>,
    profile_file: Option<&Path>,
    accept_defaults: bool,
    feature_overrides: Option<&str>,
) -> Result<()> {
    let resolved = resolve_bundles(bundle_arg)?;
    let bundle_dir = resolved
        .first()
        .context("No bundle directory resolved for calibrate")?;

    if show_probe || (profile_json.is_none() && profile_file.is_none() && !accept_defaults) {
        if let Some(probe) = load_calibration_probe(bundle_dir) {
            print!("{}", probe.format_compact());
        } else {
            println!(
                "[calibrated] Bundle `{}` has no pending calibration probe.",
                bundle_dir.display()
            );
        }
        return Ok(());
    }

    let profile: DocProfile = if let Some(json_str) = profile_json {
        serde_json::from_str(json_str).context("Invalid --profile-json payload")?
    } else if let Some(file_path) = profile_file {
        let raw = std::fs::read_to_string(file_path)
            .with_context(|| format!("Failed to read profile file '{}'", file_path.display()))?;
        serde_json::from_str(&raw).context("Invalid JSON in --profile-file")?
    } else {
        DocProfile::default()
    };

    let updated =
        calibrate_bundle_with_features(bundle_dir, profile, accept_defaults, feature_overrides)?;
    println!(
        "[calibrated] {} ({} pp, {} regs / {} bitfields, {} tables, {} xrefs in {}ms)",
        updated.bundle_dir.display(),
        updated.sanity.converted_pages,
        updated.sanity.registers_indexed,
        updated.sanity.bitfields_indexed,
        updated.sanity.tables_extracted,
        updated.sanity.xrefs_indexed,
        updated.sanity.elapsed_ms,
    );
    Ok(())
}

fn handle_status(workspace: &Path, compact: bool) {
    let st = scan_workspace_status(workspace);
    if compact {
        if st.bundles.is_empty() && st.unconverted_pdfs.is_empty() {
            return;
        }
        if !st.bundles.is_empty() {
            let items: Vec<String> = st
                .bundles
                .iter()
                .map(|b| {
                    format!(
                        "`{}` [{}] ({}pp, {} regs, {} tables)",
                        b.bundle_dir.display(),
                        b.sanity.calibration_status.as_tag(),
                        b.metadata.converted_pages,
                        b.sanity.registers_indexed,
                        b.sanity.tables_extracted
                    )
                })
                .collect();
            println!("chipdoc bundles ready: {}", items.join(", "));
        }
        if !st.unconverted_pdfs.is_empty() {
            let pdfs: Vec<String> = st
                .unconverted_pdfs
                .iter()
                .map(|p| format!("`{}`", p.display()))
                .collect();
            println!(
                "unconverted PDFs (run `chipdoc ensure <pdf>` before reading): {}",
                pdfs.join(", ")
            );
        }
        println!("Prefer 1-turn CLI queries: `chipdoc reg <name|hex>`, `chipdoc table <q> --show`, `chipdoc xref <sym>`, `chipdoc page <N>`.");
        return;
    }

    println!("=== chipdoc Workspace Status ({}) ===", workspace.display());
    if st.bundles.is_empty() {
        println!("Converted Bundles : (none)");
    } else {
        println!("Converted Bundles ({}):", st.bundles.len());
        for b in &st.bundles {
            println!(
                "  [ready, {}] {:<28} | {:>4} pp | {:>4} regs ({:>5} bitfields) | {:>4} tables | {:>5} xrefs | {}",
                b.sanity.calibration_status.as_tag(),
                b.metadata.doc_stem,
                b.metadata.converted_pages,
                b.sanity.registers_indexed,
                b.sanity.bitfields_indexed,
                b.sanity.tables_extracted,
                b.sanity.xrefs_indexed,
                b.bundle_dir.display()
            );
        }
    }
    if !st.unconverted_pdfs.is_empty() {
        println!("\nUnconverted PDFs ({}):", st.unconverted_pdfs.len());
        for p in &st.unconverted_pdfs {
            println!(
                "  [pending] {} (run `chipdoc ensure \"{}\"`)",
                p.display(),
                p.display()
            );
        }
    }
}

fn handle_inspect(
    input: &Path,
    pages: Option<&str>,
    max_toc: usize,
    pdfium_dir: Option<&Path>,
) -> Result<()> {
    let page_filter = match pages {
        Some(expr) => Some(parse_page_range_expr(expr)?),
        None => None,
    };
    let info = inspect_pdf(input, page_filter.as_deref(), pdfium_dir)?;

    println!("=== PDF Inspection: {} ===", info.metadata.file_name);
    println!(
        "Title          : {}",
        info.metadata.title.as_deref().unwrap_or("-")
    );
    println!(
        "Author         : {}",
        info.metadata.author.as_deref().unwrap_or("-")
    );
    println!(
        "Subject        : {}",
        info.metadata.subject.as_deref().unwrap_or("-")
    );
    println!(
        "Keywords       : {}",
        info.metadata.keywords.as_deref().unwrap_or("-")
    );
    println!(
        "Fingerprint    : {} ({} bytes)",
        info.metadata.source_hash, info.metadata.source_size_bytes
    );
    println!(
        "Pages          : {} (inspected {})",
        info.metadata.total_pages, info.metadata.converted_pages
    );
    println!("Text Spans     : {}", info.total_spans);
    println!("Grid Segments  : {}", info.total_grid_segments);
    println!("Vector Boxes   : {}", info.total_graphics);
    println!("Raster Images  : {}", info.total_images);
    println!("TOC Bookmarks  : {}", info.toc.len());

    for entry in info.toc.iter().take(max_toc) {
        let indent = "  ".repeat(entry.level);
        println!(
            "  {indent}- {} (pp. {}-{})",
            entry.title, entry.start_page, entry.end_page
        );
    }
    if info.toc.len() > max_toc {
        println!("  ... ({} more bookmarks)", info.toc.len() - max_toc);
    }
    Ok(())
}

fn handle_page_query(bundles: &[PathBuf], page_expr: &str, max_lines: usize) -> Result<()> {
    if bundles.is_empty() {
        anyhow::bail!("No converted bundle found for page lookup");
    }
    let multi = bundles.len() > 1;
    let mut matched_outputs = Vec::new();
    for b in bundles {
        let out = query_pages_formatted(b, page_expr, max_lines)?;
        if !out.starts_with("No converted section covers page(s)") {
            if multi {
                let bname = b.file_name().and_then(|s| s.to_str()).unwrap_or("bundle");
                matched_outputs.push(format!("=== Bundle: {bname} ===\n{out}"));
            } else {
                matched_outputs.push(out);
            }
        }
    }
    if matched_outputs.is_empty() {
        println!("No converted section covers page(s) '{page_expr}'.");
    } else {
        for out in matched_outputs {
            print!("{out}");
        }
    }
    Ok(())
}

/// Supports both `chipdoc <cmd> <bundle_dir> <query>` and `chipdoc <cmd> <query> [-b <bundle_dir>]`.
fn resolve_target_and_query(
    arg1: &str,
    arg2: Option<&str>,
    explicit_bundle: Option<&Path>,
) -> Result<(Vec<PathBuf>, String)> {
    if let Some(b) = explicit_bundle {
        let bundles = resolve_bundles(b)?;
        return Ok((bundles, arg1.to_string()));
    }
    if let Some(q) = arg2 {
        let bundles = resolve_bundles(Path::new(arg1))?;
        return Ok((bundles, q.to_string()));
    }
    // Single positional argument: check if arg1 itself is a bundle directory (for `section` / `figure` listing)
    let p1 = Path::new(arg1);
    if !arg1.is_empty()
        && p1.is_dir()
        && (p1.join("meta.json").exists() || resolve_bundles(p1).is_ok())
    {
        let bundles = resolve_bundles(p1)?;
        return Ok((bundles, String::new()));
    }
    let bundles = resolve_bundles(Path::new("."))?;
    Ok((bundles, arg1.to_string()))
}

fn print_conversion_summary(bundle: &chipdoc_core::model::ConversionBundle) {
    let s = &bundle.sanity;
    let mode_tag = if s.cache_hit {
        "cached hit"
    } else {
        "converted"
    };
    println!(
        "    [ok] Bundle      : {} ({mode_tag})",
        bundle.bundle_dir.display()
    );
    println!("    [ok] Master Index: {}", bundle.index_md_path.display());
    println!(
        "    [ok] Pages       : {}/{} in {:.2}s ({} sections)",
        s.converted_pages,
        s.total_pages,
        (s.elapsed_ms as f64) / 1000.0,
        s.section_files_count
    );
    println!(
        "    [ok] Tables      : {} extracted ({} multi-page continuations stitched)",
        s.tables_extracted, s.multi_page_tables_stitched
    );
    println!(
        "    [ok] Registers   : {} registers / {} bitfields indexed ({} visual bit-boxes deduplicated)",
        s.registers_indexed, s.bitfields_indexed, s.visual_bitboxes_deduplicated
    );
    println!(
        "    [ok] Cross-Refs  : {} hardware symbols linked in index/xref.tsv",
        s.xrefs_indexed
    );
    println!(
        "    [ok] Figures     : {} detected / {} PNGs rendered ({} floating diagram spans suppressed)",
        s.figures_detected, s.figures_rendered, s.figure_text_spans_suppressed
    );
    println!(
        "    [ok] Sanity      : {}/100 (~{} tokens, {} header/footer spans stripped)",
        s.sanity_score, s.estimated_tokens, s.header_footer_spans_stripped
    );
}
