use crate::model::SCHEMA_VERSION;
use serde_json::{json, Value};

fn register_schema_defs() -> Value {
    json!({
        "DataSource": { "type": "string", "enum": ["svd", "pdf", "merged"] },
        "SwAccess": { "type": "string", "enum": ["RO", "RW", "WO", "W1", "RW1"] },
        "OnWrite": { "type": "string", "enum": ["none", "woclr", "woset", "wot"] },
        "SourceArtifact": {
            "type": "object",
            "additionalProperties": false,
            "required": ["kind", "doc_kind", "file_name", "blake3_hex", "size_bytes", "page_count"],
            "properties": {
                "kind": { "type": "string", "enum": ["svd", "pdf"] },
                "doc_kind": { "type": ["string", "null"] },
                "file_name": { "type": "string" },
                "blake3_hex": { "type": "string", "pattern": "^[0-9a-f]{64}$" },
                "size_bytes": { "type": "integer", "minimum": 0 },
                "page_count": { "type": ["integer", "null"], "minimum": 0 }
            }
        },
        "EnumValueSpec": {
            "type": "object",
            "additionalProperties": false,
            "required": ["name", "value", "description"],
            "properties": {
                "name": { "type": "string" },
                "value": { "type": "integer", "minimum": 0 },
                "description": { "type": "string" }
            }
        },
        "FieldSpec": {
            "type": "object",
            "additionalProperties": false,
            "required": [
                "name", "lsb", "msb", "sw_access", "on_write", "reset_value",
                "description", "source", "pdf_page", "enumerated_values", "errata_refs"
            ],
            "properties": {
                "name": { "type": "string" },
                "lsb": { "type": "integer", "minimum": 0, "maximum": 63 },
                "msb": { "type": "integer", "minimum": 0, "maximum": 63 },
                "sw_access": { "$ref": "#/$defs/SwAccess" },
                "on_write": { "$ref": "#/$defs/OnWrite" },
                "reset_value": { "type": ["integer", "null"], "minimum": 0 },
                "description": { "type": "string" },
                "source": { "$ref": "#/$defs/DataSource" },
                "pdf_page": { "type": ["integer", "null"], "minimum": 1 },
                "enumerated_values": { "type": "array", "items": { "$ref": "#/$defs/EnumValueSpec" } },
                "errata_refs": { "type": "array", "items": { "type": "string" } }
            }
        },
        "RegisterSpec": {
            "type": "object",
            "additionalProperties": false,
            "required": [
                "peripheral", "name", "aliases", "offset", "abs_addr", "width_bits",
                "reset_value", "sw_access", "on_write", "description", "source",
                "pdf_page", "errata_refs", "fields"
            ],
            "properties": {
                "peripheral": { "type": "string" },
                "name": { "type": "string" },
                "aliases": { "type": "array", "items": { "type": "string" } },
                "offset": { "type": "integer", "minimum": 0 },
                "abs_addr": { "type": ["integer", "null"], "minimum": 0 },
                "width_bits": { "type": "integer", "minimum": 1 },
                "reset_value": { "type": ["integer", "null"], "minimum": 0 },
                "sw_access": { "$ref": "#/$defs/SwAccess" },
                "on_write": { "$ref": "#/$defs/OnWrite" },
                "description": { "type": "string" },
                "source": { "$ref": "#/$defs/DataSource" },
                "pdf_page": { "type": ["integer", "null"], "minimum": 1 },
                "errata_refs": { "type": "array", "items": { "type": "string" } },
                "fields": { "type": "array", "items": { "$ref": "#/$defs/FieldSpec" } }
            }
        },
        "PeripheralSpec": {
            "type": "object",
            "additionalProperties": false,
            "required": [
                "name", "group_name", "base_addr", "description",
                "source", "pdf_page", "errata_refs", "registers"
            ],
            "properties": {
                "name": { "type": "string" },
                "group_name": { "type": ["string", "null"] },
                "base_addr": { "type": "integer", "minimum": 0 },
                "description": { "type": "string" },
                "source": { "$ref": "#/$defs/DataSource" },
                "pdf_page": { "type": ["integer", "null"], "minimum": 1 },
                "errata_refs": { "type": "array", "items": { "type": "string" } },
                "registers": { "type": "array", "items": { "$ref": "#/$defs/RegisterSpec" } }
            }
        }
    })
}

