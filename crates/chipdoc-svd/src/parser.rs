use chipdoc_contracts::{
    parse_access_semantics, ArtifactKind, DataSource, EnumValueSpec, FieldSpec, OnWrite,
    PeripheralSpec, RegisterSpec, SourceArtifact, SvdDeviceData, SwAccess,
};
use roxmltree::{Document, Node};
use std::collections::HashMap;
use thiserror::Error;

/// Errors returned while parsing a CMSIS-SVD XML document.
#[derive(Debug, Error)]
pub enum SvdError {
    /// Invalid XML syntax.
    #[error("invalid SVD XML: {0}")]
    Xml(#[from] roxmltree::Error),
    /// Missing required `<device>` root or structural node.
    #[error("invalid SVD structure: {0}")]
    Structure(String),
}

#[derive(Debug, Clone, Copy)]
struct InheritedProps {
    size_bits: u16,
    reset_value: Option<u64>,
    access_raw: Option<SwAccess>,
    on_write_raw: Option<OnWrite>,
}

impl Default for InheritedProps {
    fn default() -> Self {
        Self {
            size_bits: 32,
            reset_value: Some(0),
            access_raw: None,
            on_write_raw: None,
        }
    }
}

#[derive(Debug, Clone)]
struct DimSpec {
    dim: usize,
    increment: u64,
    indices: Vec<String>,
}

fn child_text<'a>(node: Node<'a, 'a>, tag: &str) -> Option<&'a str> {
    node.children()
        .find(|n| n.is_element() && n.tag_name().name() == tag)
        .and_then(|n| n.text())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn normalize_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_svd_u64(raw: &str) -> Option<u64> {
    let cleaned = raw.trim().replace(['_', ' '], "");
    if let Some(hex) = cleaned
        .strip_prefix("0x")
        .or_else(|| cleaned.strip_prefix("0X"))
    {
        return u64::from_str_radix(hex, 16).ok();
    }
    if let Some(bin) = cleaned
        .strip_prefix("0b")
        .or_else(|| cleaned.strip_prefix("0B"))
    {
        return u64::from_str_radix(bin, 2).ok();
    }
    if let Some(bin) = cleaned.strip_prefix('#') {
        if bin
            .chars()
            .all(|c| c == '0' || c == '1' || c == 'x' || c == 'X')
        {
            let normalized = bin.replace(['x', 'X'], "0");
            return u64::from_str_radix(&normalized, 2).ok();
        }
        return bin.parse::<u64>().ok();
    }
    cleaned.parse::<u64>().ok()
}

fn parse_dim_spec(node: Node<'_, '_>) -> Option<DimSpec> {
    let dim_val = child_text(node, "dim").and_then(parse_svd_u64)?;
    let dim = usize::try_from(dim_val).ok()?;
    if dim == 0 || dim > 512 {
        return None;
    }
    let increment = child_text(node, "dimIncrement")
        .and_then(parse_svd_u64)
        .unwrap_or(4);
    let indices = if let Some(raw_idx) = child_text(node, "dimIndex") {
        expand_dim_index(raw_idx, dim)
    } else {
        (0..dim).map(|i| i.to_string()).collect()
    };
    Some(DimSpec {
        dim,
        increment,
        indices,
    })
}

fn expand_dim_index(raw: &str, dim: usize) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.contains(',') {
        let items: Vec<String> = trimmed
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        if !items.is_empty() {
            return items;
        }
    }
    if let Some((start_s, end_s)) = trimmed.split_once('-') {
        let s = start_s.trim();
        let e = end_s.trim();
        if let (Ok(a), Ok(b)) = (s.parse::<usize>(), e.parse::<usize>()) {
            if a <= b {
                return (a..=b).map(|v| v.to_string()).collect();
            }
        }
        if s.len() == 1 && e.len() == 1 {
            if let (Some(ac), Some(bc)) = (s.bytes().next(), e.bytes().next()) {
                if ac <= bc && ac.is_ascii_alphabetic() && bc.is_ascii_alphabetic() {
                    return (ac..=bc).map(|b| (b as char).to_string()).collect();
                }
            }
        }
    }
    (0..dim).map(|i| i.to_string()).collect()
}

fn apply_dim_name(template: &str, index: &str) -> String {
    if template.contains("[%s]") {
        template.replace("[%s]", index)
    } else if template.contains("%s") {
        template.replace("%s", index)
    } else {
        format!("{template}{index}")
    }
}

fn apply_props(node: Node<'_, '_>, parent: InheritedProps) -> InheritedProps {
    let size_bits = child_text(node, "size")
        .and_then(parse_svd_u64)
        .and_then(|v| u16::try_from(v).ok())
        .filter(|&v| v > 0 && v <= 64)
        .unwrap_or(parent.size_bits);
    let reset_value = child_text(node, "resetValue")
        .and_then(parse_svd_u64)
        .or(parent.reset_value);
    let raw_acc = child_text(node, "access");
    let raw_mod = child_text(node, "modifiedWriteValues");
    let (access_raw, on_write_raw) = if raw_acc.is_some() || raw_mod.is_some() {
        let (acc, ow) = parse_access_semantics(raw_acc, raw_mod, None);
        (
            if raw_acc.is_some() {
                Some(acc)
            } else {
                parent.access_raw
            },
            if ow != OnWrite::None {
                Some(ow)
            } else {
                parent.on_write_raw
            },
        )
    } else {
        (parent.access_raw, parent.on_write_raw)
    };
    InheritedProps {
        size_bits,
        reset_value,
        access_raw,
        on_write_raw,
    }
}

fn parse_bit_range(node: Node<'_, '_>, max_bits: u16) -> Option<(u8, u8)> {
    let max_idx = max_bits.saturating_sub(1).min(63) as u8;
    if let Some(br) = child_text(node, "bitRange") {
        let cleaned = br.trim().trim_start_matches('[').trim_end_matches(']');
        let (msb_s, lsb_s) = cleaned.split_once(':')?;
        let msb = u8::try_from(parse_svd_u64(msb_s)?).ok()?;
        let lsb = u8::try_from(parse_svd_u64(lsb_s)?).ok()?;
        let (lo, hi) = if lsb <= msb { (lsb, msb) } else { (msb, lsb) };
        return Some((lo.min(max_idx), hi.min(max_idx)));
    }
    if let (Some(lsb_s), Some(msb_s)) = (child_text(node, "lsb"), child_text(node, "msb")) {
        let lsb = u8::try_from(parse_svd_u64(lsb_s)?).ok()?;
        let msb = u8::try_from(parse_svd_u64(msb_s)?).ok()?;
        let (lo, hi) = if lsb <= msb { (lsb, msb) } else { (msb, lsb) };
        return Some((lo.min(max_idx), hi.min(max_idx)));
    }
    let offset = u8::try_from(child_text(node, "bitOffset").and_then(parse_svd_u64)?).ok()?;
    let width = child_text(node, "bitWidth")
        .and_then(parse_svd_u64)
        .unwrap_or(1)
        .max(1);
    let msb = offset
        .saturating_add(u8::try_from(width.saturating_sub(1)).unwrap_or(0))
        .min(max_idx);
    Some((offset.min(msb), msb))
}

fn parse_enumerated_values(field_node: Node<'_, '_>) -> Vec<EnumValueSpec> {
    let mut out = Vec::new();
    for enums in field_node
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "enumeratedValues")
    {
        for ev in enums
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "enumeratedValue")
        {
            let name = child_text(ev, "name").unwrap_or("").to_owned();
            let Some(val) = child_text(ev, "value").and_then(parse_svd_u64) else {
                continue;
            };
            let description = child_text(ev, "description")
                .map(normalize_ws)
                .unwrap_or_default();
            if !name.is_empty() {
                out.push(EnumValueSpec {
                    name,
                    value: val,
                    description,
                });
            }
        }
    }
    out
}

