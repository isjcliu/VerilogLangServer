use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lsp_types::FormattingOptions;
use serde_json::{json, Map, Value};

use crate::dialect::Dialect;
use crate::formatter::ExtendedFormatConfig;

pub const DEFAULT_INDENT_WIDTH: u32 = 4;
pub const MIN_INDENT_WIDTH: u32 = 1;
pub const MAX_INDENT_WIDTH: u32 = 8;
/// Maximum number of `workspace.includePaths` entries.
pub const MAX_WORKSPACE_INCLUDE_PATHS: usize = 64;

/// Name of the config directory under the OS config root.
pub const CONFIG_DIR_NAME: &str = "verilog-lang-server";
/// Name of the persisted config file.
pub const CONFIG_FILE_NAME: &str = "config.json";
/// Environment variable overriding the default config path.
pub const CONFIG_ENV_VAR: &str = "VERILOG_LS_CONFIG";

/// Resolved formatting configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatConfig {
    pub indent_width: u32,
    pub use_tabs: bool,
}

impl Default for FormatConfig {
    fn default() -> Self {
        Self {
            indent_width: DEFAULT_INDENT_WIDTH,
            use_tabs: false,
        }
    }
}

/// Raw value captured from `initializationOptions.format`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitSetting<T> {
    /// Not provided in initializationOptions.
    Unset,
    /// Provided with a valid value.
    Valid(T),
    /// Provided with an invalid value (falls back to default).
    Invalid,
}

/// Format options extracted from `initialize.initializationOptions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InitFormatOptions {
    pub indent_width: InitSetting<u32>,
    pub use_tabs: InitSetting<bool>,
    pub align_ports: InitSetting<bool>,
    pub align_assignments: InitSetting<bool>,
    pub space_around_operators: InitSetting<bool>,
    pub indent_comments: InitSetting<bool>,
    pub align_comments: InitSetting<bool>,
}

impl Default for InitFormatOptions {
    fn default() -> Self {
        Self {
            indent_width: InitSetting::Unset,
            use_tabs: InitSetting::Unset,
            align_ports: InitSetting::Unset,
            align_assignments: InitSetting::Unset,
            space_around_operators: InitSetting::Unset,
            indent_comments: InitSetting::Unset,
            align_comments: InitSetting::Unset,
        }
    }
}

impl InitFormatOptions {
    /// Parse `initializationOptions.format` tolerantly.
    /// Unknown keys or invalid values never fail initialization.
    pub fn from_init_options(value: Option<&Value>) -> Self {
        let Some(root) = value.and_then(|v| v.as_object()) else {
            return Self::default();
        };
        let Some(format_obj) = root.get("format").and_then(|v| v.as_object()) else {
            return Self::default();
        };

        let indent_width = match format_obj.get("indentWidth") {
            None | Some(Value::Null) => InitSetting::Unset,
            Some(v) => match parse_valid_indent_width(v) {
                Some(w) => InitSetting::Valid(w),
                None => InitSetting::Invalid,
            },
        };

        let use_tabs = match format_obj.get("useTabs") {
            None | Some(Value::Null) => InitSetting::Unset,
            Some(Value::Bool(b)) => InitSetting::Valid(*b),
            Some(_) => InitSetting::Invalid,
        };

        let parse_bool = |key: &str| match format_obj.get(key) {
            None | Some(Value::Null) => InitSetting::Unset,
            Some(Value::Bool(b)) => InitSetting::Valid(*b),
            Some(_) => InitSetting::Invalid,
        };
        let align_ports = parse_bool("alignPorts");
        let align_assignments = parse_bool("alignAssignments");
        let space_around_operators = parse_bool("spaceAroundOperators");
        let indent_comments = parse_bool("indentComments");
        let align_comments = parse_bool("alignComments");

        Self {
            indent_width,
            use_tabs,
            align_ports,
            align_assignments,
            space_around_operators,
            indent_comments,
            align_comments,
        }
    }

    /// Resolve effective formatting configuration by combining:
    /// 1. `initializationOptions.format` (per-item override)
    /// 2. LSP request `FormattingOptions` (`tab_size`, `!insert_spaces`)
    /// 3. Built-in default (`indent_width = 4`, `use_tabs = false`)
    ///
    /// Invalid items fall back to default.
    pub fn resolve(&self, req: &FormattingOptions) -> FormatConfig {
        let indent_width = match self.indent_width {
            InitSetting::Valid(w) => w,
            InitSetting::Invalid => DEFAULT_INDENT_WIDTH,
            InitSetting::Unset => {
                if (MIN_INDENT_WIDTH..=MAX_INDENT_WIDTH).contains(&req.tab_size) {
                    req.tab_size
                } else {
                    DEFAULT_INDENT_WIDTH
                }
            }
        };

        let use_tabs = match self.use_tabs {
            InitSetting::Valid(b) => b,
            InitSetting::Invalid => false,
            InitSetting::Unset => !req.insert_spaces,
        };

        FormatConfig {
            indent_width,
            use_tabs,
        }
    }