fn pin_and_doc_schema_defs() -> Value {
    json!({
        "PinAltFuncSpec": {
            "type": "object",
            "additionalProperties": false,
            "required": ["mux_slot", "signal_name", "peripheral", "direction", "notes", "pdf_page"],
            "properties": {
                "mux_slot": { "type": "string" },
                "signal_name": { "type": "string" },
                "peripheral": { "type": ["string", "null"] },
                "direction": { "type": "string", "enum": ["input", "output", "in_out", "power", "ground", "analog", "unknown"] },
                "notes": { "type": "string" },
                "pdf_page": { "type": "integer", "minimum": 1 }
            }
        },
        "PinSpec": {
            "type": "object",
            "additionalProperties": false,
            "required": [
                "pin_name", "package_pins", "pin_type", "io_structure", "iomux_reg",
                "iomux_addr", "five_volt_tolerant", "alt_functions", "pdf_page", "errata_refs"
            ],
            "properties": {
                "pin_name": { "type": "string" },
                "package_pins": { "type": "array", "items": { "type": "string" } },
                "pin_type": { "type": "string" },
                "io_structure": { "type": ["string", "null"] },
                "iomux_reg": { "type": ["string", "null"] },
                "iomux_addr": { "type": ["integer", "null"], "minimum": 0 },
                "five_volt_tolerant": { "type": ["boolean", "null"] },
                "alt_functions": { "type": "array", "items": { "$ref": "#/$defs/PinAltFuncSpec" } },
                "pdf_page": { "type": "integer", "minimum": 1 },
                "errata_refs": { "type": "array", "items": { "type": "string" } }
            }
        },
        "ElectricalParamRow": {
            "type": "object",
            "additionalProperties": false,
            "required": ["section", "symbol", "parameter", "condition", "min", "typ", "max", "unit", "pdf_page"],
            "properties": {
                "section": { "type": "string" },
                "symbol": { "type": ["string", "null"] },
                "parameter": { "type": "string" },
                "condition": { "type": "string" },
                "min": { "type": ["string", "null"] },
                "typ": { "type": ["string", "null"] },
                "max": { "type": ["string", "null"] },
                "unit": { "type": ["string", "null"] },
                "pdf_page": { "type": "integer", "minimum": 1 }
            }
        },
        "ExtractedTableSpec": {
            "type": "object",
            "additionalProperties": false,
            "required": ["id", "caption", "category", "page_start", "page_end", "headers", "rows"],
            "properties": {
                "id": { "type": "string" },
                "caption": { "type": "string" },
                "category": { "type": "string", "enum": ["pin_mux", "electrical", "register_map", "bitfield", "errata", "memory_map", "general"] },
                "page_start": { "type": "integer", "minimum": 1 },
                "page_end": { "type": "integer", "minimum": 1 },
                "headers": { "type": "array", "items": { "type": "string" } },
                "rows": { "type": "array", "items": { "type": "array", "items": { "type": "string" } } }
            }
        },
        "ErrataItemSpec": {
            "type": "object",
            "additionalProperties": false,
            "required": ["errata_id", "title", "severity", "affected_peripherals", "affected_registers", "description", "pdf_page"],
            "properties": {
                "errata_id": { "type": "string" },
                "title": { "type": "string" },
                "severity": { "type": "string" },
                "affected_peripherals": { "type": "array", "items": { "type": "string" } },
                "affected_registers": { "type": "array", "items": { "type": "string" } },
                "description": { "type": "string" },
                "pdf_page": { "type": "integer", "minimum": 1 }
            }
        },
        "SectionOutlineSpec": {
            "type": "object",
            "additionalProperties": false,
            "required": ["level", "title", "start_page", "end_page"],
            "properties": {
                "level": { "type": "integer", "minimum": 0 },
                "title": { "type": "string" },
                "start_page": { "type": "integer", "minimum": 1 },
                "end_page": { "type": "integer", "minimum": 1 }
            }
        },
        "CalibrationReport": {
            "type": "object",
            "additionalProperties": false,
            "required": ["verdict", "score", "metrics", "discrepancies", "reasons"],
            "properties": {
                "verdict": { "type": "string", "enum": ["verified", "degraded", "failed_calibration"] },
                "score": { "type": "integer", "minimum": 0, "maximum": 100 },
                "metrics": { "type": "object" },
                "discrepancies": { "type": "array" },
                "reasons": { "type": "array", "items": { "type": "string" } }
            }
        }
    })
}

/// Returns a Draft 2020-12 JSON Schema matching [`crate::model::DeviceBundle`].
pub fn device_bundle_json_schema() -> Value {
    let mut defs = serde_json::Map::new();
    if let Value::Object(map) = register_schema_defs() {
        defs.extend(map);
    }
    if let Value::Object(map) = pin_and_doc_schema_defs() {
        defs.extend(map);
    }
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://github.com/umbramonarch/chipdoc/schemas/device-bundle-v2.json",
        "title": "DeviceBundle",
        "type": "object",
        "additionalProperties": false,
        "required": [
            "schema_version",
            "device_id",
            "device_name",
            "vendor",
            "artifacts",
            "peripherals",
            "pins",
            "electrical_params",
            "tables",
            "errata",
            "sections",
            "calibration"
        ],
        "properties": {
            "schema_version": { "type": "integer", "const": SCHEMA_VERSION },
            "device_id": { "type": "string" },
            "device_name": { "type": "string" },
            "vendor": { "type": ["string", "null"] },
            "artifacts": { "type": "array", "items": { "$ref": "#/$defs/SourceArtifact" } },
            "peripherals": { "type": "array", "items": { "$ref": "#/$defs/PeripheralSpec" } },
            "pins": { "type": "array", "items": { "$ref": "#/$defs/PinSpec" } },
            "electrical_params": { "type": "array", "items": { "$ref": "#/$defs/ElectricalParamRow" } },
            "tables": { "type": "array", "items": { "$ref": "#/$defs/ExtractedTableSpec" } },
            "errata": { "type": "array", "items": { "$ref": "#/$defs/ErrataItemSpec" } },
            "sections": { "type": "array", "items": { "$ref": "#/$defs/SectionOutlineSpec" } },
            "calibration": { "$ref": "#/$defs/CalibrationReport" }
        },
        "$defs": defs
    })
}

/// Returns a Draft 2020-12 JSON Schema envelope for 1-turn CLI `--json` responses.
pub fn query_response_json_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://github.com/umbramonarch/chipdoc/schemas/query-response-v2.json",
        "title": "ChipdocQueryResponse",
        "type": "object",
        "additionalProperties": false,
        "required": ["schema_version", "backend", "query", "elapsed_us", "count", "results"],
        "properties": {
            "schema_version": { "type": "integer", "const": SCHEMA_VERSION },
            "backend": { "type": "string", "enum": ["sqlite", "json-tsv"] },
            "query": { "type": "string" },
            "elapsed_us": { "type": "integer", "minimum": 0 },
            "count": { "type": "integer", "minimum": 0 },
            "results": { "type": "array" }
        }
    })
}
