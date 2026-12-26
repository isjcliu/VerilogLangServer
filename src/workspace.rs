use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use lsp_types::Uri;

use crate::config::{DialectMode, WorkspaceSettings, MAX_WORKSPACE_INCLUDE_PATHS};
use crate::dialect::Dialect;
use crate::lexer::{lex, TokenKind};
use crate::parser::{module_definitions, ModuleDefinition, ModuleSignature, PortDirection};

pub const MAX_DISK_FILES: usize = 512;
pub const MAX_DISK_FILE_BYTES: usize = 1_048_576;
pub const MAX_FILELIST_BYTES: usize = 262_144;
pub const EXCLUDED_DIRS: [&str; 4] = [".git", "target", ".fleet", "node_modules"];

/// A file visible to workspace analysis/navigation: disk files overridden by
/// open in-memory documents, plus open-only documents.
#[derive(Debug, Clone)]
pub struct NavDocument {
    pub key: String,
    pub text: String,
    pub dialect: Dialect,
}

pub fn is_absolute_like(s: &str) -> bool {
    let bytes = s.as_bytes();
    s.starts_with('/')
        || s.starts_with("\\\\")
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// Normalize a path-like string into the shared document/index key:
/// percent-decoded, forward slashes, `.`/`..` collapsed, and (on Windows)
/// drive letter lowercased.
pub fn normalize_path_str(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    let (prefix, rest) = if replaced.len() >= 2
        && replaced.as_bytes()[0].is_ascii_alphabetic()
        && replaced.as_bytes()[1] == b':'
    {
        let drive = (replaced.as_bytes()[0] as char).to_ascii_lowercase();
        (format!("{drive}:"), &replaced[2..])
    } else if replaced.starts_with('/') {
        (String::from("/"), &replaced[..])
    } else {
        (String::new(), replaced.as_str())
    };
    let mut segments: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if let Some(last) = segments.last() {
                    if *last != ".." {
                        segments.pop();
                        continue;
                    }
                }
                if prefix.is_empty() {
                    segments.push("..");
                }
            }
            _ => segments.push(seg),
        }
    }
    match prefix.as_str() {
        "" => segments.join("/"),
        "/" => format!("/{}", segments.join("/")),
        _ => format!("{prefix}/{}", segments.join("/")),
    }
}

pub fn path_key(path: &Path) -> String {
    normalize_path_str(&path.to_string_lossy())
}

pub fn parent_key(key: &str) -> String {
    let normalized = normalize_path_str(key);
    match normalized.rfind('/') {
        Some(0) => "/".to_string(),
        Some(idx) => normalized[..idx].to_string(),
        None => String::new(),
    }
}

pub fn join_key(base: &str, rel: &str) -> String {
    if is_absolute_like(rel) || base.is_empty() {
        normalize_path_str(rel)
    } else {
        normalize_path_str(&format!("{}/{}", base.trim_end_matches('/'), rel))
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Convert an LSP `Uri` into the shared normalized path key.
pub fn uri_to_key(uri: &Uri) -> Option<String> {
    let s = uri.as_str();
    let rest = s.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let decoded = percent_decode(rest);
    let mut path = decoded.as_str();
    if cfg!(windows)
        && path.len() >= 3
        && path.starts_with('/')
        && path.as_bytes()[1].is_ascii_alphabetic()
        && path.as_bytes()[2] == b':'
    {
        path = &path[1..];
    }
    Some(normalize_path_str(path))
}

fn percent_encode_path(key: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(key.len());
    for &b in key.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// Build the canonical `file://` URI for a normalized path key.
pub fn key_to_uri(key: &str) -> Uri {
    let encoded = percent_encode_path(key);
    let s = if key.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    };
    s.parse().unwrap_or_else(|_| "file:///".parse().unwrap())
}

pub fn path_to_uri(path: &Path) -> Uri {
    key_to_uri(&path_key(path))
}

pub fn supported_hdl_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| matches!(e.to_ascii_lowercase().as_str(), "v" | "vh" | "sv" | "svh"))
        .unwrap_or(false)
}

