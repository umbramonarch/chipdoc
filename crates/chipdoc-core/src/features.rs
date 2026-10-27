use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

/// Runtime feature flags controlling extraction heuristics, parallelism, and observability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureFlag {
    ParallelPageExtraction,
    VisualBitboxDedup,
    DiagramLabelSuppression,
    MultipageTableStitching,
    HardwareXrefGraph,
    StructuredTelemetry,
    ErrorBreadcrumbs,
    StrictTableGrid,
}

impl FeatureFlag {
    /// Complete ordered list of all supported [`FeatureFlag`] variants.
    pub const ALL: [FeatureFlag; 8] = [
        Self::ParallelPageExtraction,
        Self::VisualBitboxDedup,
        Self::DiagramLabelSuppression,
        Self::MultipageTableStitching,
        Self::HardwareXrefGraph,
        Self::StructuredTelemetry,
        Self::ErrorBreadcrumbs,
        Self::StrictTableGrid,
    ];

    /// Returns the canonical `snake_case` identifier of this feature flag.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ParallelPageExtraction => "parallel_page_extraction",
            Self::VisualBitboxDedup => "visual_bitbox_dedup",
            Self::DiagramLabelSuppression => "diagram_label_suppression",
            Self::MultipageTableStitching => "multipage_table_stitching",
            Self::HardwareXrefGraph => "hardware_xref_graph",
            Self::StructuredTelemetry => "structured_telemetry",
            Self::ErrorBreadcrumbs => "error_breadcrumbs",
            Self::StrictTableGrid => "strict_table_grid",
        }
    }

    /// Alias for [`Self::as_str`].
    #[inline]
    pub const fn name(self) -> &'static str {
        self.as_str()
    }

    /// Returns whether this feature flag is enabled by default.
    #[inline]
    pub const fn default_enabled(self) -> bool {
        match self {
            Self::ParallelPageExtraction => true,
            Self::VisualBitboxDedup => true,
            Self::DiagramLabelSuppression => true,
            Self::MultipageTableStitching => true,
            Self::HardwareXrefGraph => true,
            Self::StructuredTelemetry => false,
            Self::ErrorBreadcrumbs => true,
            Self::StrictTableGrid => false,
        }
    }

    /// Returns a human-readable description of the feature flag's behavior.
    #[inline]
    pub const fn description(self) -> &'static str {
        match self {
            Self::ParallelPageExtraction => {
                "Execute per-page table, register bit-box, and figure detection in parallel via Rayon"
            }
            Self::VisualBitboxDedup => {
                "Suppress redundant 16-/32-bit visual register bit-box header rows above bitfield tables"
            }
            Self::DiagramLabelSuppression => {
                "Suppress scrambled text spans located inside detected vector/raster figure bounding boxes"
            }
            Self::MultipageTableStitching => {
                "Merge multi-page (continued) tables across consecutive pages into single Markdown tables"
            }
            Self::HardwareXrefGraph => {
                "Build and emit the cross-reference graph (index/xref.tsv) linking pins, registers, and tables"
            }
            Self::StructuredTelemetry => {
                "Collect and emit W3C distributed trace spans and stage duration metrics during operations"
            }
            Self::ErrorBreadcrumbs => {
                "Record contextual pipeline breadcrumbs and structured error envelopes on failures"
            }
            Self::StrictTableGrid => {
                "Require closed vector grid borders before falling back to coordinate-aligned table clustering"
            }
        }
    }

    /// Parses a feature flag name case-insensitively, accepting `-` or `_` separators.
    pub fn from_name(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase().replace('-', "_");
        match normalized.as_str() {
            "parallel_page_extraction" => Some(Self::ParallelPageExtraction),
            "visual_bitbox_dedup" => Some(Self::VisualBitboxDedup),
            "diagram_label_suppression" => Some(Self::DiagramLabelSuppression),
            "multipage_table_stitching" => Some(Self::MultipageTableStitching),
            "hardware_xref_graph" => Some(Self::HardwareXrefGraph),
            "structured_telemetry" => Some(Self::StructuredTelemetry),
            "error_breadcrumbs" => Some(Self::ErrorBreadcrumbs),
            "strict_table_grid" => Some(Self::StrictTableGrid),
            _ => None,
        }
    }
}

