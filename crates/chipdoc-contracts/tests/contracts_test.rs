use chipdoc_contracts::{
    device_bundle_json_schema, evaluate_calibration_oracle, merge_sources, parse_access_semantics,
    ArtifactKind, CalibrationVerdict, DataSource, DocumentKind, ErrataItemSpec, ExtractedTableSpec,
    FieldSpec, MergeInput, OnWrite, OracleSignals, PdfDeviceData, PeripheralSpec, RegisterSpec,
    SourceArtifact, SvdDeviceData, SwAccess, TableCategory, SCHEMA_VERSION,
};
use proptest::prelude::*;

fn sample_field(name: &str, lsb: u8, msb: u8, sw_access: SwAccess, on_write: OnWrite) -> FieldSpec {
    FieldSpec {
        name: name.to_owned(),
        lsb,
        msb,
        sw_access,
        on_write,
        reset_value: Some(0),
        description: String::new(),
        source: DataSource::Svd,
        pdf_page: None,
        enumerated_values: Vec::new(),
        errata_refs: Vec::new(),
    }
}

fn sample_reg(periph: &str, name: &str, offset: u64, source: DataSource) -> RegisterSpec {
    RegisterSpec {
        peripheral: periph.to_owned(),
        name: name.to_owned(),
        aliases: Vec::new(),
        offset,
        abs_addr: Some(0x4000_4000 + offset),
        width_bits: 32,
        reset_value: Some(0),
        sw_access: SwAccess::Rw,
        on_write: OnWrite::None,
        description: String::new(),
        source,
        pdf_page: (source != DataSource::Svd).then_some(670),
        errata_refs: Vec::new(),
        fields: vec![sample_field("IC", 0, 7, SwAccess::Rw, OnWrite::None)],
    }
}

#[test]
fn test_access_semantics_matrix() {
    assert_eq!(
        parse_access_semantics(Some("read-only"), None, None),
        (SwAccess::Ro, OnWrite::None)
    );
    assert_eq!(
        parse_access_semantics(Some("read-write"), Some("oneToClear"), None),
        (SwAccess::Rw, OnWrite::Woclr)
    );
    assert_eq!(
        parse_access_semantics(Some("W1C"), None, None),
        (SwAccess::Wo, OnWrite::Woclr)
    );
    assert_eq!(
        parse_access_semantics(Some("RW1C"), None, None),
        (SwAccess::Rw, OnWrite::Woclr)
    );
    assert_eq!(
        parse_access_semantics(Some("rc_w1"), None, None),
        (SwAccess::Rw, OnWrite::Woclr)
    );
    assert_eq!(
        parse_access_semantics(Some("W1S"), None, None),
        (SwAccess::Wo, OnWrite::Woset)
    );
    assert_eq!(
        parse_access_semantics(Some("RW"), Some("oneToToggle"), None),
        (SwAccess::Rw, OnWrite::Wot)
    );
    assert_eq!(
        parse_access_semantics(
            Some("RW"),
            None,
            Some("Cleared by writing 1 to this status bit")
        ),
        (SwAccess::Rw, OnWrite::Woclr)
    );
}

#[test]
fn test_deny_unknown_fields_on_contracts() {
    let bad_field = r#"{
        "name": "IC",
        "lsb": 0,
        "msb": 7,
        "sw_access": "RW",
        "on_write": "woclr",
        "reset_value": 0,
        "description": "",
        "source": "merged",
        "pdf_page": 670,
        "enumerated_values": [],
        "errata_refs": [],
        "unexpected": true
    }"#;
    let parsed: Result<FieldSpec, _> = serde_json::from_str(bad_field);
    assert!(parsed.is_err());

    let schema = device_bundle_json_schema();
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(
        schema["properties"]["schema_version"]["const"],
        SCHEMA_VERSION
    );
}

#[test]
fn test_oracle_refuses_tm4c_bme280_ina226_false_100() {
    let tm4c_signals = OracleSignals {
        has_svd: false,
        has_trm_pdf: false,
        is_sensor_datasheet: false,
        total_pdf_pages: 1411,
        svd_registers: 0,
        pdf_registers: 2,
        visual_bitboxes_detected: 1096,
        register_clue_lines: 400,
        register_summary_rows: 100,
    };
    let tm4c_regs = vec![PeripheralSpec {
        name: "DMA".to_owned(),
        group_name: None,
        base_addr: 0,
        description: String::new(),
        source: DataSource::Pdf,
        pdf_page: Some(602),
        errata_refs: Vec::new(),
        registers: vec![
            sample_reg("DMA", "CHCTL", 0x08, DataSource::Pdf),
            sample_reg("AC", "ACREFCTL", 0x10, DataSource::Pdf),
        ],
    }];
    let tm4c_report =
        evaluate_calibration_oracle(&tm4c_regs, &[], &[], &[], &[], Vec::new(), &tm4c_signals);
    assert_eq!(tm4c_report.verdict, CalibrationVerdict::FailedCalibration);
    assert!(tm4c_report.score <= 40);

    let bme_report = evaluate_calibration_oracle(
        &[],
        &[],
        &[],
        &[],
        &[],
        Vec::new(),
        &OracleSignals {
            has_svd: false,
            is_sensor_datasheet: true,
            total_pdf_pages: 60,
            register_clue_lines: 6,
            register_summary_rows: 14,
            ..OracleSignals::default()
        },
    );
    assert_eq!(bme_report.verdict, CalibrationVerdict::FailedCalibration);
    assert!(bme_report.score <= 35);

    let ina_report = evaluate_calibration_oracle(
        &[],
        &[],
        &[],
        &[],
        &[],
        Vec::new(),
        &OracleSignals {
            has_svd: false,
            is_sensor_datasheet: true,
            total_pdf_pages: 41,
            register_clue_lines: 6,
            register_summary_rows: 10,
            ..OracleSignals::default()
        },
    );
    assert_eq!(ina_report.verdict, CalibrationVerdict::FailedCalibration);
    assert!(ina_report.score <= 35);
}