    /// Resolve the initialization options without an LSP request layer
    /// (valid init values override built-in defaults 4 spaces / no tabs).
    pub fn resolve_default(&self) -> FormatConfig {
        let indent_width = match self.indent_width {
            InitSetting::Valid(w) => w,
            InitSetting::Invalid => DEFAULT_INDENT_WIDTH,
            InitSetting::Unset => DEFAULT_INDENT_WIDTH,
        };
        let use_tabs = match self.use_tabs {
            InitSetting::Valid(b) => b,
            InitSetting::Invalid => false,
            InitSetting::Unset => false,
        };
        FormatConfig {
            indent_width,
            use_tabs,
        }
    }

    fn resolve_ext_bool(setting: InitSetting<bool>) -> bool {
        match setting {
            InitSetting::Valid(b) => b,
            InitSetting::Invalid | InitSetting::Unset => false,
        }
    }

    /// Resolve extended formatting options with the Phase 4 priority chain:
    /// initializationOptions.format (valid wins, invalid falls back to the
    /// built-in default) > LSP request FormattingOptions (indent/tabs only)
    /// > built-in defaults. Persisted config is layered by
    /// > `PersistedConfig::apply_to_extended_format`.
    pub fn resolve_extended(&self, req: &FormattingOptions) -> ExtendedFormatConfig {
        let legacy = self.resolve(req);
        ExtendedFormatConfig {
            indent_width: legacy.indent_width,
            use_tabs: legacy.use_tabs,
            align_ports: Self::resolve_ext_bool(self.align_ports),
            align_assignments: Self::resolve_ext_bool(self.align_assignments),
            space_around_operators: Self::resolve_ext_bool(self.space_around_operators),
            indent_comments: Self::resolve_ext_bool(self.indent_comments),
            align_comments: Self::resolve_ext_bool(self.align_comments),
        }
    }

    /// Resolve extended formatting options without an LSP request layer.
    pub fn resolve_default_extended(&self) -> ExtendedFormatConfig {
        let legacy = self.resolve_default();
        ExtendedFormatConfig {
            indent_width: legacy.indent_width,
            use_tabs: legacy.use_tabs,
            align_ports: Self::resolve_ext_bool(self.align_ports),
            align_assignments: Self::resolve_ext_bool(self.align_assignments),
            space_around_operators: Self::resolve_ext_bool(self.space_around_operators),
            indent_comments: Self::resolve_ext_bool(self.indent_comments),
            align_comments: Self::resolve_ext_bool(self.align_comments),
        }
    }
}

/// Parse a JSON value as a valid `format.indentWidth` (`1..=8` integer).
pub fn parse_valid_indent_width(v: &Value) -> Option<u32> {
    let n = v.as_u64()?;
    if n >= MIN_INDENT_WIDTH as u64 && n <= MAX_INDENT_WIDTH as u64 {
        Some(n as u32)
    } else {
        None
    }
}

/// Dialect selection mode stored in the persisted configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DialectMode {
    /// Detect dialect from document `languageId` and URI (R1 behavior).
    #[default]
    Auto,
    /// Force Verilog-2005 keyword/formatting rules.
    Verilog,
    /// Force SystemVerilog-2017 keyword/formatting rules.
    SystemVerilog,
}

impl DialectMode {
    /// Canonical string representation used in JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            DialectMode::Auto => "auto",
            DialectMode::Verilog => "verilog",
            DialectMode::SystemVerilog => "systemverilog",
        }
    }

    /// Parse an exact, case-sensitive mode string.
    pub fn parse_exact(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(DialectMode::Auto),
            "verilog" => Some(DialectMode::Verilog),
            "systemverilog" => Some(DialectMode::SystemVerilog),
            _ => None,
        }
    }

    /// Resolve the effective dialect given the document's auto-detected dialect.
    pub fn resolve(self, auto: Dialect) -> Dialect {
        match self {
            DialectMode::Auto => auto,
            DialectMode::Verilog => Dialect::Verilog,
            DialectMode::SystemVerilog => Dialect::SystemVerilog,
        }
    }
}

/// Formatting settings as exposed by the GUI and persisted config file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatSettings {
    pub indent_width: u32,
    pub use_tabs: bool,
    pub align_ports: bool,
    pub align_assignments: bool,
    pub space_around_operators: bool,
    pub indent_comments: bool,
    pub align_comments: bool,
}

impl Default for FormatSettings {
    fn default() -> Self {
        Self {
            indent_width: DEFAULT_INDENT_WIDTH,
            use_tabs: false,
            align_ports: false,
            align_assignments: false,
            space_around_operators: false,
            indent_comments: false,
            align_comments: false,
        }
    }
}