impl fmt::Display for FeatureFlag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FeatureFlag {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_name(s).ok_or_else(|| format!("unknown feature flag: {}", s.trim()))
    }
}

/// Diagnostic descriptor for a single feature flag's current and default state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureFlagInfo {
    pub name: String,
    pub enabled: bool,
    pub default_enabled: bool,
    pub description: String,
}

/// Runtime feature flag registry with environment (`CHIPDOC_FEATURES`) and CLI override support.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureFlags {
    flags: BTreeMap<FeatureFlag, bool>,
}

impl Default for FeatureFlags {
    fn default() -> Self {
        let mut flags = BTreeMap::new();
        for flag in FeatureFlag::ALL {
            flags.insert(flag, flag.default_enabled());
        }
        Self { flags }
    }
}

impl FeatureFlags {
    /// Creates a `FeatureFlags` set initialized with canonical defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads defaults and applies any overrides from the `CHIPDOC_FEATURES` environment variable.
    pub fn from_env() -> Self {
        let mut flags = Self::default();
        if let Ok(spec) = std::env::var("CHIPDOC_FEATURES") {
            flags.apply_overrides(&spec);
        }
        flags
    }

    /// Loads defaults, applies `CHIPDOC_FEATURES`, and then applies optional CLI `spec` overrides.
    pub fn from_env_and_overrides(cli_spec: Option<&str>) -> Self {
        let mut flags = Self::from_env();
        if let Some(spec) = cli_spec {
            flags.apply_overrides(spec);
        }
        flags
    }

    /// Parses a comma-separated feature override specification on top of the default flag set.
    pub fn parse_feature_overrides(spec: &str) -> Self {
        let mut flags = Self::default();
        flags.apply_overrides(spec);
        flags
    }

    /// Applies a comma-separated override specification in place.
    ///
    /// Supported token forms:
    /// - `all` / `+all` / `*=true`: enable every flag
    /// - `none` / `-all` / `*=false`: disable every flag
    /// - `defaults` / `default`: reset every flag to its default
    /// - `+flag_name` or `flag_name`: enable `flag_name`
    /// - `-flag_name` or `!flag_name`: disable `flag_name`
    /// - `flag_name=true|1|on|yes` / `flag_name=false|0|off|no`
    ///
    /// Returns a list of unrecognized tokens (empty when all tokens are valid).
    pub fn apply_overrides(&mut self, spec: &str) -> Vec<String> {
        let mut unknown = Vec::new();
        for raw_token in spec.split(',') {
            let token = raw_token.trim();
            if token.is_empty() {
                continue;
            }
            if !self.apply_single_token(token) {
                unknown.push(token.to_string());
            }
        }
        unknown
    }

    fn apply_single_token(&mut self, token: &str) -> bool {
        let lower = token.to_ascii_lowercase();
        match lower.as_str() {
            "all" | "+all" | "*=true" => {
                self.set_all(true);
                return true;
            }
            "none" | "-all" | "!all" | "*=false" => {
                self.set_all(false);
                return true;
            }
            "default" | "defaults" => {
                *self = Self::default();
                return true;
            }
            _ => {}
        }

        if let Some((k, v)) = token.split_once('=') {
            let Some(flag) = FeatureFlag::from_name(k) else {
                return false;
            };
            let Some(enabled) = parse_bool_token(v) else {
                return false;
            };
            self.set(flag, enabled);
            return true;
        }

        if let Some(stripped) = token.strip_prefix('+') {
            if let Some(flag) = FeatureFlag::from_name(stripped) {
                self.set(flag, true);
                return true;
            }
            return false;
        }

        if let Some(stripped) = token.strip_prefix('-').or_else(|| token.strip_prefix('!')) {
            if let Some(flag) = FeatureFlag::from_name(stripped) {
                self.set(flag, false);
                return true;
            }
            return false;
        }

        if let Some(flag) = FeatureFlag::from_name(token) {
            self.set(flag, true);
            return true;
        }

        false
    }

    fn set_all(&mut self, enabled: bool) {
        for flag in FeatureFlag::ALL {
            self.flags.insert(flag, enabled);
        }
    }

    /// Returns whether `flag` is currently enabled.
    #[inline]
    pub fn is_enabled(&self, flag: FeatureFlag) -> bool {
        self.flags
            .get(&flag)
            .copied()
            .unwrap_or_else(|| flag.default_enabled())
    }

