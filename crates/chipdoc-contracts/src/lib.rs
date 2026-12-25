pub mod merge;
pub mod model;
pub mod oracle;
pub mod schema;

pub use merge::{
    merge_sources, normalize_hex_key, normalize_symbol_key, MergeInput, PdfDeviceData,
    SvdDeviceData,
};
pub use model::{
    compile_regex, parse_access_semantics, ArtifactKind, CalibrationMetrics, CalibrationReport,
    CalibrationVerdict, ContractError, DataSource, DeviceBundle, DocumentKind, ElectricalParamRow,
    EnumValueSpec, ErrataItemSpec, ExtractedTableSpec, FieldSpec, OnWrite, PeripheralSpec,
    PinAltFuncSpec, PinDirection, PinSpec, RegisterSpec, SectionOutlineSpec, SourceArtifact,
    SvdPdfDiscrepancy, SwAccess, TableCategory, SCHEMA_VERSION,
};
pub use oracle::{evaluate_calibration_oracle, OracleSignals};
pub use schema::{device_bundle_json_schema, query_response_json_schema};