impl FormatSettings {
    pub fn to_format_config(self) -> FormatConfig {
        FormatConfig {
            indent_width: self.indent_width,
            use_tabs: self.use_tabs,
        }
    }

    pub fn to_extended_format_config(self) -> ExtendedFormatConfig {
        ExtendedFormatConfig {
            indent_width: self.indent_width,
            use_tabs: self.use_tabs,
            align_ports: self.align_ports,
            align_assignments: self.align_assignments,
            space_around_operators: self.space_around_operators,
            indent_comments: self.indent_comments,
            align_comments: self.align_comments,
        }
    }
}

/// Language feature switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeatureSettings {
    pub semantic_tokens: bool,
    pub semantic_tokens_enhanced: bool,
    pub completion: bool,
    pub formatting: bool,
    pub diagnostics: bool,
    pub navigation: bool,
    pub refactor: bool,
}

impl Default for FeatureSettings {
    fn default() -> Self {
        Self {
            semantic_tokens: true,
            semantic_tokens_enhanced: false,
            completion: true,
            formatting: true,
            diagnostics: true,
            navigation: true,
            refactor: true,
        }
    }
}

/// Workspace index configuration.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkspaceSettings {
    pub include_paths: Vec<String>,
    pub filelist: String,
}

/// Complete effective configuration (defaults plus persisted overrides).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppConfig {
    pub format: FormatSettings,
    pub features: FeatureSettings,
    pub dialect_mode: DialectMode,
    pub workspace: WorkspaceSettings,
}

/// Validation failure returned when strict config parsing rejects a payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigValidationError {
    pub error: String,
    pub fields: Vec<String>,
}

impl AppConfig {
    /// Serialize to the canonical API JSON shape.
    pub fn to_json_value(&self) -> Value {
        json!({
            "format": {
                "indentWidth": self.format.indent_width,
                "useTabs": self.format.use_tabs,
                "alignPorts": self.format.align_ports,
                "alignAssignments": self.format.align_assignments,
                "spaceAroundOperators": self.format.space_around_operators,
                "indentComments": self.format.indent_comments,
                "alignComments": self.format.align_comments
            },
            "features": {
                "semanticTokens": self.features.semantic_tokens,
                "semanticTokensEnhanced": self.features.semantic_tokens_enhanced,
                "completion": self.features.completion,
                "formatting": self.features.formatting,
                "diagnostics": self.features.diagnostics,
                "navigation": self.features.navigation,
                "refactor": self.features.refactor
            },
            "dialect": {
                "mode": self.dialect_mode.as_str()
            },
            "workspace": {
                "includePaths": self.workspace.include_paths,
                "filelist": self.workspace.filelist
            }
        })
    }

    /// Canonical pretty JSON plus trailing newline written to disk.
    pub fn to_storage_json_string(&self) -> String {
        let mut s = serde_json::to_string_pretty(&self.to_json_value())
            .unwrap_or_else(|_| self.to_json_value().to_string());
        s.push('\n');
        s
    }

    /// Strictly parse a complete config JSON payload.
    ///
    /// Rejects non-object roots, missing fields, unknown fields (at root or
    /// inside any section), wrong types, out-of-range values, and invalid
    /// dialect modes. All problems are collected into `fields`.
    pub fn parse_strict_json(body: &[u8]) -> Result<Self, ConfigValidationError> {
        let value: Value = serde_json::from_slice(body).map_err(|e| ConfigValidationError {
            error: format!("请求体不是合法 JSON: {e}"),
            fields: Vec::new(),
        })?;
        Self::parse_strict_value(&value)
    }