#[test]
fn test_merge_svd_with_pdf_enriches_on_write_and_errata() {
    let mut svd_reg = sample_reg("GPIOA", "ICR", 0x41C, DataSource::Svd);
    svd_reg.aliases.push("GPIOICR".to_owned());

    let mut pdf_reg = sample_reg("GPIO", "GPIOICR", 0x41C, DataSource::Pdf);
    pdf_reg.on_write = OnWrite::Woclr;
    pdf_reg.fields[0].on_write = OnWrite::Woclr;
    pdf_reg.fields[0].description = "GPIO Interrupt Clear".to_owned();

    let bundle = merge_sources(MergeInput {
        device_id: "tm4c123gh6pm".to_owned(),
        svd: Some(SvdDeviceData {
            device_name: "TM4C123GH6PM".to_owned(),
            vendor: Some("Texas Instruments".to_owned()),
            artifact: SourceArtifact {
                kind: ArtifactKind::Svd,
                doc_kind: None,
                file_name: "tm4c123gh6pm.svd".to_owned(),
                blake3_hex: "0".repeat(64),
                size_bytes: 100,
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
                registers: vec![svd_reg],
            }],
        }),
        pdfs: vec![PdfDeviceData {
            artifact: SourceArtifact {
                kind: ArtifactKind::Pdf,
                doc_kind: Some(DocumentKind::Datasheet),
                file_name: "tm4c123gh6pm_datasheet.pdf".to_owned(),
                blake3_hex: "1".repeat(64),
                size_bytes: 200,
                page_count: Some(10),
            },
            doc_kind: DocumentKind::Datasheet,
            registers: vec![pdf_reg],
            pins: Vec::new(),
            electrical_params: Vec::new(),
            tables: vec![ExtractedTableSpec {
                id: "t1".to_owned(),
                caption: "Table 1".to_owned(),
                category: TableCategory::General,
                page_start: 1,
                page_end: 1,
                headers: vec!["A".to_owned(), "B".to_owned()],
                rows: vec![vec!["1".to_owned(), "2".to_owned()]],
            }],
            errata: vec![ErrataItemSpec {
                errata_id: "CAUTION-GPIO-01".to_owned(),
                title: "GPIO Lock".to_owned(),
                severity: "caution".to_owned(),
                affected_peripherals: vec!["GPIOA".to_owned()],
                affected_registers: vec!["GPIOICR".to_owned()],
                description: "Unlock before committing".to_owned(),
                pdf_page: 671,
            }],
            sections: Vec::new(),
            visual_bitboxes_detected: 0,
            register_clue_lines: 1,
            register_summary_rows: 1,
        }],
    });

    let reg = &bundle.peripherals[0].registers[0];
    assert_eq!(reg.source, DataSource::Merged);
    assert_eq!(reg.pdf_page, Some(670));
    assert_eq!(reg.on_write, OnWrite::Woclr);
    assert_eq!(reg.fields[0].on_write, OnWrite::Woclr);
    assert!(reg.errata_refs.contains(&"CAUTION-GPIO-01".to_owned()));
}

proptest! {
    #[test]
    fn prop_oracle_score_bounded_and_nonzero_discrepancy_blocks_100(
        discrepancy_count in 1usize..12,
        svd_registers in 1usize..400,
    ) {
        let discs: Vec<_> = (0..discrepancy_count)
            .map(|i| chipdoc_contracts::SvdPdfDiscrepancy {
                peripheral: "GPIOA".to_owned(),
                register: format!("REG_{i}"),
                kind: "offset_mismatch".to_owned(),
                svd_value: "0x0".to_owned(),
                pdf_value: "0x4".to_owned(),
                pdf_page: Some(10),
            })
            .collect();
        let report = evaluate_calibration_oracle(
            &[],
            &[],
            &[],
            &[],
            &[],
            discs,
            &OracleSignals {
                has_svd: true,
                svd_registers,
                ..OracleSignals::default()
            },
        );
        prop_assert!(report.score <= 85);
        prop_assert_ne!(report.verdict, CalibrationVerdict::Verified);
    }
}