/// A parsed `` `include "..." `` directive occurrence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncludeDirective {
    pub raw_path: String,
    /// Byte range of the path contents inside the quotes.
    pub path_range: (usize, usize),
    /// Byte range of the whole directive line token.
    pub token_range: (usize, usize),
}

/// Extract all `` `include "..." `` directives from source text.
pub fn find_include_directives(text: &str, dialect: Dialect) -> Vec<IncludeDirective> {
    let mut out = Vec::new();
    for tok in lex(text, dialect) {
        if tok.kind != TokenKind::DirectiveLine {
            continue;
        }
        let line = &text[tok.start..tok.end];
        let Some(rest) = line.strip_prefix('`') else {
            continue;
        };
        let word_end = rest
            .bytes()
            .position(|b| !(b.is_ascii_alphanumeric() || b == b'_'))
            .unwrap_or(rest.len());
        if &rest[..word_end] != "include" {
            continue;
        }
        let after_word = 1 + word_end;
        let bytes = line.as_bytes();
        let mut p = after_word;
        while p < bytes.len() && (bytes[p] as char).is_ascii_whitespace() {
            p += 1;
        }
        if p >= bytes.len() || bytes[p] != b'"' {
            continue;
        }
        let path_start = p + 1;
        let mut q = path_start;
        while q < bytes.len() && bytes[q] != b'"' {
            if bytes[q] == b'\\' && q + 1 < bytes.len() {
                q += 2;
            } else {
                q += 1;
            }
        }
        if q >= bytes.len() || q == path_start {
            continue;
        }
        let raw_slice = &line[path_start..q];
        let raw_path = raw_slice.replace("\\\"", "\"");
        out.push(IncludeDirective {
            raw_path,
            path_range: (tok.start + path_start, tok.start + q),
            token_range: (tok.start, tok.end),
        });
    }
    out
}

pub(crate) fn read_disk_bytes(key: &str) -> Option<Vec<u8>> {
    let path = PathBuf::from(key);
    let meta = fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    if meta.len() > MAX_DISK_FILE_BYTES as u64 {
        return None;
    }
    let bytes = fs::read(&path).ok()?;
    if bytes.len() > MAX_DISK_FILE_BYTES {
        return None;
    }
    Some(bytes)
}

fn read_disk_text(key: &str) -> Option<String> {
    let bytes = read_disk_bytes(key)?;
    String::from_utf8(bytes).ok()
}

fn resolve_include_paths(roots: &[String], entries: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw in entries {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if is_absolute_like(trimmed) {
            let k = normalize_path_str(trimmed);
            if seen.insert(k.clone()) {
                out.push(k);
            }
        } else {
            for root in roots {
                let k = join_key(root, trimmed);
                if seen.insert(k.clone()) {
                    out.push(k);
                }
            }
        }
    }
    out
}