    /// Strict validation of an already parsed JSON value.
    pub fn parse_strict_value(value: &Value) -> Result<Self, ConfigValidationError> {
        let Some(root) = value.as_object() else {
            return Err(ConfigValidationError {
                error: "配置根节点必须是 JSON 对象".to_string(),
                fields: vec!["<root>".to_string()],
            });
        };

        let mut fields: Vec<String> = Vec::new();
        for key in root.keys() {
            if !matches!(
                key.as_str(),
                "format" | "features" | "dialect" | "workspace"
            ) {
                fields.push(key.clone());
            }
        }

        let mut format = FormatSettings::default();
        let format_section = root.get("format");
        if format_section.is_none() {
            fields.push("format".to_string());
        } else if let Some(obj) = format_section.and_then(|v| v.as_object()) {
            for key in obj.keys() {
                if !matches!(
                    key.as_str(),
                    "indentWidth"
                        | "useTabs"
                        | "alignPorts"
                        | "alignAssignments"
                        | "spaceAroundOperators"
                        | "indentComments"
                        | "alignComments"
                ) {
                    fields.push(format!("format.{key}"));
                }
            }
            match obj.get("indentWidth") {
                Some(v) => match parse_valid_indent_width(v) {
                    Some(w) => format.indent_width = w,
                    None => fields.push("format.indentWidth".to_string()),
                },
                None => fields.push("format.indentWidth".to_string()),
            }
            match obj.get("useTabs") {
                Some(Value::Bool(b)) => format.use_tabs = *b,
                Some(_) => fields.push("format.useTabs".to_string()),
                None => fields.push("format.useTabs".to_string()),
            }
            // Optional Phase 4 booleans: older payloads may omit them (false),
            // but present non-boolean values are strictly rejected.
            for (key, slot) in [
                ("alignPorts", &mut format.align_ports),
                ("alignAssignments", &mut format.align_assignments),
                ("spaceAroundOperators", &mut format.space_around_operators),
                ("indentComments", &mut format.indent_comments),
                ("alignComments", &mut format.align_comments),
            ] {
                match obj.get(key) {
                    Some(Value::Bool(b)) => *slot = *b,
                    Some(_) => fields.push(format!("format.{key}")),
                    None => {}
                }
            }
        } else {
            fields.push("format".to_string());
        }

        let mut features = FeatureSettings::default();
        let features_section = root.get("features");
        if features_section.is_none() {
            fields.push("features".to_string());
        } else if let Some(obj) = features_section.and_then(|v| v.as_object()) {
            for key in obj.keys() {
                if !matches!(
                    key.as_str(),
                    "semanticTokens"
                        | "semanticTokensEnhanced"
                        | "completion"
                        | "formatting"
                        | "diagnostics"
                        | "navigation"
                        | "refactor"
                ) {
                    fields.push(format!("features.{key}"));
                }
            }
            match obj.get("semanticTokens") {
                Some(Value::Bool(b)) => features.semantic_tokens = *b,
                Some(_) => fields.push("features.semanticTokens".to_string()),
                None => fields.push("features.semanticTokens".to_string()),
            }
            // Optional enhanced semantic tokens switch: omitted defaults to
            // false for legacy clients; present non-boolean values reject.
            match obj.get("semanticTokensEnhanced") {
                Some(Value::Bool(b)) => features.semantic_tokens_enhanced = *b,
                Some(_) => fields.push("features.semanticTokensEnhanced".to_string()),
                None => {}
            }
            match obj.get("completion") {
                Some(Value::Bool(b)) => features.completion = *b,
                Some(_) => fields.push("features.completion".to_string()),
                None => fields.push("features.completion".to_string()),
            }
            match obj.get("formatting") {
                Some(Value::Bool(b)) => features.formatting = *b,
                Some(_) => fields.push("features.formatting".to_string()),
                None => fields.push("features.formatting".to_string()),
            }
            // Backward compatibility: older payloads with only the original
            // three switches omit `diagnostics`; default it to true. If the
            // key is present it must still be a boolean.
            match obj.get("diagnostics") {
                Some(Value::Bool(b)) => features.diagnostics = *b,
                Some(_) => fields.push("features.diagnostics".to_string()),
                None => {}
            }
            // Optional in legacy payloads; defaults to true when omitted.
            match obj.get("navigation") {
                Some(Value::Bool(b)) => features.navigation = *b,
                Some(_) => fields.push("features.navigation".to_string()),
                None => {}
            }
            match obj.get("refactor") {
                Some(Value::Bool(b)) => features.refactor = *b,
                Some(_) => fields.push("features.refactor".to_string()),
                None => {}
            }
        } else {
            fields.push("features".to_string());
        }

        let mut dialect_mode = DialectMode::Auto;
        let dialect_section = root.get("dialect");
        if dialect_section.is_none() {
            fields.push("dialect".to_string());
        } else if let Some(obj) = dialect_section.and_then(|v| v.as_object()) {
            for key in obj.keys() {
                if key != "mode" {
                    fields.push(format!("dialect.{key}"));
                }
            }
            match obj.get("mode") {
                Some(Value::String(s)) => match DialectMode::parse_exact(s) {
                    Some(mode) => dialect_mode = mode,
                    None => fields.push("dialect.mode".to_string()),
                },
                Some(_) => fields.push("dialect.mode".to_string()),
                None => fields.push("dialect.mode".to_string()),
            }
        } else {
            fields.push("dialect".to_string());
        }

        let mut workspace = WorkspaceSettings::default();
        if let Some(section) = root.get("workspace") {
            if let Some(obj) = section.as_object() {
                for key in obj.keys() {
                    if !matches!(key.as_str(), "includePaths" | "filelist") {
                        fields.push(format!("workspace.{key}"));
                    }
                }
                if let Some(v) = obj.get("includePaths") {
                    match v {
                        Value::Array(items) => {
                            if items.len() > MAX_WORKSPACE_INCLUDE_PATHS {
                                fields.push("workspace.includePaths".to_string());
                            } else {
                                let mut parsed = Vec::new();
                                let mut ok = true;
                                for item in items {
                                    match item {
                                        Value::String(s) => {
                                            let trimmed = s.trim();
                                            if trimmed.is_empty() {
                                                ok = false;
                                                break;
                                            }
                                            parsed.push(trimmed.to_string());
                                        }
                                        _ => {
                                            ok = false;
                                            break;
                                        }
                                    }
                                }
                                if ok {
                                    workspace.include_paths = parsed;
                                } else {
                                    fields.push("workspace.includePaths".to_string());
                                }
                            }
                        }
                        _ => fields.push("workspace.includePaths".to_string()),
                    }
                }
                if let Some(v) = obj.get("filelist") {
                    match v {
                        Value::String(s) => {
                            if !s.is_empty() && s.trim().is_empty() {
                                fields.push("workspace.filelist".to_string());
                            } else {
                                workspace.filelist = s.trim().to_string();
                            }
                        }
                        _ => fields.push("workspace.filelist".to_string()),
                    }
                }
            } else {
                fields.push("workspace".to_string());
            }
        }

        if !fields.is_empty() {
            fields.sort();
            fields.dedup();
            return Err(ConfigValidationError {
                error: format!("配置校验失败: {}", fields.join(", ")),
                fields,
            });
        }

        Ok(AppConfig {
            format,
            features,
            dialect_mode,
            workspace,
        })
    }
}

