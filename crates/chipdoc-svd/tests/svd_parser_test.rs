use chipdoc_contracts::{OnWrite, SwAccess};
use chipdoc_svd::parse_svd_xml;

#[test]
fn test_parse_svd_bitrange_prepend_derived_and_cluster_dim(
) -> Result<(), Box<dyn std::error::Error>> {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<device schemaVersion="1.2">
  <vendor>TestVendor</vendor>
  <name>TESTMCU</name>
  <width>32</width>
  <size>32</size>
  <resetValue>0x00000000</resetValue>
  <peripherals>
    <peripheral>
      <name>GPIOA</name>
      <groupName>GPIO</groupName>
      <baseAddress>0x40004000</baseAddress>
      <prependToName>GPIO_</prependToName>
      <registers>
        <register>
          <name>ICR</name>
          <addressOffset>0x41C</addressOffset>
          <description>Interrupt Clear</description>
          <fields>
            <field>
              <name>IC</name>
              <bitRange>[7:0]</bitRange>
              <access>read-write</access>
              <modifiedWriteValues>oneToClear</modifiedWriteValues>
              <description>Clear edge interrupt</description>
            </field>
          </fields>
        </register>
        <cluster>
          <dim>2</dim>
          <dimIncrement>0x10</dimIncrement>
          <name>CH%s</name>
          <addressOffset>0x100</addressOffset>
          <register>
            <name>CTL</name>
            <addressOffset>0x0</addressOffset>
            <fields>
              <field>
                <name>EN</name>
                <bitOffset>0</bitOffset>
                <bitWidth>1</bitWidth>
                <access>read-write</access>
              </field>
            </fields>
          </register>
        </cluster>
      </registers>
    </peripheral>
    <peripheral derivedFrom="GPIOA">
      <name>GPIOB</name>
      <baseAddress>0x40005000</baseAddress>
    </peripheral>
  </peripherals>
</device>"#;

    let parsed = parse_svd_xml(xml, "test.svd", "a".repeat(64), xml.len() as u64)?;
    assert_eq!(parsed.device_name, "TESTMCU");
    assert_eq!(parsed.peripherals.len(), 2);

    let gpioa = &parsed.peripherals[0];
    let icr = gpioa
        .registers
        .iter()
        .find(|r| r.name == "GPIO_ICR")
        .ok_or("missing GPIO_ICR")?;
    assert_eq!(icr.offset, 0x41C);
    assert_eq!(icr.abs_addr, Some(0x4000_441C));
    assert_eq!(icr.on_write, OnWrite::Woclr);
    assert_eq!(icr.fields[0].lsb, 0);
    assert_eq!(icr.fields[0].msb, 7);
    assert_eq!(icr.fields[0].sw_access, SwAccess::Rw);
    assert_eq!(icr.fields[0].on_write, OnWrite::Woclr);

    let ch1 = gpioa
        .registers
        .iter()
        .find(|r| r.name == "GPIO_CH1_CTL")
        .ok_or("missing GPIO_CH1_CTL")?;
    assert_eq!(ch1.offset, 0x110);

    let gpiob = &parsed.peripherals[1];
    assert_eq!(gpiob.registers.len(), gpioa.registers.len());
    let gpiob_icr = gpiob
        .registers
        .iter()
        .find(|r| r.name == "GPIO_ICR")
        .ok_or("missing derived GPIO_ICR")?;
    assert_eq!(gpiob_icr.abs_addr, Some(0x4000_541C));
    Ok(())
}
