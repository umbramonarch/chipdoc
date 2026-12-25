fn pdf_escape(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)")
}

fn draw_grid_table(stream: &mut String, x_cols: &[f32], y_top: f32, row_h: f32, rows: &[&[&str]]) {
    let x_left = x_cols.first().copied().unwrap_or(50.0);
    let x_right = x_cols.last().copied().unwrap_or(560.0);
    let y_bot = y_top - (rows.len() as f32) * row_h;

    stream.push_str("0.5 w\n");
    for r in 0..=rows.len() {
        let y = y_top - (r as f32) * row_h;
        stream.push_str(&format!("{x_left:.1} {y:.1} m {x_right:.1} {y:.1} l S\n"));
    }
    for &x in x_cols {
        stream.push_str(&format!("{x:.1} {y_top:.1} m {x:.1} {y_bot:.1} l S\n"));
    }

    for (ri, row) in rows.iter().enumerate() {
        let ty = y_top - (ri as f32) * row_h - row_h + 6.0;
        for (ci, cell) in row.iter().enumerate() {
            if let Some(&tx) = x_cols.get(ci) {
                let font = if ri == 0 { "F2" } else { "F1" };
                let esc = pdf_escape(cell);
                stream.push_str(&format!(
                    "BT /{font} 8 Tf {:.1} {ty:.1} Td ({esc}) Tj ET\n",
                    tx + 4.0
                ));
            }
        }
    }
}

/// Builds a deterministic, real 2-page PDF 1.4 datasheet fixture for CI PDFium regression testing.
pub fn build_golden_datasheet_pdf() -> Vec<u8> {
    let mut p1 = String::new();
    p1.push_str("BT /F2 14 Tf 50 740 Td (GOLDEN-MCU Technical Datasheet) Tj ET\n");
    p1.push_str(
        "BT /F2 11 Tf 50 705 Td (1.1 GPIO_ICR \\(Offset = 0x41C\\) [Reset = 0x00000000]) Tj ET\n",
    );
    p1.push_str("BT /F2 9 Tf 50 680 Td (Table 1-1. GPIO_ICR Field Descriptions) Tj ET\n");
    draw_grid_table(
        &mut p1,
        &[50.0, 105.0, 185.0, 240.0, 305.0, 560.0],
        670.0,
        20.0,
        &[
            &["Bit", "Field", "Type", "Reset", "Description"],
            &["31:8", "RESERVED", "RO", "0x0", "Reserved bits"],
            &["7:0", "IC", "W1C", "0x0", "Writing 1 clears interrupt flag"],
        ],
    );
    p1.push_str(
        "BT /F2 9 Tf 50 570 Td (Table 1-2. Pin Assignment and Alternate Functions) Tj ET\n",
    );
    draw_grid_table(
        &mut p1,
        &[50.0, 100.0, 175.0, 235.0, 310.0, 560.0],
        560.0,
        20.0,
        &[
            &[
                "Pin",
                "Pin Name",
                "Pin Type",
                "I/O Structure",
                "Alternate functions",
            ],
            &["17", "PA0", "I/O", "FT", "AF1 USART0_RX AF2 I2C1_SCL"],
            &["18", "PA1", "I/O", "FT", "AF1 USART0_TX AF2 I2C1_SDA"],
        ],
    );

    let mut p2 = String::new();
    p2.push_str("BT /F2 11 Tf 50 740 Td (2 Electrical Characteristics and Errata) Tj ET\n");
    p2.push_str("BT /F2 9 Tf 50 705 Td (Table 2-1. Electrical Operating Conditions) Tj ET\n");
    draw_grid_table(
        &mut p2,
        &[50.0, 110.0, 250.0, 340.0, 395.0, 450.0, 505.0, 560.0],
        695.0,
        20.0,
        &[
            &[
                "Symbol",
                "Parameter",
                "Conditions",
                "Min",
                "Typ",
                "Max",
                "Unit",
            ],
            &[
                "VDD",
                "Supply voltage",
                "Normal run",
                "1.8",
                "3.3",
                "3.6",
                "V",
            ],
            &["IDD", "Active current", "24 MHz", "1.2", "1.8", "2.4", "mA"],
        ],
    );
    p2.push_str("BT /F2 9 Tf 50 600 Td (Table 2-2. Silicon Errata) Tj ET\n");
    draw_grid_table(
        &mut p2,
        &[50.0, 140.0, 560.0],
        590.0,
        22.0,
        &[
            &["Module", "Register", "Description"],
            &[
                "GPIO",
                "GPIO_ICR",
                "Clear edge flag before re-enabling NVIC line",
            ],
        ],
    );

    let objects = vec![
        "1 0 obj\n<< /Type /Catalog /Pages 2 0 R /Outlines 8 0 R >>\nendobj\n".to_owned(),
        "2 0 obj\n<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>\nendobj\n".to_owned(),
        "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R /F2 6 0 R >> >> /Contents 7 0 R >>\nendobj\n".to_owned(),
        "4 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R /F2 6 0 R >> >> /Contents 10 0 R >>\nendobj\n".to_owned(),
        "5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_owned(),
        "6 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>\nendobj\n".to_owned(),
        format!(
            "7 0 obj\n<< /Length {} >>\nstream\n{p1}endstream\nendobj\n",
            p1.len()
        ),
        "8 0 obj\n<< /Type /Outlines /First 9 0 R /Last 11 0 R /Count 2 >>\nendobj\n".to_owned(),
        "9 0 obj\n<< /Title (1 GPIO Registers and Pin Mux) /Parent 8 0 R /Next 11 0 R /Dest [3 0 R /Fit] >>\nendobj\n".to_owned(),
        format!(
            "10 0 obj\n<< /Length {} >>\nstream\n{p2}endstream\nendobj\n",
            p2.len()
        ),
        "11 0 obj\n<< /Title (2 Electrical and Errata) /Parent 8 0 R /Prev 9 0 R /Dest [4 0 R /Fit] >>\nendobj\n".to_owned(),
    ];

    let mut pdf = Vec::from(b"%PDF-1.4\n".as_slice());
    let mut offsets = vec![0usize];
    for obj in &objects {
        offsets.push(pdf.len());
        pdf.extend_from_slice(obj.as_bytes());
    }
    let xref_pos = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets.iter().skip(1) {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}