/// Partial persisted overrides for `format` (only valid fields are `Some`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PersistedFormat {
    pub indent_width: Option<u32>,
    pub use_tabs: Option<bool>,
    pub align_ports: Option<bool>,
    pub align_assignments: Option<bool>,
    pub space_around_operators: Option<bool>,
    pub indent_comments: Option<bool>,
    pub align_comments: Option<bool>,
}

/// Partial persisted overrides for `features`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PersistedFeatures {
    pub semantic_tokens: Option<bool>,
    pub semantic_tokens_enhanced: Option<bool>,
    pub completion: Option<bool>,
    pub formatting: Option<bool>,
    pub diagnostics: Option<bool>,
    pub navigation: Option<bool>,
    pub refactor: Option<bool>,
}

/// Partial persisted overrides for `workspace`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PersistedWorkspace {
    pub include_paths: Option<Vec<String>>,
    pub filelist: Option<String>,
}

/// Tolerantly loaded persisted configuration layer.
///
/// Missing, malformed, or invalid fields are simply `None` so callers keep the
/// baseline value. Unknown fields are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PersistedConfig {
    pub format: PersistedFormat,
    pub features: PersistedFeatures,
    pub dialect_mode: Option<DialectMode>,
    pub workspace: PersistedWorkspace,
}

impl PersistedConfig {
    /// Apply valid persisted format fields on top of the R1 baseline.
    pub fn apply_to_format(&self, baseline: FormatConfig) -> FormatConfig {
        FormatConfig {
            indent_width: self
                .format
                .indent_width
                .unwrap_or(baseline.indent_width),
            use_tabs: self.format.use_tabs.unwrap_or(baseline.use_tabs),
        }
    }

    /// Apply valid persisted extended format fields on top of a baseline.
    pub fn apply_to_extended_format(
        &self,
        baseline: ExtendedFormatConfig,
    ) -> ExtendedFormatConfig {
        ExtendedFormatConfig {
            indent_width: self
                .format
                .indent_width
                .unwrap_or(baseline.indent_width),
            use_tabs: self.format.use_tabs.unwrap_or(baseline.use_tabs),
            align_ports: self.format.align_ports.unwrap_or(baseline.align_ports),
            align_assignments: self
                .format
                .align_assignments
                .unwrap_or(baseline.align_assignments),
            space_around_operators: self
                .format
                .space_around_operators
                .unwrap_or(baseline.space_around_operators),
            indent_comments: self.format.indent_comments.unwrap_or(baseline.indent_comments),
            align_comments: self.format.align_comments.unwrap_or(baseline.align_comments),
        }
    }

    pub fn semantic_tokens_enabled(&self) -> bool {
        self.features.semantic_tokens.unwrap_or(true)
    }

    /// Enhanced semantic tokens default to disabled (R1 keyword-only output).
    pub fn semantic_tokens_enhanced_enabled(&self) -> bool {
        self.features.semantic_tokens_enhanced.unwrap_or(false)
    }

    pub fn completion_enabled(&self) -> bool {
        self.features.completion.unwrap_or(true)
    }

    pub fn formatting_enabled(&self) -> bool {
        self.features.formatting.unwrap_or(true)
    }

    pub fn diagnostics_enabled(&self) -> bool {
        self.features.diagnostics.unwrap_or(true)
    }

    pub fn navigation_enabled(&self) -> bool {
        self.features.navigation.unwrap_or(true)
    }

    pub fn refactor_enabled(&self) -> bool {
        self.features.refactor.unwrap_or(true)
    }

