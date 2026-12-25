use chipdoc_contracts::{
    merge_sources, ArtifactKind, DataSource, DocumentKind, ErrataItemSpec, ExtractedTableSpec,
    FieldSpec, MergeInput, OnWrite, PdfDeviceData, PeripheralSpec, PinAltFuncSpec, PinDirection,
    PinSpec, RegisterSpec, SourceArtifact, SvdDeviceData, SwAccess, TableCategory,
};
use chipdoc_store::{
    atomic_write_file, compute_blake3_file, run_storage_benchmark, DeviceStore, JsonTsvStore,
    SqliteStore,
};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "chipdoc_store_test_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn sample_bundle() -> chipdoc_contracts::DeviceBundle {
    let reg = RegisterSpec {
        peripheral: "GPIOA".to_owned(),
        name: "GPIOICR".to_owned(),
        aliases: vec!["ICR".to_owned()],
        offset: 0x41C,
        abs_addr: Some(0x4000_441C),
        width_bits: 32,
        reset_value: Some(0),
        sw_access: SwAccess::Rw,
        on_write: OnWrite::Woclr,
        description: "GPIO Interrupt Clear".to_owned(),
        source: DataSource::Svd,
        pdf_page: None,
        errata_refs: Vec::new(),
        fields: vec![FieldSpec {
            name: "IC".to_owned(),
            lsb: 0,
            msb: 7,
            sw_access: SwAccess::Rw,
            on_write: OnWrite::Woclr,
            reset_value: Some(0),
            description: "Write 1 clears interrupt".to_owned(),
            source: DataSource::Svd,
            pdf_page: None,
            enumerated_values: Vec::new(),
            errata_refs: Vec::new(),
        }],
    };
    merge_sources(MergeInput {
        device_id: "demo_mcu".to_owned(),
        svd: Some(SvdDeviceData {
            device_name: "DEMO_MCU".to_owned(),
            vendor: Some("Demo".to_owned()),
            artifact: SourceArtifact {
                kind: ArtifactKind::Svd,
                doc_kind: None,
                file_name: "demo.svd".to_owned(),
                blake3_hex: "a".repeat(64),
                size_bytes: 123,
                page_count: None,
            },
            peripherals: vec![PeripheralSpec {
                name: "GPIOA".to_owned(),
                group_name: Some("GPIO".to_owned()),
                base_addr: 0x4000_4000,
                description: "GPIO Port A".to_owned(),
                source: DataSource::Svd,
                pdf_page: None,
                errata_refs: Vec::new(),
                registers: vec![reg],
            }],
        }),
        pdfs: vec![PdfDeviceData {
            artifact: SourceArtifact {
                kind: ArtifactKind::Pdf,
                doc_kind: Some(DocumentKind::Datasheet),
                file_name: "demo.pdf".to_owned(),
                blake3_hex: "b".repeat(64),
                size_bytes: 456,
                page_count: Some(2),
            },
            doc_kind: DocumentKind::Datasheet,
            registers: Vec::new(),
            pins: vec![PinSpec {
                pin_name: "PA0".to_owned(),
                package_pins: vec!["17".to_owned()],
                pin_type: "I/O".to_owned(),
                io_structure: Some("FT".to_owned()),
                iomux_reg: None,
                iomux_addr: None,
                five_volt_tolerant: Some(true),
                alt_functions: vec![PinAltFuncSpec {
                    mux_slot: "AF1".to_owned(),
                    signal_name: "U0Rx".to_owned(),
                    peripheral: Some("UART0".to_owned()),
                    direction: PinDirection::Input,
                    notes: String::new(),
                    pdf_page: 1,
                }],
                pdf_page: 1,
                errata_refs: Vec::new(),
            }],
            electrical_params: Vec::new(),
            tables: vec![ExtractedTableSpec {
                id: "t1".to_owned(),
                caption: "Table 1".to_owned(),
                category: TableCategory::General,
                page_start: 1,
                page_end: 1,
                headers: vec!["Key".to_owned(), "Val".to_owned()],
                rows: vec![vec!["VDD".to_owned(), "3.3V".to_owned()]],
            }],
            errata: vec![ErrataItemSpec {
                errata_id: "ERR-1".to_owned(),
                title: "GPIO Clear Ordering".to_owned(),
                severity: "errata".to_owned(),
                affected_peripherals: vec!["GPIOA".to_owned()],
                affected_registers: vec!["GPIOICR".to_owned()],
                description: "Wait two cycles after clearing".to_owned(),
                pdf_page: 2,
            }],
            sections: Vec::new(),
            visual_bitboxes_detected: 0,
            register_clue_lines: 0,
            register_summary_rows: 0,
        }],
    })
}

#[test]
fn test_blake3_detects_single_middle_byte_mutation() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("blake3")?;
    let file_path = dir.path.join("sample.bin");
    let mut data = vec![0x5Au8; 2 * 1024 * 1024];
    fs::write(&file_path, &data)?;
    let (h1, s1) = compute_blake3_file(&file_path)?;

    data[1024 * 1024] ^= 0x01;
    fs::write(&file_path, &data)?;
    let (h2, s2) = compute_blake3_file(&file_path)?;

    assert_eq!(s1, s2);
    assert_ne!(h1, h2);
    Ok(())
}

#[test]
fn test_atomic_write_leaves_no_temp_files() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("atomic")?;
    let target = dir.path.join("nested").join("data.json");
    atomic_write_file(&target, b"{\"ok\":true}")?;
    atomic_write_file(&target, b"{\"ok\":2}")?;
    let content = fs::read_to_string(&target)?;
    assert_eq!(content, "{\"ok\":2}");
    let entries: Vec<_> = fs::read_dir(dir.path.join("nested"))?.collect::<Result<Vec<_>, _>>()?;
    assert_eq!(entries.len(), 1);
    Ok(())
}

#[test]
fn test_sqlite_and_json_tsv_store_equivalence_and_bench() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = TempDir::new("equiv")?;
    let bundle = sample_bundle();
    let sqlite = SqliteStore::new(&dir.path);
    let json_tsv = JsonTsvStore::new(&dir.path);

    sqlite.put_bundle(&bundle)?;
    json_tsv.put_bundle(&bundle)?;

    let expected_hashes: Vec<(String, String)> = bundle
        .artifacts
        .iter()
        .map(|a| (a.file_name.clone(), a.blake3_hex.clone()))
        .collect();
    assert!(sqlite.is_up_to_date("demo_mcu", &expected_hashes)?);
    assert!(json_tsv.is_up_to_date("demo_mcu", &expected_hashes)?);

    assert_eq!(
        sqlite.query_registers(None, "0x4000441c", None, 10)?,
        json_tsv.query_registers(None, "0x4000441c", None, 10)?
    );
    assert_eq!(
        sqlite.query_registers(None, "", Some("woclr"), 10)?,
        json_tsv.query_registers(None, "", Some("woclr"), 10)?
    );
    assert_eq!(
        sqlite.query_pins(None, "PA0", 10)?,
        json_tsv.query_pins(None, "PA0", 10)?
    );
    assert_eq!(
        sqlite.query_errata(None, "ERR-1", 10)?,
        json_tsv.query_errata(None, "ERR-1", 10)?
    );
    assert!(!sqlite.search(None, "GPIOICR", None, 10)?.is_empty());
    assert!(!json_tsv.search(None, "GPIOICR", None, 10)?.is_empty());

    let report = run_storage_benchmark(&dir.path, &[bundle], 5)?;
    assert_eq!(report.device_count, 1);
    assert!(report.winner == "sqlite" || report.winner == "json-tsv");
    Ok(())
}