fn parse_field(
    field_node: Node<'_, '_>,
    reg_props: InheritedProps,
    inherited_reset: Option<u64>,
) -> Option<FieldSpec> {
    let name = child_text(field_node, "name")?.to_owned();
    let (lsb, msb) = parse_bit_range(field_node, reg_props.size_bits)?;
    let description = child_text(field_node, "description")
        .map(normalize_ws)
        .unwrap_or_default();
    let raw_acc = child_text(field_node, "access");
    let raw_mod = child_text(field_node, "modifiedWriteValues");
    let (parsed_acc, parsed_ow) = parse_access_semantics(raw_acc, raw_mod, Some(&description));
    let sw_access = if raw_acc.is_some() {
        parsed_acc
    } else {
        reg_props.access_raw.unwrap_or(parsed_acc)
    };
    let on_write = if parsed_ow != OnWrite::None {
        parsed_ow
    } else {
        reg_props.on_write_raw.unwrap_or(OnWrite::None)
    };
    let width = u32::from(msb.saturating_sub(lsb) + 1);
    let field_mask = if width >= 64 {
        u64::MAX
    } else {
        (1u64 << width).saturating_sub(1)
    };
    let reset_value = inherited_reset.map(|r| (r >> lsb) & field_mask);
    let enumerated_values = parse_enumerated_values(field_node);
    Some(FieldSpec {
        name,
        lsb,
        msb,
        sw_access,
        on_write,
        reset_value,
        description,
        source: DataSource::Svd,
        pdf_page: None,
        enumerated_values,
        errata_refs: Vec::new(),
    })
}

