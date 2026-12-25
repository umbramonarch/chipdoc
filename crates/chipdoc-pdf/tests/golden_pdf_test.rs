use chipdoc_contracts::{
    merge_sources, CalibrationVerdict, DataSource, MergeInput, OnWrite, SwAccess,
};
use chipdoc_pdf::extract_pdf_device;
use chipdoc_pdf::golden_gen::build_golden_datasheet_pdf;
use chipdoc_svd::parse_svd_xml;
use serde::Deserialize;
use std::fs;
use std::path::PathBuf;

#[derive(Deserialize)]
struct GoldenExpected {
    device_id: String,
    verdict: String,
    min_score: u8,
    expected_register: String,
    expected_offset: u64,
    expected_woclr_field: String,
    expected_pins: Vec<String>,
    expected_electrical_symbols: Vec<String>,
    expected_errata_count: usize,
}

fn locate_pdfium_bin_dir() -> Option<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_bin = manifest_dir.parent()?.parent()?.join("bin");
    let has_lib = repo_bin.join("pdfium.dll").is_file()
        || repo_bin.join("libpdfium.so").is_file()
        || repo_bin.join("libpdfium.dylib").is_file();
    if has_lib {
        return Some(repo_bin);
    }
    std::env::var_os("PDFIUM_DYNAMIC_LIB_PATH").map(PathBuf::from)
}

#[test]
fn test_real_pdf_golden_fixture_matches_committed_contract(
) -> Result<(), Box<dyn std::error::Error>> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let fixture_dir = manifest_dir.join("tests").join("fixtures");
    let golden_pdf_path = fixture_dir.join("golden_datasheet.pdf");
    let generated_bytes = build_golden_datasheet_pdf();
    if !golden_pdf_path.is_file() {
        fs::write(&golden_pdf_path, &generated_bytes)?;
    }

    let require_pdfium = std::env::var("CHIPDOC_REQUIRE_PDFIUM").as_deref() == Ok("1");
    let Some(pdfium_dir) = locate_pdfium_bin_dir() else {
        if require_pdfium {
            return Err("CHIPDOC_REQUIRE_PDFIUM=1 but no PDFium library was found".into());
        }
        return Ok(());
    };

    let expected: GoldenExpected = serde_json::from_str(&fs::read_to_string(
        fixture_dir.join("golden_expected.json"),
    )?)?;
    let svd_xml = fs::read_to_string(fixture_dir.join("golden_device.svd"))?;
    let svd_data = parse_svd_xml(
        &svd_xml,
        "golden_device.svd",
        "a".repeat(64),
        svd_xml.len() as u64,
    )?;
    let pdf_data = extract_pdf_device(
        &golden_pdf_path,
        "b".repeat(64),
        fs::metadata(&golden_pdf_path)?.len(),
        Some(&pdfium_dir),
    )?;

    assert!(
        !pdf_data.registers.is_empty(),
        "expected PDF register extraction"
    );
    assert!(
        pdf_data.pins.len() >= 2,
        "expected PA0 and PA1 pin-mux rows"
    );
    assert!(
        pdf_data.electrical_params.len() >= 2,
        "expected VDD and IDD electrical rows"
    );
    assert!(
        pdf_data.errata.len() >= expected.expected_errata_count,
        "expected errata rows"
    );

    let merged = merge_sources(MergeInput {
        device_id: expected.device_id,
        svd: Some(svd_data),
        pdfs: vec![pdf_data],
    });

    assert_eq!(merged.calibration.verdict.as_str(), expected.verdict);
    assert_eq!(merged.calibration.verdict, CalibrationVerdict::Verified);
    assert!(merged.calibration.score >= expected.min_score);

    let gpio_icr = merged
        .peripherals
        .iter()
        .flat_map(|p| p.registers.iter())
        .find(|r| r.name == expected.expected_register)
        .ok_or("missing expected golden register")?;
    assert_eq!(gpio_icr.offset, expected.expected_offset);
    assert_eq!(gpio_icr.source, DataSource::Merged);
    assert_eq!(gpio_icr.pdf_page, Some(1));
    assert!(!gpio_icr.errata_refs.is_empty());

    let ic_field = gpio_icr
        .fields
        .iter()
        .find(|f| f.name == expected.expected_woclr_field)
        .ok_or("missing IC field")?;
    assert_eq!(ic_field.sw_access, SwAccess::Rw);
    assert_eq!(ic_field.on_write, OnWrite::Woclr);

    for expected_pin in &expected.expected_pins {
        assert!(
            merged.pins.iter().any(|p| &p.pin_name == expected_pin),
            "missing pin {expected_pin}"
        );
    }
    for sym in &expected.expected_electrical_symbols {
        assert!(
            merged
                .electrical_params
                .iter()
                .any(|e| e.symbol.as_deref() == Some(sym.as_str())),
            "missing electrical symbol {sym}"
        );
    }

    Ok(())
}