    /// Effective workspace settings from persisted overrides/defaults.
    pub fn effective_workspace(&self) -> WorkspaceSettings {
        WorkspaceSettings {
            include_paths: self.workspace.include_paths.clone().unwrap_or_default(),
            filelist: self.workspace.filelist.clone().unwrap_or_default(),
        }
    }

    /// Effective dialect for a document: forced mode or document auto dialect.
    pub fn effective_dialect(&self, auto_dialect: Dialect) -> Dialect {
        self.dialect_mode.unwrap_or(DialectMode::Auto).resolve(auto_dialect)
    }

    /// Convert to full effective config by layering valid fields over defaults.
    pub fn to_app_config(&self) -> AppConfig {
        let defaults = AppConfig::default();
        AppConfig {
            format: FormatSettings {
                indent_width: self
                    .format
                    .indent_width
                    .unwrap_or(defaults.format.indent_width),
                use_tabs: self.format.use_tabs.unwrap_or(defaults.format.use_tabs),
                align_ports: self
                    .format
                    .align_ports
                    .unwrap_or(defaults.format.align_ports),
                align_assignments: self
                    .format
                    .align_assignments
                    .unwrap_or(defaults.format.align_assignments),
                space_around_operators: self
                    .format
                    .space_around_operators
                    .unwrap_or(defaults.format.space_around_operators),
                indent_comments: self
                    .format
                    .indent_comments
                    .unwrap_or(defaults.format.indent_comments),
                align_comments: self
                    .format
                    .align_comments
                    .unwrap_or(defaults.format.align_comments),
            },
            features: FeatureSettings {
                semantic_tokens: self
                    .features
                    .semantic_tokens
                    .unwrap_or(defaults.features.semantic_tokens),
                semantic_tokens_enhanced: self
                    .features
                    .semantic_tokens_enhanced
                    .unwrap_or(defaults.features.semantic_tokens_enhanced),
                completion: self
                    .features
                    .completion
                    .unwrap_or(defaults.features.completion),
                formatting: self
                    .features
                    .formatting
                    .unwrap_or(defaults.features.formatting),
                diagnostics: self
                    .features
                    .diagnostics
                    .unwrap_or(defaults.features.diagnostics),
                navigation: self
                    .features
                    .navigation
                    .unwrap_or(defaults.features.navigation),
                refactor: self
                    .features
                    .refactor
                    .unwrap_or(defaults.features.refactor),
            },
            dialect_mode: self.dialect_mode.unwrap_or(defaults.dialect_mode),
            workspace: WorkspaceSettings {
                include_paths: self.workspace.include_paths.clone().unwrap_or_default(),
                filelist: self.workspace.filelist.clone().unwrap_or_default(),
            },
        }
    }
}

/// Result of tolerantly reading the config file for status/UI reporting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigLoadReport {
    pub path: PathBuf,
    pub persisted: bool,
    pub persisted_config: PersistedConfig,
    pub effective: AppConfig,
    pub warning: Option<String>,
}

impl ConfigLoadReport {
    /// Serialize the report into the `GET /api/config` response JSON shape.
    pub fn to_response_json(&self) -> Value {
        config_response_json(
            &self.path,
            self.persisted,
            &self.effective,
            self.warning.as_deref(),
        )
    }
}

/// Build the API response JSON shape used by config GET/PUT/POST/reset.
pub fn config_response_json(
    path: &Path,
    persisted: bool,
    config: &AppConfig,
    warning: Option<&str>,
) -> Value {
    json!({
        "configPath": path.to_string_lossy(),
        "persisted": persisted,
        "config": config.to_json_value(),
        "warning": warning,
    })
}

/// Tolerantly load the persisted config layer and diagnostics for `path`.
///
/// Never fails: missing files, unreadable files, malformed JSON, non-object
/// roots, and invalid individual fields fall back to defaults/baseline while
/// valid sibling fields still take effect.
pub fn load_config_report(path: &Path) -> ConfigLoadReport {
    let missing_report = |persisted: bool, warning: Option<String>| ConfigLoadReport {
        path: path.to_path_buf(),
        persisted,
        persisted_config: PersistedConfig::default(),
        effective: AppConfig::default(),
        warning,
    };

    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return missing_report(false, None),
        Err(e) => {
            return missing_report(
                true,
                Some(format!("无法读取配置文件 {}: {e}", path.display())),
            )
        }
    };

    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(_) => return missing_report(true, Some("配置文件不是合法的 UTF-8 文本".to_string())),
    };

    let value: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            return missing_report(true, Some(format!("配置文件不是合法 JSON: {e}")));
        }
    };

    let Some(root) = value.as_object() else {
        return missing_report(true, Some("配置文件根节点必须是 JSON 对象".to_string()));
    };

    let (persisted_config, invalid_fields) = parse_persisted_object(root);
    let warning = if invalid_fields.is_empty() {
        None
    } else {
        Some(format!(
            "配置文件包含非法字段，已忽略并回落默认值: {}",
            invalid_fields.join(", ")
        ))
    };

    let effective = persisted_config.to_app_config();
    ConfigLoadReport {
        path: path.to_path_buf(),
        persisted: true,
        persisted_config,
        effective,
        warning,
    }
}