fn parse_register_node(
    reg_node: Node<'_, '_>,
    periph_name: &str,
    periph_base: u64,
    offset_base: u64,
    prefix: &str,
    suffix: &str,
    parent_props: InheritedProps,
) -> Vec<RegisterSpec> {
    let raw_name = match child_text(reg_node, "name") {
        Some(n) => n,
        None => return Vec::new(),
    };
    let rel_offset = child_text(reg_node, "addressOffset")
        .and_then(parse_svd_u64)
        .unwrap_or(0);
    let props = apply_props(reg_node, parent_props);
    let description = child_text(reg_node, "description")
        .map(normalize_ws)
        .unwrap_or_default();
    let alt_name = child_text(reg_node, "alternateRegister").map(str::to_owned);
    let mut fields = Vec::new();
    if let Some(fields_node) = reg_node
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "fields")
    {
        for fnode in fields_node
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "field")
        {
            if let Some(field) = parse_field(fnode, props, props.reset_value) {
                fields.push(field);
            }
        }
    }
    fields.sort_by_key(|f| (std::cmp::Reverse(f.msb), std::cmp::Reverse(f.lsb)));

    let reg_sw_access = props.access_raw.unwrap_or_else(|| {
        if fields.iter().all(|f| f.sw_access == SwAccess::Ro) && !fields.is_empty() {
            SwAccess::Ro
        } else if fields.iter().all(|f| f.sw_access == SwAccess::Wo) && !fields.is_empty() {
            SwAccess::Wo
        } else {
            SwAccess::Rw
        }
    });
    let reg_on_write = props.on_write_raw.unwrap_or_else(|| {
        if fields.iter().any(|f| f.on_write == OnWrite::Woclr) {
            OnWrite::Woclr
        } else if fields.iter().any(|f| f.on_write == OnWrite::Woset) {
            OnWrite::Woset
        } else if fields.iter().any(|f| f.on_write == OnWrite::Wot) {
            OnWrite::Wot
        } else {
            OnWrite::None
        }
    });

    let dim_instances: Vec<(String, u64)> = if let Some(dim) = parse_dim_spec(reg_node) {
        (0..dim.dim)
            .map(|i| {
                let idx_str = dim.indices.get(i).cloned().unwrap_or_else(|| i.to_string());
                let name = apply_dim_name(raw_name, &idx_str);
                let off = offset_base
                    .saturating_add(rel_offset)
                    .saturating_add(dim.increment.saturating_mul(i as u64));
                (name, off)
            })
            .collect()
    } else {
        vec![(raw_name.to_owned(), offset_base.saturating_add(rel_offset))]
    };

    dim_instances
        .into_iter()
        .map(|(inst_name, offset)| {
            let full_name = format!("{prefix}{inst_name}{suffix}");
            let mut aliases = Vec::new();
            if full_name != inst_name {
                aliases.push(inst_name);
            }
            if let Some(ref alt) = alt_name {
                if !aliases.contains(alt) && alt != &full_name {
                    aliases.push(alt.clone());
                }
            }
            RegisterSpec {
                peripheral: periph_name.to_owned(),
                name: full_name,
                aliases,
                offset,
                abs_addr: Some(periph_base.saturating_add(offset)),
                width_bits: props.size_bits,
                reset_value: props.reset_value,
                sw_access: reg_sw_access,
                on_write: reg_on_write,
                description: description.clone(),
                source: DataSource::Svd,
                pdf_page: None,
                errata_refs: Vec::new(),
                fields: fields.clone(),
            }
        })
        .collect()
}

fn parse_registers_container(
    container: Node<'_, '_>,
    periph_name: &str,
    periph_base: u64,
    offset_base: u64,
    prefix: &str,
    suffix: &str,
    parent_props: InheritedProps,
    out: &mut Vec<RegisterSpec>,
) {
    for child in container.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "register" => {
                let regs = parse_register_node(
                    child,
                    periph_name,
                    periph_base,
                    offset_base,
                    prefix,
                    suffix,
                    parent_props,
                );
                out.extend(regs);
            }
            "cluster" => {
                let cluster_off = child_text(child, "addressOffset")
                    .and_then(parse_svd_u64)
                    .unwrap_or(0);
                let cluster_props = apply_props(child, parent_props);
                let cluster_name = child_text(child, "name").unwrap_or("");
                let instances: Vec<(String, u64)> = if let Some(dim) = parse_dim_spec(child) {
                    (0..dim.dim)
                        .map(|i| {
                            let idx = dim.indices.get(i).cloned().unwrap_or_else(|| i.to_string());
                            let expanded = apply_dim_name(cluster_name, &idx);
                            let off = offset_base
                                .saturating_add(cluster_off)
                                .saturating_add(dim.increment.saturating_mul(i as u64));
                            (expanded, off)
                        })
                        .collect()
                } else {
                    vec![(
                        cluster_name.to_owned(),
                        offset_base.saturating_add(cluster_off),
                    )]
                };
                for (inst_name, inst_off) in instances {
                    let sub_prefix = if inst_name.is_empty() || inst_name.starts_with(periph_name) {
                        prefix.to_owned()
                    } else {
                        format!("{prefix}{inst_name}_")
                    };
                    parse_registers_container(
                        child,
                        periph_name,
                        periph_base,
                        inst_off,
                        &sub_prefix,
                        suffix,
                        cluster_props,
                        out,
                    );
                }
            }
            _ => {}
        }
    }
}

