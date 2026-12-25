use chipdoc_contracts::{
    merge_sources, ArtifactKind, DataSource, DocumentKind, FieldSpec, MergeInput, OnWrite,
    PdfDeviceData, PeripheralSpec, RegisterSpec, SourceArtifact, SvdDeviceData, SwAccess,
};
use chipdoc_store::{DeviceStore, SqliteStore};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempStore {
    root: PathBuf,
}

impl TempStore {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("chipdoc_cli_v2_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn test_cli_json_reg_and_schema_commands() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempStore::new()?;
    let store = SqliteStore::new(&tmp.root);
    let bundle = merge_sources(MergeInput {
        device_id: "cli_demo".to_owned(),
        svd: Some(SvdDeviceData {
            device_name: "CLI_DEMO".to_owned(),
            vendor: Some("Demo".to_owned()),
            artifact: SourceArtifact {
                kind: ArtifactKind::Svd,
                doc_kind: None,
                file_name: "demo.svd".to_owned(),
                blake3_hex: "0".repeat(64),
                size_bytes: 1,
                page_count: None,
            },
            peripherals: vec![PeripheralSpec {
                name: "GPIOA".to_owned(),
                group_name: None,
                base_addr: 0x4000_4000,
                description: "GPIO".to_owned(),
                source: DataSource::Svd,
                pdf_page: None,
                errata_refs: Vec::new(),
                registers: vec![RegisterSpec {
                    peripheral: "GPIOA".to_owned(),
                    name: "ICR".to_owned(),
                    aliases: Vec::new(),
                    offset: 0x41C,
                    abs_addr: Some(0x4000_441C),
                    width_bits: 32,
                    reset_value: Some(0),
                    sw_access: SwAccess::Rw,
                    on_write: OnWrite::Woclr,
                    description: "Interrupt Clear".to_owned(),
                    source: DataSource::Svd,
                    pdf_page: Some(670),
                    errata_refs: Vec::new(),
                    fields: vec![FieldSpec {
                        name: "IC".to_owned(),
                        lsb: 0,
                        msb: 7,
                        sw_access: SwAccess::Rw,
                        on_write: OnWrite::Woclr,
                        reset_value: Some(0),
                        description: "Clear".to_owned(),
                        source: DataSource::Svd,
                        pdf_page: Some(670),
                        enumerated_values: Vec::new(),
                        errata_refs: Vec::new(),
                    }],
                }],
            }],
        }),
        pdfs: vec![PdfDeviceData {
            artifact: SourceArtifact {
                kind: ArtifactKind::Pdf,
                doc_kind: Some(DocumentKind::Datasheet),
                file_name: "demo.pdf".to_owned(),
                blake3_hex: "1".repeat(64),
                size_bytes: 1,
                page_count: Some(1),
            },
            doc_kind: DocumentKind::Datasheet,
            registers: Vec::new(),
            pins: Vec::new(),
            electrical_params: Vec::new(),
            tables: Vec::new(),
            errata: Vec::new(),
            sections: Vec::new(),
            visual_bitboxes_detected: 0,
            register_clue_lines: 0,
            register_summary_rows: 0,
        }],
    });
    store.put_bundle(&bundle)?;

    let exe = env!("CARGO_BIN_EXE_chipdoc");
    let out = Command::new(exe)
        .args(["--store-dir"])
        .arg(&tmp.root)
        .args(["--json", "reg", "0x4000441c", "--on-write", "woclr"])
        .output()?;
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let val: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(val["count"], 1);
    assert_eq!(val["results"][0]["on_write"], "woclr");

    let schema_out = Command::new(exe)
        .args(["--json", "schema", "--target", "bundle"])
        .output()?;
    assert!(schema_out.status.success());
    let schema_val: serde_json::Value = serde_json::from_slice(&schema_out.stdout)?;
    assert_eq!(schema_val["additionalProperties"], false);
    Ok(())
}