/// Convenience helper returning only the tolerant persisted override layer.
pub fn load_persisted_config(path: &Path) -> PersistedConfig {
    load_config_report(path).persisted_config
}

fn parse_persisted_object(root: &Map<String, Value>) -> (PersistedConfig, Vec<String>) {
    let mut persisted = PersistedConfig::default();
    let mut invalid: Vec<String> = Vec::new();

    match root.get("format") {
        None => {}
        Some(Value::Object(obj)) => {
            match obj.get("indentWidth") {
                None => {}
                Some(v) => match parse_valid_indent_width(v) {
                    Some(w) => persisted.format.indent_width = Some(w),
                    None => invalid.push("format.indentWidth".to_string()),
                },
            }
            match obj.get("useTabs") {
                None => {}
                Some(Value::Bool(b)) => persisted.format.use_tabs = Some(*b),
                Some(_) => invalid.push("format.useTabs".to_string()),
            }
            for (key, slot) in [
                ("alignPorts", &mut persisted.format.align_ports),
                ("alignAssignments", &mut persisted.format.align_assignments),
                (
                    "spaceAroundOperators",
                    &mut persisted.format.space_around_operators,
                ),
                ("indentComments", &mut persisted.format.indent_comments),
                ("alignComments", &mut persisted.format.align_comments),
            ] {
                match obj.get(key) {
                    None => {}
                    Some(Value::Bool(b)) => *slot = Some(*b),
                    Some(_) => invalid.push(format!("format.{key}")),
                }
            }
        }
        Some(_) => invalid.push("format".to_string()),
    }

    match root.get("features") {
        None => {}
        Some(Value::Object(obj)) => {
            match obj.get("semanticTokens") {
                None => {}
                Some(Value::Bool(b)) => persisted.features.semantic_tokens = Some(*b),
                Some(_) => invalid.push("features.semanticTokens".to_string()),
            }
            match obj.get("semanticTokensEnhanced") {
                None => {}
                Some(Value::Bool(b)) => {
                    persisted.features.semantic_tokens_enhanced = Some(*b)
                }
                Some(_) => invalid.push("features.semanticTokensEnhanced".to_string()),
            }
            match obj.get("completion") {
                None => {}
                Some(Value::Bool(b)) => persisted.features.completion = Some(*b),
                Some(_) => invalid.push("features.completion".to_string()),
            }
            match obj.get("formatting") {
                None => {}
                Some(Value::Bool(b)) => persisted.features.formatting = Some(*b),
                Some(_) => invalid.push("features.formatting".to_string()),
            }
            // Missing `diagnostics`/`navigation` in legacy files defaults to
            // true silently; only present non-boolean values are invalid.
            match obj.get("diagnostics") {
                None => {}
                Some(Value::Bool(b)) => persisted.features.diagnostics = Some(*b),
                Some(_) => invalid.push("features.diagnostics".to_string()),
            }
            match obj.get("navigation") {
                None => {}
                Some(Value::Bool(b)) => persisted.features.navigation = Some(*b),
                Some(_) => invalid.push("features.navigation".to_string()),
            }
            match obj.get("refactor") {
                None => {}
                Some(Value::Bool(b)) => persisted.features.refactor = Some(*b),
                Some(_) => invalid.push("features.refactor".to_string()),
            }
        }
        Some(_) => invalid.push("features".to_string()),
    }

    match root.get("workspace") {
        None => {}
        Some(Value::Object(obj)) => {
            match obj.get("includePaths") {
                None => {}
                Some(Value::Array(items)) => {
                    let mut parsed = Vec::new();
                    let mut ok = items.len() <= MAX_WORKSPACE_INCLUDE_PATHS;
                    if ok {
                        for item in items {
                            match item {
                                Value::String(s) => {
                                    let trimmed = s.trim();
                                    if trimmed.is_empty() {
                                        ok = false;
                                        break;
                                    }
                                    parsed.push(trimmed.to_string());
                                }
                                _ => {
                                    ok = false;
                                    break;
                                }
                            }
                        }
                    }
                    if ok {
                        persisted.workspace.include_paths = Some(parsed);
                    } else {
                        invalid.push("workspace.includePaths".to_string());
                    }
                }
                Some(_) => invalid.push("workspace.includePaths".to_string()),
            }
            match obj.get("filelist") {
                None => {}
                Some(Value::String(s)) => {
                    if !s.is_empty() && s.trim().is_empty() {
                        invalid.push("workspace.filelist".to_string());
                    } else {
                        persisted.workspace.filelist = Some(s.trim().to_string());
                    }
                }
                Some(_) => invalid.push("workspace.filelist".to_string()),
            }
        }
        Some(_) => invalid.push("workspace".to_string()),
    }

    match root.get("dialect") {
        None => {}
        Some(Value::Object(obj)) => match obj.get("mode") {
            None => {}
            Some(Value::String(s)) => match DialectMode::parse_exact(s) {
                Some(mode) => persisted.dialect_mode = Some(mode),
                None => invalid.push("dialect.mode".to_string()),
            },
            Some(_) => invalid.push("dialect.mode".to_string()),
        },
        Some(_) => invalid.push("dialect".to_string()),
    }

    invalid.sort();
    invalid.dedup();
    (persisted, invalid)
}