fn clone_registers_for_derived(
    source_regs: &[RegisterSpec],
    new_periph: &str,
    new_base: u64,
) -> Vec<RegisterSpec> {
    source_regs
        .iter()
        .map(|reg| {
            let mut cloned = reg.clone();
            cloned.peripheral = new_periph.to_owned();
            cloned.abs_addr = Some(new_base.saturating_add(cloned.offset));
            cloned
        })
        .collect()
}

/// Parses a CMSIS-SVD 1.1/1.2/1.3 XML string into canonical `SvdDeviceData`.
pub fn parse_svd_xml(
    xml: &str,
    file_name: &str,
    blake3_hex: String,
    size_bytes: u64,
) -> Result<SvdDeviceData, SvdError> {
    let doc = Document::parse(xml)?;
    let device = doc.root_element();
    if device.tag_name().name() != "device" {
        return Err(SvdError::Structure(format!(
            "expected root <device>, found <{}>",
            device.tag_name().name()
        )));
    }

    let device_name = child_text(device, "name").unwrap_or(file_name).to_owned();
    let vendor = child_text(device, "vendor").map(str::to_owned);
    let device_props = apply_props(device, InheritedProps::default());

    let Some(periphs_node) = device
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "peripherals")
    else {
        return Err(SvdError::Structure(
            "missing <peripherals> element".to_owned(),
        ));
    };

    let mut raw_periphs: Vec<(PeripheralSpec, Option<String>)> = Vec::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();

    for pnode in periphs_node
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "peripheral")
    {
        let Some(name) = child_text(pnode, "name") else {
            continue;
        };
        let derived_from = pnode.attribute("derivedFrom").map(str::to_owned);
        let group_name = child_text(pnode, "groupName").map(str::to_owned);
        let base_addr = child_text(pnode, "baseAddress")
            .and_then(parse_svd_u64)
            .unwrap_or(0);
        let description = child_text(pnode, "description")
            .map(normalize_ws)
            .unwrap_or_default();
        let prefix = child_text(pnode, "prependToName").unwrap_or("");
        let suffix = child_text(pnode, "appendToName").unwrap_or("");
        let p_props = apply_props(pnode, device_props);

        let mut registers = Vec::new();
        if let Some(regs_node) = pnode
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "registers")
        {
            parse_registers_container(
                regs_node,
                name,
                base_addr,
                0,
                prefix,
                suffix,
                p_props,
                &mut registers,
            );
        }

        let idx = raw_periphs.len();
        by_name.insert(name.to_owned(), idx);
        raw_periphs.push((
            PeripheralSpec {
                name: name.to_owned(),
                group_name,
                base_addr,
                description,
                source: DataSource::Svd,
                pdf_page: None,
                errata_refs: Vec::new(),
                registers,
            },
            derived_from,
        ));
    }

    let mut peripherals: Vec<PeripheralSpec> = raw_periphs.iter().map(|(p, _)| p.clone()).collect();
    for (idx, (_, derived_opt)) in raw_periphs.iter().enumerate() {
        if let Some(parent_name) = derived_opt {
            if let Some(&parent_idx) = by_name.get(parent_name) {
                if parent_idx != idx && peripherals[idx].registers.is_empty() {
                    let parent_regs = peripherals[parent_idx].registers.clone();
                    let parent_group = peripherals[parent_idx].group_name.clone();
                    let parent_desc = peripherals[parent_idx].description.clone();
                    let new_name = peripherals[idx].name.clone();
                    let new_base = peripherals[idx].base_addr;
                    peripherals[idx].registers =
                        clone_registers_for_derived(&parent_regs, &new_name, new_base);
                    if peripherals[idx].group_name.is_none() {
                        peripherals[idx].group_name = parent_group;
                    }
                    if peripherals[idx].description.is_empty() {
                        peripherals[idx].description = parent_desc;
                    }
                }
            }
        }
    }

    Ok(SvdDeviceData {
        device_name,
        vendor,
        artifact: SourceArtifact {
            kind: ArtifactKind::Svd,
            doc_kind: None,
            file_name: file_name.to_owned(),
            blake3_hex,
            size_bytes,
            page_count: None,
        },
        peripherals,
    })
}