fn split_filelist_line(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_quote {
            if b == b'"' {
                in_quote = false;
                i += 1;
                continue;
            }
            let ch = line[i..].chars().next().unwrap_or('"');
            cur.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'"' {
            in_quote = true;
            i += 1;
            continue;
        }
        if b == b'#' || (b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/') {
            break;
        }
        if b == b' ' || b == b'\t' || b == b'\r' || b == b'\n' {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            i += 1;
            continue;
        }
        let ch = line[i..].chars().next().unwrap_or(' ');
        cur.push(ch);
        i += ch.len_utf8();
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

struct FilelistData {
    sources: Vec<String>,
    incdirs: Vec<String>,
}

fn parse_filelist(file_key: &str) -> Option<FilelistData> {
    let meta = fs::metadata(PathBuf::from(file_key)).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILELIST_BYTES as u64 {
        return None;
    }
    let bytes = fs::read(PathBuf::from(file_key)).ok()?;
    if bytes.len() > MAX_FILELIST_BYTES {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    let dir = parent_key(file_key);
    let mut sources = Vec::new();
    let mut incdirs = Vec::new();
    for line in text.lines() {
        let tokens = split_filelist_line(line);
        let mut i = 0usize;
        while i < tokens.len() {
            let tok = &tokens[i];
            if tok == "-I" {
                if i + 1 < tokens.len() {
                    let d = tokens[i + 1].trim();
                    if !d.is_empty() {
                        incdirs.push(join_key(&dir, d));
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            } else if let Some(rest) = tok.strip_prefix("-I") {
                let d = rest.trim();
                if !d.is_empty() {
                    incdirs.push(join_key(&dir, d));
                }
                i += 1;
            } else if let Some(rest) = tok.strip_prefix("+incdir+") {
                for part in rest.split('+') {
                    let d = part.trim();
                    if !d.is_empty() {
                        incdirs.push(join_key(&dir, d));
                    }
                }
                i += 1;
            } else if tok.starts_with('+') || tok.starts_with('-') {
                i += 1;
            } else {
                sources.push(join_key(&dir, tok));
                i += 1;
            }
        }
    }
    Some(FilelistData { sources, incdirs })
}

/// Deterministic multi-root workspace disk index and path resolver.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceIndex {
    pub roots: Vec<String>,
    pub config: WorkspaceSettings,
    /// Effective include search paths after expanding relative entries per root.
    pub include_paths: Vec<String>,
    /// Include directories parsed from the active filelist (`-I`/`+incdir+`).
    pub filelist_incdirs: Vec<String>,
    /// Disk-indexed files keyed by normalized path key.
    pub disk_files: BTreeMap<String, String>,
    /// Deterministic base source keys (filelist sources + root scan files)
    /// before disk include closure expansion. Used to recompute the reachable
    /// include closure against open in-memory documents.
    pub source_keys: Vec<String>,
}

impl WorkspaceIndex {
    pub fn empty(roots: Vec<String>, config: WorkspaceSettings) -> Self {
        let include_paths = resolve_include_paths(&roots, &config.include_paths);
        Self {
            roots,
            config,
            include_paths,
            filelist_incdirs: Vec::new(),
            disk_files: BTreeMap::new(),
            source_keys: Vec::new(),
        }
    }

    /// Build a fresh deterministic disk index for `roots` and `config`.
    pub fn build(roots: Vec<String>, config: WorkspaceSettings) -> Self {
        let include_paths = resolve_include_paths(&roots, &config.include_paths);
        let mut disk_files: BTreeMap<String, String> = BTreeMap::new();
        let mut order: Vec<String> = Vec::new();
        let mut filelist_incdirs: Vec<String> = Vec::new();

        // 1. Explicit filelist sources (resolved relative to the selected filelist).
        let filelist_raw = config.filelist.trim();
        if !filelist_raw.is_empty() {
            let candidates: Vec<String> = if is_absolute_like(filelist_raw) {
                vec![normalize_path_str(filelist_raw)]
            } else {
                roots.iter().map(|r| join_key(r, filelist_raw)).collect()
            };
            let filelist_key = candidates.into_iter().find(|k| {
                fs::metadata(PathBuf::from(k))
                    .map(|m| m.is_file())
                    .unwrap_or(false)
            });
            if let Some(fl_key) = filelist_key {
                if let Some(data) = parse_filelist(&fl_key) {
                    for d in data.incdirs {
                        if !filelist_incdirs.contains(&d) {
                            filelist_incdirs.push(d);
                        }
                    }
                    for src in data.sources {
                        if disk_files.len() >= MAX_DISK_FILES {
                            break;
                        }
                        let key = normalize_path_str(&src);
                        if disk_files.contains_key(&key) {
                            continue;
                        }
                        if let Some(text) = read_disk_text(&key) {
                            disk_files.insert(key.clone(), text);
                            order.push(key);
                        }
                    }
                }
            }
        }

        // 2. Recursive deterministic workspace-root scan.
        let mut visited_dirs: HashSet<String> = HashSet::new();
        for root in &roots {
            if disk_files.len() >= MAX_DISK_FILES {
                break;
            }
            scan_directory(
                Path::new(root),
                &mut disk_files,
                &mut order,
                &mut visited_dirs,
            );
        }

        // 3. Include-target queue (BFS) with fixed search order.
        let source_keys = order.clone();
        let mut index = Self {
            roots,
            config,
            include_paths,
            filelist_incdirs,
            disk_files,
            source_keys,
        };
        let mut queue: VecDeque<String> = order.into_iter().collect();
        let mut processed: HashSet<String> = HashSet::new();
        while let Some(key) = queue.pop_front() {
            if index.disk_files.len() >= MAX_DISK_FILES {
                break;
            }
            if !processed.insert(key.clone()) {
                continue;
            }
            let Some(text) = index.disk_files.get(&key).cloned() else {
                continue;
            };
            for inc in find_include_directives(&text, Dialect::SystemVerilog) {
                if index.disk_files.len() >= MAX_DISK_FILES {
                    break;
                }
                if let Some(target_key) = index.resolve_include(&key, &inc.raw_path) {
                    if !supported_hdl_extension(Path::new(&target_key)) {
                        continue;
                    }
                    if index.disk_files.contains_key(&target_key) {
                        continue;
                    }
                    if let Some(content) = read_disk_text(&target_key) {
                        index.disk_files.insert(target_key.clone(), content);
                        queue.push_back(target_key);
                    }
                }
            }
        }
        index
    }

    /// Resolve an `` `include `` path from `current_key` using the fixed order:
    /// current file directory -> includePaths -> filelist incdirs -> roots.
    pub fn resolve_include(&self, current_key: &str, raw_path: &str) -> Option<String> {
        let mut dirs: Vec<String> = Vec::new();
        let parent = parent_key(current_key);
        dirs.push(parent);
        dirs.extend(self.include_paths.iter().cloned());
        dirs.extend(self.filelist_incdirs.iter().cloned());
        dirs.extend(self.roots.iter().cloned());
        for dir in dirs {
            let candidate = join_key(&dir, raw_path);
            if fs::metadata(PathBuf::from(&candidate))
                .map(|m| m.is_file())
                .unwrap_or(false)
            {
                return Some(candidate);
            }
        }
        None
    }

    /// Recompute the effective include closure from effective document text:
    /// base disk sources overridden by open in-memory documents plus every
    /// open-only document. Disk include targets remain subject to the 512-file
    /// quota and 1 MiB read limit; open documents are exempt. Recomputing from
    /// scratch preserves shared headers referenced by any remaining effective
    /// source while dropping headers whose last reference was removed.
    pub fn effective_texts(
        &self,
        open_docs: &BTreeMap<String, (String, Dialect)>,
    ) -> BTreeMap<String, String> {
        let mut docs: BTreeMap<String, String> = BTreeMap::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        let mut queued: HashSet<String> = HashSet::new();
        let mut processed: HashSet<String> = HashSet::new();

        for key in &self.source_keys {
            if open_docs.contains_key(key) {
                continue;
            }
            if let Some(text) = self.disk_files.get(key) {
                if docs.insert(key.clone(), text.clone()).is_none() {
                    queued.insert(key.clone());
                    queue.push_back(key.clone());
                }
            }
        }
        for (key, (text, _)) in open_docs {
            docs.insert(key.clone(), text.clone());
            if queued.insert(key.clone()) {
                queue.push_back(key.clone());
            }
        }

        let mut disk_count = docs
            .keys()
            .filter(|key| !open_docs.contains_key(*key))
            .count();

        while let Some(key) = queue.pop_front() {
            if !processed.insert(key.clone()) {
                continue;
            }
            let Some(text) = docs.get(&key).cloned() else {
                continue;
            };
            for inc in find_include_directives(&text, Dialect::SystemVerilog) {
                let Some(target_key) = self.resolve_include(&key, &inc.raw_path) else {
                    continue;
                };
                if !supported_hdl_extension(Path::new(&target_key)) {
                    continue;
                }
                if docs.contains_key(&target_key) {
                    if !processed.contains(&target_key) && queued.insert(target_key.clone()) {
                        queue.push_back(target_key);
                    }
                    continue;
                }
                if disk_count >= MAX_DISK_FILES {
                    continue;
                }
                let content = if let Some(text) = self.disk_files.get(&target_key) {
                    Some(text.clone())
                } else {
                    read_disk_text(&target_key)
                };
                let Some(content) = content else {
                    continue;
                };
                docs.insert(target_key.clone(), content);
                disk_count += 1;
                queued.insert(target_key.clone());
                queue.push_back(target_key);
            }
        }
        docs
    }

    /// Build effective workspace documents: base disk sources + reachable
    /// include closure overlaid by open documents (open docs always win).
    pub fn snapshot(
        &self,
        open_docs: &BTreeMap<String, (String, Dialect)>,
        disk_mode: DialectMode,
    ) -> Vec<NavDocument> {
        let texts = self.effective_texts(open_docs);
        let mut docs: BTreeMap<String, NavDocument> = BTreeMap::new();
        for (key, text) in texts {
            let dialect = match open_docs.get(&key) {
                Some((_, dialect)) => *dialect,
                None => disk_mode.resolve(Dialect::detect("", &key)),
            };
            docs.insert(
                key.clone(),
                NavDocument {
                    key,
                    text,
                    dialect,
                },
            );
        }
        docs.into_values().collect()
    }
}

fn scan_directory(
    dir: &Path,
    disk_files: &mut BTreeMap<String, String>,
    order: &mut Vec<String>,
    visited_dirs: &mut HashSet<String>,
) {
    if disk_files.len() >= MAX_DISK_FILES {
        return;
    }
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(_) => return,
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return;
    }
    let canonical = fs::canonicalize(dir)
        .map(|p| normalize_path_str(&p.to_string_lossy()))
        .unwrap_or_else(|_| path_key(dir));
    if !visited_dirs.insert(canonical) {
        return;
    }
    let mut entries: Vec<(String, String, PathBuf)> = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        entries.push((name.to_ascii_lowercase(), name, entry.path()));
    }
    entries.sort_by(|a, b| (a.0.as_str(), a.1.as_str()).cmp(&(b.0.as_str(), b.1.as_str())));
    for (_, name, path) in entries {
        if disk_files.len() >= MAX_DISK_FILES {
            break;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if EXCLUDED_DIRS.contains(&name.as_str()) {
                continue;
            }
            scan_directory(&path, disk_files, order, visited_dirs);
        } else if meta.is_file() && supported_hdl_extension(&path) {
            if meta.len() > MAX_DISK_FILE_BYTES as u64 {
                continue;
            }
            let key = path_key(&path);
            if disk_files.contains_key(&key) {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            if bytes.len() > MAX_DISK_FILE_BYTES {
                continue;
            }
            let Ok(text) = String::from_utf8(bytes) else {
                continue;
            };
            disk_files.insert(key.clone(), text);
            order.push(key);
        }
    }
}

// ---------------------------------------------------------------------------
// Workspace module signature table (4-level diagnostic priority)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticPort {
    pub name: String,
    pub direction: Option<PortDirection>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticSignature {
    pub name: String,
    pub ports: Vec<SemanticPort>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleAvailability {
    Unique(SemanticSignature),
    Duplicate,
    Conditional,
}

#[derive(Debug, Clone, Default)]
pub struct ModuleTable {
    pub statuses: HashMap<String, ModuleAvailability>,
    /// Full trusted signatures for unique non-conditional workspace modules.
    pub trusted: HashMap<String, ModuleSignature>,
}

impl ModuleTable {
    pub fn trusted_map(&self) -> &HashMap<String, ModuleSignature> {
        &self.trusted
    }
}

/// Compute the workspace-wide module signature table from effective documents.
pub fn compute_module_table(docs: &[NavDocument]) -> ModuleTable {
    let mut defs: Vec<ModuleDefinition> = Vec::new();
    for doc in docs {
        defs.extend(module_definitions(&doc.text, doc.dialect));
    }
    compute_module_table_from_defs(defs.iter())
}

/// Aggregate cached per-file module definitions into the workspace table.
pub(crate) fn compute_module_table_from_defs<'a, I>(defs: I) -> ModuleTable
where
    I: IntoIterator<Item = &'a ModuleDefinition>,
{
    let mut definitions: HashMap<String, Vec<(bool, ModuleSignature)>> = HashMap::new();
    for def in defs {
        if def.name.is_empty() {
            continue;
        }
        definitions.entry(def.name.clone()).or_default().push((
            def.has_conditional,
            ModuleSignature {
                name: def.name.clone(),
                ports: def.ports.clone(),
            },
        ));
    }
    let mut table = ModuleTable::default();
    for (name, list) in definitions {
        let total = list.len();
        let conditional_count = list.iter().filter(|(c, _)| *c).count();
        let ordinary_count = total - conditional_count;
        if total == 1 && ordinary_count == 1 {
            let sig = list[0].1.clone();
            let semantic = SemanticSignature {
                name: name.clone(),
                ports: sig
                    .ports
                    .iter()
                    .map(|p| SemanticPort {
                        name: p.name.clone(),
                        direction: p.direction,
                    })
                    .collect(),
            };
            table
                .statuses
                .insert(name.clone(), ModuleAvailability::Unique(semantic));
            table.trusted.insert(name, sig);
        } else if ordinary_count == 0 {
            table
                .statuses
                .insert(name, ModuleAvailability::Conditional);
        } else {
            table.statuses.insert(name, ModuleAvailability::Duplicate);
        }
    }
    table
}

/// Module names whose availability/signature changed semantically.
pub fn changed_modules(old: &ModuleTable, new: &ModuleTable) -> HashSet<String> {
    let mut names: HashSet<String> = old.statuses.keys().cloned().collect();
    names.extend(new.statuses.keys().cloned());
    let mut changed = HashSet::new();
    for name in names {
        let old_v = old.statuses.get(&name);
        let new_v = new.statuses.get(&name);
        let differs = match (old_v, new_v) {
            (Some(ModuleAvailability::Unique(a)), Some(ModuleAvailability::Unique(b))) => a != b,
            (None, None) => false,
            (Some(ModuleAvailability::Duplicate), Some(ModuleAvailability::Duplicate)) => false,
            (Some(ModuleAvailability::Conditional), Some(ModuleAvailability::Conditional)) => false,
            _ => true,
        };
        if differs {
            changed.insert(name);
        }
    }
    changed
}

/// Sort/dedup locations by `(uri, start.line, start.character, end.line, end.character)`.
pub fn sort_dedup_locations(locations: &mut Vec<lsp_types::Location>) {
    locations.sort_by(|a, b| {
        (
            a.uri.as_str(),
            a.range.start.line,
            a.range.start.character,
            a.range.end.line,
            a.range.end.character,
        )
            .cmp(&(
                b.uri.as_str(),
                b.range.start.line,
                b.range.start.character,
                b.range.end.line,
                b.range.end.character,
            ))
    });
    locations.dedup_by(|a, b| {
        a.uri.as_str() == b.uri.as_str()
            && a.range.start == b.range.start
            && a.range.end == b.range.end
    });
}

/// Publicly exposed limit for GUI/workspace validation diagnostics.
pub fn include_path_limit() -> usize {
    MAX_WORKSPACE_INCLUDE_PATHS
}