/// Resolve the config file path with priority:
/// CLI `--config` > `VERILOG_LS_CONFIG` > `config.json` next to the executable.
///
/// Relative paths are converted to absolute paths against the current
/// working directory so the returned path is always absolute when possible.
pub fn resolve_config_path(cli: Option<&Path>) -> PathBuf {
    let path = match cli {
        Some(p) => p.to_path_buf(),
        None => match env::var_os(CONFIG_ENV_VAR) {
            Some(v) if !v.is_empty() => PathBuf::from(v),
            _ => default_config_path(),
        },
    };
    absolutize(path)
}

fn absolutize(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        match env::current_dir() {
            Ok(cwd) => cwd.join(path),
            Err(_) => path,
        }
    }
}

/// Default config file path next to the running executable (not affected by `VERILOG_LS_CONFIG`).
pub fn default_config_path() -> PathBuf {
    default_config_dir().join(CONFIG_FILE_NAME)
}

fn default_config_dir() -> PathBuf {
    if let Ok(exe) = env::current_exe() {
        if let Some(parent) = exe.parent() {
            if !parent.as_os_str().is_empty() {
                return parent.to_path_buf();
            }
        }
    }
    env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Strictly validate and atomically persist `config` to `path`.
///
/// Parent directories are created automatically. A unique temporary file in
/// the same directory is written, flushed and synced, then atomically replaced
/// over `path` (`MoveFileExW` with `MOVEFILE_REPLACE_EXISTING` on Windows,
/// `rename` elsewhere). On any failure the temporary file is removed and an
/// existing destination file is left byte-for-byte untouched.
pub fn save_config_atomic(path: &Path, config: &AppConfig) -> Result<(), String> {
    let bytes = config.to_storage_json_string();
    atomic_write_bytes(path, bytes.as_bytes())
}

/// Atomically write arbitrary bytes to `path` using the same temp+replace flow.
pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)
        .map_err(|e| format!("无法创建配置目录 {}: {e}", parent.display()))?;

    let file_name = path
        .file_name()
        .ok_or_else(|| format!("配置路径缺少文件名: {}", path.display()))?;

    let temp_path = create_temp_file(parent, file_name, bytes)?;
    match replace_file(&temp_path, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&temp_path);
            Err(format!("原子替换配置文件失败: {e}"))
        }
    }
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn create_temp_file(parent: &Path, file_name: &std::ffi::OsStr, bytes: &[u8]) -> Result<PathBuf, String> {
    let mut last_err: Option<std::io::Error> = None;
    for _ in 0..32 {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mut name = OsString::from(".");
        name.push(file_name);
        name.push(format!(".tmp-{}-{}-{}", std::process::id(), seq, nanos));
        let candidate = parent.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                let write_result = file
                    .write_all(bytes)
                    .and_then(|_| file.flush())
                    .and_then(|_| file.sync_all());
                drop(file);
                if let Err(e) = write_result {
                    let _ = fs::remove_file(&candidate);
                    return Err(format!("写入临时配置文件失败: {e}"));
                }
                return Ok(candidate);
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                last_err = Some(e);
                continue;
            }
            Err(e) => return Err(format!("无法创建临时配置文件: {e}")),
        }
    }
    Err(format!(
        "无法创建唯一临时配置文件: {}",
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "重试次数耗尽".to_string())
    ))
}

#[cfg(windows)]
fn replace_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(
            lp_existing_file_name: *const u16,
            lp_new_file_name: *const u16,
            dw_flags: u32,
        ) -> i32;
    }

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x0000_0001;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x0000_0008;

    let src_wide: Vec<u16> = src
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let dst_wide: Vec<u16> = dst
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: both pointers reference live, null-terminated UTF-16 buffers for
    // the duration of the call; Win32 copies/moves by path without retaining them.
    let ok = unsafe {
        MoveFileExW(
            src_wide.as_ptr(),
            dst_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::rename(src, dst)
}

/// Delete the persisted config file if it exists.
/// Returns `Ok(true)` when a file was removed, `Ok(false)` when it was absent.
pub fn reset_config_file(path: &Path) -> Result<bool, String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("删除配置文件失败: {e}")),
    }
}
