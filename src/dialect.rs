/// Supported HDL dialects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dialect {
    /// Verilog IEEE 1364-2005
    Verilog,
    /// SystemVerilog IEEE 1800-2017
    SystemVerilog,
}

impl Dialect {
    /// Detect dialect from LSP `languageId` and document URI.
    ///
    /// Rules:
    /// 1. Explicit `languageId`: `"verilog"` -> `Verilog`, `"systemverilog"` -> `SystemVerilog`
    ///    (matched case-insensitively).
    /// 2. Unknown `languageId`: check URI file extension:
    ///    `.v` / `.vh` -> `Verilog`, `.sv` / `.svh` -> `SystemVerilog`.
    /// 3. Fallback: `SystemVerilog`.
    pub fn detect(language_id: &str, uri: &str) -> Self {
        match language_id.trim().to_ascii_lowercase().as_str() {
            "verilog" => return Dialect::Verilog,
            "systemverilog" => return Dialect::SystemVerilog,
            _ => {}
        }

        // Strip query / fragment if present
        let path_part = uri.split(['?', '#']).next().unwrap_or(uri);
        if let Some(dot_idx) = path_part.rfind('.') {
            let ext = &path_part[dot_idx + 1..];
            match ext.to_ascii_lowercase().as_str() {
                "v" | "vh" => return Dialect::Verilog,
                "sv" | "svh" => return Dialect::SystemVerilog,
                _ => {}
            }
        }

        Dialect::SystemVerilog
    }
}