    /// Looks up a flag by string name and returns its enabled state if recognized.
    pub fn is_enabled_by_name(&self, name: &str) -> Option<bool> {
        FeatureFlag::from_name(name).map(|f| self.is_enabled(f))
    }

    /// Explicitly sets the state of `flag`.
    #[inline]
    pub fn set(&mut self, flag: FeatureFlag, enabled: bool) {
        self.flags.insert(flag, enabled);
    }

    /// Returns all flags and their current boolean states keyed by canonical `snake_case` name.
    pub fn as_map(&self) -> BTreeMap<String, bool> {
        FeatureFlag::ALL
            .iter()
            .map(|&flag| (flag.as_str().to_string(), self.is_enabled(flag)))
            .collect()
    }

    /// Returns structured metadata and active states for all feature flags.
    pub fn describe_all(&self) -> Vec<FeatureFlagInfo> {
        FeatureFlag::ALL
            .iter()
            .map(|&flag| FeatureFlagInfo {
                name: flag.as_str().to_string(),
                enabled: self.is_enabled(flag),
                default_enabled: flag.default_enabled(),
                description: flag.description().to_string(),
            })
            .collect()
    }
}

/// Parses a comma-separated feature override specification on top of the default [`FeatureFlags`].
pub fn parse_feature_overrides(spec: &str) -> FeatureFlags {
    FeatureFlags::parse_feature_overrides(spec)
}

fn parse_bool_token(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" | "enabled" => Some(true),
        "0" | "false" | "no" | "off" | "disabled" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_feature_flags() {
        let flags = FeatureFlags::new();
        assert!(flags.is_enabled(FeatureFlag::ParallelPageExtraction));
        assert!(flags.is_enabled(FeatureFlag::VisualBitboxDedup));
        assert!(flags.is_enabled(FeatureFlag::DiagramLabelSuppression));
        assert!(flags.is_enabled(FeatureFlag::MultipageTableStitching));
        assert!(flags.is_enabled(FeatureFlag::HardwareXrefGraph));
        assert!(!flags.is_enabled(FeatureFlag::StructuredTelemetry));
        assert!(flags.is_enabled(FeatureFlag::ErrorBreadcrumbs));
        assert!(!flags.is_enabled(FeatureFlag::StrictTableGrid));

        let all_info = flags.describe_all();
        assert_eq!(all_info.len(), 8);
    }

    #[test]
    fn test_parse_feature_overrides_spec() {
        let flags = parse_feature_overrides(
            "+strict_table_grid,-visual_bitbox_dedup,structured_telemetry=true,parallel_page_extraction=false",
        );

        assert!(flags.is_enabled(FeatureFlag::StrictTableGrid));
        assert!(!flags.is_enabled(FeatureFlag::VisualBitboxDedup));
        assert!(flags.is_enabled(FeatureFlag::StructuredTelemetry));
        assert!(!flags.is_enabled(FeatureFlag::ParallelPageExtraction));
        assert!(flags.is_enabled(FeatureFlag::HardwareXrefGraph));
    }

    #[test]
    fn test_all_none_and_unknown_tokens() {
        let mut flags = FeatureFlags::new();
        let unknown = flags.apply_overrides("none,+hardware_xref_graph,nonexistent_flag");
        assert_eq!(unknown, vec!["nonexistent_flag".to_string()]);
        assert!(!flags.is_enabled(FeatureFlag::ParallelPageExtraction));
        assert!(flags.is_enabled(FeatureFlag::HardwareXrefGraph));

        flags.apply_overrides("all");
        for f in FeatureFlag::ALL {
            assert!(flags.is_enabled(f));
        }
    }

    #[test]
    fn test_as_map_and_json_serialization() {
        let flags = parse_feature_overrides("+strict_table_grid,-error_breadcrumbs");
        let map = flags.as_map();
        assert_eq!(map.get("strict_table_grid"), Some(&true));
        assert_eq!(map.get("error_breadcrumbs"), Some(&false));

        let serialized = serde_json::to_string(&flags).expect("serialize FeatureFlags");
        let round_trip: FeatureFlags =
            serde_json::from_str(&serialized).expect("deserialize FeatureFlags");
        assert_eq!(flags, round_trip);
    }
}
