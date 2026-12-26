use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;

use lsp_types::{
    DocumentSymbol, Hover, HoverContents, Location, MarkupContent, MarkupKind, Position, Range,
    SymbolKind, WorkspaceSymbol,
};

use crate::config::DialectMode;
use crate::dialect::Dialect;
use crate::lexer::TokenKind;
use crate::parser::{
    make_sig_tokens, module_definitions, ModuleDefinition, ModuleSignature, PortDirection,
};
use crate::position::LineIndex;
use crate::workspace::{
    compute_module_table_from_defs, find_include_directives, join_key, key_to_uri,
    ModuleAvailability, parent_key, read_disk_bytes, supported_hdl_extension, IncludeDirective,
    ModuleTable, SemanticPort, SemanticSignature, WorkspaceIndex, MAX_DISK_FILES,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum DeclKind {
    Module,
    Port,
    Parameter,
    LocalParam,
    Signal,
    Local,
    Function,
    Task,
    Instance,
    Define,
}

#[derive(Debug, Clone)]
pub(crate) struct NavDecl {
    pub(crate) kind: DeclKind,
    pub(crate) name: String,
    pub(crate) name_range: (usize, usize),
    pub(crate) full_range: (usize, usize),
    pub(crate) module_offset: Option<usize>,
    pub(crate) module_name: Option<String>,
    pub(crate) scope_id: usize,
    pub(crate) direction: Option<PortDirection>,
    pub(crate) type_text: String,
    pub(crate) width_text: String,
    pub(crate) detail: String,
    pub(crate) doc_comment: Option<String>,
    pub(crate) body_text: Option<String>,
    pub(crate) container: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) enum OccTarget {
    Decl(usize),
    Module { name: String },
    Macro { name: String },
    PortConn {
        host_module_offset: usize,
        submodule_name: String,
        port_name: String,
        implicit: bool,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct Occ {
    pub(crate) range: (usize, usize),
    pub(crate) target: OccTarget,
}

#[derive(Debug, Clone)]
pub(crate) struct IncludeOcc {
    pub(crate) raw_path: String,
    pub(crate) path_range: (usize, usize),
}

#[derive(Debug, Clone)]
pub(crate) struct NavScope {
    pub(crate) id: usize,
    #[allow(dead_code)]
    pub(crate) parent: Option<usize>,
    /// Byte range covered by this lexical scope.
    pub(crate) start: usize,
    pub(crate) end: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct NavDoc {
    pub(crate) key: String,
    pub(crate) text: String,
    pub(crate) line_index: LineIndex,
    pub(crate) decls: Vec<NavDecl>,
    pub(crate) occs: Vec<Occ>,
    pub(crate) includes: Vec<IncludeOcc>,
    pub(crate) scopes: Vec<NavScope>,
    pub(crate) dialect: Dialect,
}

#[derive(Debug, Clone, Copy)]
struct NTok {
    kind: TokenKind,
    start: usize,
    end: usize,
}

impl NTok {
    fn text<'a>(&self, text: &'a str) -> &'a str {
        &text[self.start..self.end]
    }
}

#[derive(Debug)]
pub struct NavWorkspace {
    pub(crate) docs: Vec<NavDoc>,
    include_paths: Vec<String>,
    filelist_incdirs: Vec<String>,
    roots: Vec<String>,
}

impl NavWorkspace {
    pub fn build(
        index: &WorkspaceIndex,
        open_docs: &BTreeMap<String, (String, Dialect)>,
        disk_mode: DialectMode,
    ) -> Self {
        let snapshot = index.snapshot(open_docs, disk_mode);
        let docs = snapshot
            .into_iter()
            .map(|d| build_nav_doc(d.key, &d.text, d.dialect))
            .collect();
        Self {
            docs,
            include_paths: index.include_paths.clone(),
            filelist_incdirs: index.filelist_incdirs.clone(),
            roots: index.roots.clone(),
        }
    }

    pub(crate) fn doc(&self, key: &str) -> Option<&NavDoc> {
        self.docs.iter().find(|d| d.key == key)
    }

    fn resolve_include(&self, current_key: &str, raw: &str) -> Option<String> {
        let mut dirs = Vec::new();
        dirs.push(parent_key(current_key));
        dirs.extend(self.include_paths.iter().cloned());
        dirs.extend(self.filelist_incdirs.iter().cloned());
        dirs.extend(self.roots.iter().cloned());
        for dir in dirs {
            let candidate = join_key(&dir, raw);
            if std::fs::metadata(&candidate)
                .map(|m| m.is_file())
                .unwrap_or(false)
            {
                return Some(candidate);
            }
        }
        None
    }
}

/// Open document input for incremental caches, tagged by its internal
/// per-document revision (never the client-supplied LSP version).
#[derive(Debug, Clone)]
pub(crate) struct OpenDocInput {
    pub(crate) text: String,
    pub(crate) dialect: Dialect,
    pub(crate) rev: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ContentTag {
    /// Open document identified by its monotonic per-document revision.
    Open(u64),
    /// Frozen workspace disk snapshot identified by `ws_rev`.
    Disk(u64),
    /// Live external include target identified by its raw bytes.
    Dynamic(Vec<u8>),
}

#[derive(Debug, Clone)]
struct CachedIncludes {
    tag: ContentTag,
    directives: Vec<IncludeDirective>,
}

#[derive(Debug, Clone)]
struct CachedModuleDefs {
    tag: ContentTag,
    defs: Vec<ModuleDefinition>,
}

#[derive(Debug, Clone)]
struct CachedNavFile {
    tag: ContentTag,
    nav: NavDoc,
}

#[derive(Debug)]
struct CachedWorkspace {
    doc_rev: u64,
    ws_rev: u64,
    disk_mode: DialectMode,
    has_includes: bool,
    dynamic_targets: BTreeMap<String, Vec<u8>>,
    nav: NavWorkspace,
}

#[derive(Debug, Clone)]
struct EffectiveDoc {
    key: String,
    text: String,
    dialect: Dialect,
    tag: ContentTag,
}

struct ClosureResult {
    docs: Vec<EffectiveDoc>,
    dynamic_targets: BTreeMap<String, Vec<u8>>,
    has_includes: bool,
}

#[derive(Debug, Clone)]
struct TableDocEntry {
    dialect: Dialect,
    tag: ContentTag,
}

#[derive(Debug)]
struct TableState {
    ws_rev: u64,
    disk_mode: DialectMode,
    has_includes: bool,
    docs: BTreeMap<String, TableDocEntry>,
}

/// Persistent workspace caches shared by navigation requests and the
/// incremental diagnostic module table.
#[derive(Debug, Default)]
pub(crate) struct NavCache {
    includes: HashMap<(String, Dialect), CachedIncludes>,
    module_defs: HashMap<(String, Dialect), CachedModuleDefs>,
    nav_files: HashMap<(String, Dialect), CachedNavFile>,
    workspace: Option<CachedWorkspace>,
    table_state: Option<TableState>,
}

impl NavCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// True when the cached workspace can be borrowed without any disk probe,
    /// cloning, or reparsing: no effective document has an `` `include ``
    /// directive and all internal revisions/modes are unchanged.
    pub(crate) fn fast_hit(&self, doc_rev: u64, ws_rev: u64, disk_mode: DialectMode) -> bool {
        self.workspace
            .as_ref()
            .map(|ws| {
                !ws.has_includes
                    && ws.doc_rev == doc_rev
                    && ws.ws_rev == ws_rev
                    && ws.disk_mode == disk_mode
            })
            .unwrap_or(false)
    }

    pub(crate) fn current(&self) -> Option<&NavWorkspace> {
        self.workspace.as_ref().map(|ws| &ws.nav)
    }

    /// Drop all disk-derived parse caches after a workspace config rebuild.
    pub(crate) fn drop_disk_caches(&mut self) {
        self.workspace = None;
        self.table_state = None;
        self.includes
            .retain(|_, entry| matches!(entry.tag, ContentTag::Open(_)));
        self.module_defs
            .retain(|_, entry| matches!(entry.tag, ContentTag::Open(_)));
        self.nav_files
            .retain(|_, entry| matches!(entry.tag, ContentTag::Open(_)));
    }

    fn ensure_includes<'a>(
        map: &'a mut HashMap<(String, Dialect), CachedIncludes>,
        key: &str,
        text: &str,
        dialect: Dialect,
        tag: &ContentTag,
    ) -> &'a [IncludeDirective] {
        let cache_key = (key.to_string(), dialect);
        let stale = map
            .get(&cache_key)
            .map(|entry| entry.tag != *tag)
            .unwrap_or(true);
        if stale {
            let directives = if text.contains("`include") {
                find_include_directives(text, dialect)
            } else {
                Vec::new()
            };
            map.insert(
                cache_key.clone(),
                CachedIncludes {
                    tag: tag.clone(),
                    directives,
                },
            );
        }
        &map.get(&cache_key).unwrap().directives
    }

    fn ensure_module_defs(
        &mut self,
        key: &str,
        text: &str,
        dialect: Dialect,
        tag: &ContentTag,
    ) {
        let cache_key = (key.to_string(), dialect);
        let stale = self
            .module_defs
            .get(&cache_key)
            .map(|entry| entry.tag != *tag)
            .unwrap_or(true);
        if stale {
            let defs = module_definitions(text, dialect);
            self.module_defs.insert(
                cache_key,
                CachedModuleDefs {
                    tag: tag.clone(),
                    defs,
                },
            );
        }
    }

    fn ensure_nav_doc(
        &mut self,
        key: &str,
        text: &str,
        dialect: Dialect,
        tag: &ContentTag,
    ) -> &NavDoc {
        let cache_key = (key.to_string(), dialect);
        let stale = self
            .nav_files
            .get(&cache_key)
            .map(|entry| entry.tag != *tag)
            .unwrap_or(true);
        if stale {
            let includes =
                Self::ensure_includes(&mut self.includes, key, text, dialect, tag).to_vec();
            self.ensure_module_defs(key, text, dialect, tag);
            let defs = self
                .module_defs
                .get(&cache_key)
                .map(|entry| entry.defs.clone())
                .unwrap_or_default();
            let nav = build_nav_doc_with_parsed(key.to_string(), text, dialect, &defs, &includes);
            self.nav_files.insert(
                cache_key.clone(),
                CachedNavFile {
                    tag: tag.clone(),
                    nav,
                },
            );
        }
        &self.nav_files.get(&cache_key).unwrap().nav
    }

    fn compute_effective_docs(
        &mut self,
        index: &WorkspaceIndex,
        open_docs: &BTreeMap<String, OpenDocInput>,
        disk_mode: DialectMode,
        ws_rev: u64,
    ) -> ClosureResult {
        let mut docs: BTreeMap<String, String> = BTreeMap::new();
        let mut tags: BTreeMap<String, ContentTag> = BTreeMap::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        let mut queued: HashSet<String> = HashSet::new();
        let mut processed: HashSet<String> = HashSet::new();
        let mut dynamic_targets: BTreeMap<String, Vec<u8>> = BTreeMap::new();

        for key in &index.source_keys {
            if open_docs.contains_key(key) {
                continue;
            }
            if let Some(text) = index.disk_files.get(key) {
                if docs.insert(key.clone(), text.clone()).is_none() {
                    queued.insert(key.clone());
                    queue.push_back(key.clone());
                    tags.insert(key.clone(), ContentTag::Disk(ws_rev));
                }
            }
        }
        for (key, doc) in open_docs {
            docs.insert(key.clone(), doc.text.clone());
            tags.insert(key.clone(), ContentTag::Open(doc.rev));
            if queued.insert(key.clone()) {
                queue.push_back(key.clone());
            }
        }

        let mut disk_count = docs
            .keys()
            .filter(|key| !open_docs.contains_key(*key))
            .count();
        let mut has_includes = false;

        while let Some(key) = queue.pop_front() {
            if !processed.insert(key.clone()) {
                continue;
            }
            let Some(text) = docs.get(&key).cloned() else {
                continue;
            };
            let tag = tags
                .get(&key)
                .cloned()
                .unwrap_or_else(|| ContentTag::Dynamic(text.as_bytes().to_vec()));
            // Include directives are always scanned with the fixed
            // SystemVerilog dialect in the effective-closure semantics.
            let directives = Self::ensure_includes(
                &mut self.includes,
                &key,
                &text,
                Dialect::SystemVerilog,
                &tag,
            )
            .to_vec();
            if !directives.is_empty() {
                has_includes = true;
            }
            for inc in directives {
                let Some(target_key) = index.resolve_include(&key, &inc.raw_path) else {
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
                let content = if let Some(text) = index.disk_files.get(&target_key) {
                    Some((text.clone(), ContentTag::Disk(ws_rev)))
                } else {
                    read_disk_bytes(&target_key).and_then(|bytes| {
                        let tag = ContentTag::Dynamic(bytes.clone());
                        match String::from_utf8(bytes) {
                            Ok(text) => {
                                dynamic_targets
                                    .insert(target_key.clone(), text.as_bytes().to_vec());
                                Some((text, tag))
                            }
                            Err(_) => None,
                        }
                    })
                };
                let Some((content, target_tag)) = content else {
                    continue;
                };
                docs.insert(target_key.clone(), content);
                tags.insert(target_key.clone(), target_tag);
                disk_count += 1;
                queued.insert(target_key.clone());
                queue.push_back(target_key);
            }
        }

        let effective = docs
            .into_iter()
            .map(|(key, text)| {
                if let Some(open) = open_docs.get(&key) {
                    EffectiveDoc {
                        key,
                        text,
                        dialect: open.dialect,
                        tag: ContentTag::Open(open.rev),
                    }
                } else {
                    let dialect = disk_mode.resolve(Dialect::detect("", &key));
                    let tag = tags.remove(&key).unwrap_or_else(|| {
                        ContentTag::Dynamic(text.as_bytes().to_vec())
                    });
                    EffectiveDoc {
                        key,
                        text,
                        dialect,
                        tag,
                    }
                }
            })
            .collect();

        ClosureResult {
            docs: effective,
            dynamic_targets,
            has_includes,
        }
    }

    pub(crate) fn ensure_workspace(
        &mut self,
        index: &WorkspaceIndex,
        open_docs: &BTreeMap<String, OpenDocInput>,
        disk_mode: DialectMode,
        doc_rev: u64,
        ws_rev: u64,
    ) {
        if self.fast_hit(doc_rev, ws_rev, disk_mode) {
            return;
        }
        let closure = self.compute_effective_docs(index, open_docs, disk_mode, ws_rev);
        let unchanged = match &self.workspace {
            Some(cached) => {
                cached.doc_rev == doc_rev
                    && cached.ws_rev == ws_rev
                    && cached.disk_mode == disk_mode
                    && cached.has_includes == closure.has_includes
                    && cached.dynamic_targets == closure.dynamic_targets
                    && cached.nav.docs.len() == closure.docs.len()
                    && cached
                        .nav
                        .docs
                        .iter()
                        .zip(closure.docs.iter())
                        .all(|(nav_doc, effective)| {
                            nav_doc.key == effective.key
                                && nav_doc.text == effective.text
                                && nav_doc.dialect == effective.dialect
                        })
            }
            None => false,
        };
        if unchanged {
            return;
        }

        let mut nav_docs = Vec::with_capacity(closure.docs.len());
        for effective in &closure.docs {
            let nav_doc = self
                .ensure_nav_doc(
                    &effective.key,
                    &effective.text,
                    effective.dialect,
                    &effective.tag,
                )
                .clone();
            nav_docs.push(nav_doc);
        }
        let nav = NavWorkspace {
            docs: nav_docs,
            include_paths: index.include_paths.clone(),
            filelist_incdirs: index.filelist_incdirs.clone(),
            roots: index.roots.clone(),
        };
        self.workspace = Some(CachedWorkspace {
            doc_rev,
            ws_rev,
            disk_mode,
            has_includes: closure.has_includes,
            dynamic_targets: closure.dynamic_targets,
            nav,
        });
    }

    /// Recompute the module table from cached per-file definitions.
    pub(crate) fn compute_module_table(
        &mut self,
        index: &WorkspaceIndex,
        open_docs: &BTreeMap<String, OpenDocInput>,
        disk_mode: DialectMode,
        ws_rev: u64,
    ) -> ModuleTable {
        let closure = self.compute_effective_docs(index, open_docs, disk_mode, ws_rev);
        for effective in &closure.docs {
            self.ensure_module_defs(
                &effective.key,
                &effective.text,
                effective.dialect,
                &effective.tag,
            );
        }
        let mut defs: Vec<&[ModuleDefinition]> = Vec::with_capacity(closure.docs.len());
        for effective in &closure.docs {
            if let Some(entry) = self
                .module_defs
                .get(&(effective.key.clone(), effective.dialect))
            {
                defs.push(entry.defs.as_slice());
            }
        }
        let table_state = TableState {
            ws_rev,
            disk_mode,
            has_includes: closure.has_includes,
            docs: closure
                .docs
                .iter()
                .map(|d| {
                    (
                        d.key.clone(),
                        TableDocEntry {
                            dialect: d.dialect,
                            tag: d.tag.clone(),
                        },
                    )
                })
                .collect(),
        };
        self.table_state = Some(table_state);
        compute_module_table_from_defs(defs.into_iter().flatten())
    }

    /// Incrementally refresh the diagnostic module table when a single document
    /// lifecycle event changed `changed_key`, with no active include closure and
    /// unchanged disk index/dialect. Returns `None` when the general closure
    /// path is required (caller then performs a full recomputation).
    pub(crate) fn refresh_module_table_for_doc(
        &mut self,
        index: &WorkspaceIndex,
        open_docs: &BTreeMap<String, OpenDocInput>,
        disk_mode: DialectMode,
        ws_rev: u64,
        changed_key: &str,
        table: &mut ModuleTable,
    ) -> Option<HashSet<String>> {
        {
            let state = self.table_state.as_ref()?;
            if state.ws_rev != ws_rev || state.disk_mode != disk_mode || state.has_includes {
                return None;
            }
        }
        let old_entry = self
            .table_state
            .as_ref()?
            .docs
            .get(changed_key)
            .map(|entry| TableDocEntry {
                dialect: entry.dialect,
                tag: entry.tag.clone(),
            });
        let old_names: HashSet<String> = if let Some(entry) = &old_entry {
            let cached = self
                .module_defs
                .get(&(changed_key.to_string(), entry.dialect))?;
            if cached.tag != entry.tag {
                return None;
            }
            cached
                .defs
                .iter()
                .filter(|d| !d.name.is_empty())
                .map(|d| d.name.clone())
                .collect()
        } else {
            HashSet::new()
        };

        let new_doc: Option<(TableDocEntry, &str)> = if let Some(open) = open_docs.get(changed_key)
        {
            let tag = ContentTag::Open(open.rev);
            let directives = Self::ensure_includes(
                &mut self.includes,
                changed_key,
                &open.text,
                Dialect::SystemVerilog,
                &tag,
            );
            if !directives.is_empty() {
                return None;
            }
            Some((
                TableDocEntry {
                    dialect: open.dialect,
                    tag,
                },
                open.text.as_str(),
            ))
        } else if index.source_keys.iter().any(|key| key == changed_key) {
            let text = index.disk_files.get(changed_key)?;
            let dialect = disk_mode.resolve(Dialect::detect("", changed_key));
            let tag = ContentTag::Disk(ws_rev);
            let directives = Self::ensure_includes(
                &mut self.includes,
                changed_key,
                text,
                Dialect::SystemVerilog,
                &tag,
            );
            if !directives.is_empty() {
                return None;
            }
            Some((TableDocEntry { dialect, tag }, text.as_str()))
        } else {
            None
        };

        let new_names: HashSet<String> = if let Some((entry, text)) = &new_doc {
            self.ensure_module_defs(changed_key, text, entry.dialect, &entry.tag);
            let cached = self
                .module_defs
                .get(&(changed_key.to_string(), entry.dialect))?;
            if cached.tag != entry.tag {
                return None;
            }
            cached
                .defs
                .iter()
                .filter(|d| !d.name.is_empty())
                .map(|d| d.name.clone())
                .collect()
        } else {
            HashSet::new()
        };

        {
            let state = self.table_state.as_mut()?;
            match &new_doc {
                Some((entry, _)) => {
                    state
                        .docs
                        .insert(changed_key.to_string(), entry.clone());
                }
                None => {
                    state.docs.remove(changed_key);
                }
            }
        }

        let affected: HashSet<String> = old_names.union(&new_names).cloned().collect();
        let mut affected_defs: HashMap<String, Vec<(bool, ModuleSignature)>> = affected
            .iter()
            .map(|name| (name.clone(), Vec::new()))
            .collect();
        {
            let state = self.table_state.as_ref()?;
            for (doc_key, doc_entry) in &state.docs {
                let cached = self
                    .module_defs
                    .get(&(doc_key.clone(), doc_entry.dialect))?;
                if cached.tag != doc_entry.tag {
                    return None;
                }
                for def in &cached.defs {
                    if def.name.is_empty() {
                        continue;
                    }
                    if let Some(list) = affected_defs.get_mut(&def.name) {
                        list.push((
                            def.has_conditional,
                            ModuleSignature {
                                name: def.name.clone(),
                                ports: def.ports.clone(),
                            },
                        ));
                    }
                }
            }
        }

        let mut changed: HashSet<String> = HashSet::new();
        for name in affected {
            let list = affected_defs.remove(&name).unwrap_or_default();
            let old_status = table.statuses.get(&name).cloned();
            let (new_status, new_trusted) = module_availability(&name, &list);
            let differs = availability_differs(old_status.as_ref(), new_status.as_ref());
            match new_status {
                Some(status) => {
                    table.statuses.insert(name.clone(), status);
                }
                None => {
                    table.statuses.remove(&name);
                }
            }
            match new_trusted {
                Some(sig) => {
                    table.trusted.insert(name.clone(), sig);
                }
                None => {
                    table.trusted.remove(&name);
                }
            }
            if differs {
                changed.insert(name);
            }
        }
        Some(changed)
    }
}

fn module_availability(
    name: &str,
    list: &[(bool, ModuleSignature)],
) -> (Option<ModuleAvailability>, Option<ModuleSignature>) {
    let total = list.len();
    if total == 0 {
        return (None, None);
    }
    let conditional_count = list.iter().filter(|(conditional, _)| *conditional).count();
    let ordinary_count = total - conditional_count;
    if total == 1 && ordinary_count == 1 {
        let sig = list[0].1.clone();
        let semantic = SemanticSignature {
            name: name.to_string(),
            ports: sig
                .ports
                .iter()
                .map(|port| SemanticPort {
                    name: port.name.clone(),
                    direction: port.direction,
                })
                .collect(),
        };
        (
            Some(ModuleAvailability::Unique(semantic)),
            Some(sig),
        )
    } else if ordinary_count == 0 {
        (Some(ModuleAvailability::Conditional), None)
    } else {
        (Some(ModuleAvailability::Duplicate), None)
    }
}

fn availability_differs(
    old: Option<&ModuleAvailability>,
    new: Option<&ModuleAvailability>,
) -> bool {
    match (old, new) {
        (Some(ModuleAvailability::Unique(a)), Some(ModuleAvailability::Unique(b))) => a != b,
        (None, None) => false,
        (Some(ModuleAvailability::Duplicate), Some(ModuleAvailability::Duplicate)) => false,
        (Some(ModuleAvailability::Conditional), Some(ModuleAvailability::Conditional)) => false,
        _ => true,
    }
}

fn is_ident_like(tok: NTok, _text: &str) -> bool {
    matches!(tok.kind, TokenKind::Identifier | TokenKind::EscapedIdentifier)
}

fn direction_word(text: &str) -> Option<PortDirection> {
    match text {
        "input" => Some(PortDirection::Input),
        "output" => Some(PortDirection::Output),
        "inout" => Some(PortDirection::Inout),
        "ref" => Some(PortDirection::Ref),
        _ => None,
    }
}

fn is_type_word(text: &str) -> bool {
    matches!(
        text,
        "wire"
            | "reg"
            | "logic"
            | "bit"
            | "integer"
            | "int"
            | "shortint"
            | "longint"
            | "byte"
            | "time"
            | "real"
            | "realtime"
            | "shortreal"
            | "string"
            | "chandle"
            | "event"
            | "tri"
            | "tri0"
            | "tri1"
            | "triand"
            | "trior"
            | "trireg"
            | "wand"
            | "wor"
            | "supply0"
            | "supply1"
            | "uwire"
            | "var"
            | "signed"
            | "unsigned"
            | "const"
            | "static"
            | "automatic"
            | "type"
            | "struct"
            | "union"
            | "enum"
            | "packed"
            | "interface"
            | "modport"
            | "parameter"
            | "localparam"
            | "genvar"
            | "input"
            | "output"
            | "inout"
            | "ref"
    )
}

fn is_parameter_word(text: &str) -> bool {
    matches!(text, "parameter" | "localparam" | "genvar")
}

fn is_nav_decl_start(toks: &[NTok], idx: usize, end: usize, text: &str) -> bool {
    if idx >= end {
        return false;
    }
    let t = toks[idx].text(text);
    if direction_word(t).is_some() || is_type_word(t) || is_parameter_word(t) {
        return true;
    }
    // Custom type declaration: `my_type sig;` (not instantiation/cast).
    if is_ident_like(toks[idx], text) && !is_type_word(t) {
        let mut j = idx + 1;
        while j < end && toks[j].text(text) == "[" {
            let mut depth = 0i32;
            let mut k = j;
            while k < end {
                if toks[k].text(text) == "[" {
                    depth += 1;
                } else if toks[k].text(text) == "]" {
                    depth -= 1;
                    if depth == 0 {
                        k += 1;
                        break;
                    }
                }
                k += 1;
            }
            j = k;
        }
        if j < end
            && is_ident_like(toks[j], text)
            && !is_type_word(toks[j].text(text))
            && j + 1 < end
        {
            let after = toks[j + 1].text(text);
            if matches!(after, ";" | "," | "=" | "[") {
                return true;
            }
        }
    }
    false
}

fn leading_doc_comment(text: &str, decl_start: usize) -> Option<String> {
    let before = &text[..decl_start.min(text.len())];
    let line_idx = before.bytes().filter(|&b| b == b'\n').count();
    if line_idx == 0 {
        return None;
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut idx = line_idx.min(lines.len());
    let mut collected: Vec<String> = Vec::new();
    while idx > 0 {
        idx -= 1;
        let raw = lines.get(idx).copied().unwrap_or("");
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("//") {
            collected.push(rest.trim().to_string());
            continue;
        }
        if trimmed.ends_with("*/") {
            // Collect a contiguous block comment (single or multi-line).
            let mut block_lines: Vec<String> = Vec::new();
            let mut k = idx;
            let mut found_start = false;
            loop {
                let l = lines.get(k).copied().unwrap_or("").trim();
                if let Some(pos) = l.find("/*") {
                    let inner = &l[pos + 2..];
                    if k == idx {
                        let content = inner.strip_suffix("*/").unwrap_or(inner);
                        block_lines.push(content.trim().to_string());
                    } else {
                        block_lines.push(inner.trim().to_string());
                    }
                    found_start = true;
                    idx = k;
                    break;
                }
                block_lines.push(l.trim_start_matches('*').trim().to_string());
                if k == 0 {
                    break;
                }
                k -= 1;
            }
            if !found_start {
                break;
            }
            block_lines.reverse();
            let joined = block_lines
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if !joined.is_empty() {
                collected.push(joined);
            }
            continue;
        }
        break;
    }
    if collected.is_empty() {
        None
    } else {
        collected.reverse();
        Some(collected.join("\n"))
    }
}

fn line_range_for(text: &str, start: usize, end: usize) -> (usize, usize) {
    let line_start = text[..start.min(text.len())]
        .rfind('\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    let line_end = text[end.min(text.len())..]
        .find('\n')
        .map(|i| end.min(text.len()) + i)
        .unwrap_or(text.len());
    (line_start, line_end)
}

// Token helpers that need source text live in NavBuilder.
struct NavBuilder<'a> {
    key: &'a str,
    text: &'a str,
    toks: Vec<NTok>,
    decls: Vec<NavDecl>,
    occs: Vec<Occ>,
    includes: Vec<IncludeOcc>,
    scopes: Vec<NavScope>,
    next_scope_id: usize,
}

impl<'a> NavBuilder<'a> {
    fn t(&self, idx: usize) -> &'a str {
        if idx < self.toks.len() {
            self.toks[idx].text(self.text)
        } else {
            ""
        }
    }

    fn find_close(&self, open_idx: usize, end: usize, open: &str, close: &str) -> Option<usize> {
        if open_idx >= end || self.t(open_idx) != open {
            return None;
        }
        let mut depth = 0i32;
        let mut i = open_idx;
        while i < end {
            let t = self.t(i);
            if t == open {
                depth += 1;
            } else if t == close {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            i += 1;
        }
        None
    }

    fn push_decl(&mut self, mut decl: NavDecl) -> usize {
        let idx = self.decls.len();
        decl.full_range = self.ensure_range(decl.full_range, decl.name_range);
        self.decls.push(decl);
        idx
    }

    fn ensure_range(&self, full: (usize, usize), name: (usize, usize)) -> (usize, usize) {
        let mut s = full.0.min(self.text.len());
        let mut e = full.1.min(self.text.len());
        if e < s {
            e = s;
        }
        if name.0 < s {
            s = name.0;
        }
        if name.1 > e {
            e = name.1;
        }
        (s, e)
    }
}

fn build_nav_doc(key: String, text: &str, dialect: Dialect) -> NavDoc {
    let includes = find_include_directives(text, dialect);
    let module_defs = module_definitions(text, dialect);
    build_nav_doc_with_parsed(key, text, dialect, &module_defs, &includes)
}

fn build_nav_doc_with_parsed(
    key: String,
    text: &str,
    dialect: Dialect,
    module_defs: &[ModuleDefinition],
    include_directives: &[IncludeDirective],
) -> NavDoc {
    let mut builder = NavBuilder {
        key: &key,
        text,
        toks: Vec::new(),
        decls: Vec::new(),
        occs: Vec::new(),
        includes: Vec::new(),
        scopes: Vec::new(),
        next_scope_id: 1,
    };
    // Reuse the parser's signature token stream so numeric literals are merged
    // identically in diagnostics and navigation (literal fragments are never
    // treated as identifiers/signals).
    builder.toks = make_sig_tokens(text, dialect)
        .into_iter()
        .map(|t| NTok {
            kind: t.kind,
            start: t.start,
            end: t.end,
        })
        .collect();

    // Includes.
    for inc in include_directives {
        builder.includes.push(IncludeOcc {
            raw_path: inc.raw_path.clone(),
            path_range: inc.path_range,
        });
    }

    // `define macros and directive names.
    let tok_len = builder.toks.len();
    for idx in 0..tok_len {
        if builder.toks[idx].kind != TokenKind::DirectiveLine {
            continue;
        }
        let tok = builder.toks[idx];
        let line = builder.t(idx);
        let abs = tok.start;
        let Some(rest) = line.strip_prefix('`') else {
            continue;
        };
        let word_end = rest
            .bytes()
            .position(|b| !(b.is_ascii_alphanumeric() || b == b'_'))
            .unwrap_or(rest.len());
        let dir = &rest[..word_end];
        if dir != "define" {
            continue;
        }
        let bytes = line.as_bytes();
        let mut p = 1 + word_end;
        while p < bytes.len() && (bytes[p] as char).is_ascii_whitespace() {
            p += 1;
        }
        let name_start = p;
        while p < bytes.len()
            && (bytes[p].is_ascii_alphanumeric() || matches!(bytes[p], b'_' | b'$'))
        {
            p += 1;
        }
        if p == name_start {
            continue;
        }
        let name = line[name_start..p].to_string();
        let body = line[p..].trim().to_string();
        let name_range = (abs + name_start, abs + p);
        let full_range = (tok.start, tok.end);
        let doc = leading_doc_comment(text, tok.start);
        builder.push_decl(NavDecl {
            kind: DeclKind::Define,
            name,
            name_range,
            full_range,
            module_offset: None,
            module_name: None,
            scope_id: 0,
            direction: None,
            type_text: String::new(),
            width_text: String::new(),
            detail: body.clone(),
            doc_comment: doc,
            body_text: Some(body),
            container: None,
        });
    }

    // Macro uses (all MacroName tokens).
    for idx in 0..builder.toks.len() {
        if builder.toks[idx].kind == TokenKind::MacroName {
            let tok = builder.toks[idx];
            let raw = builder.t(idx);
            let name = raw.trim_start_matches('`').to_string();
            if !name.is_empty() {
                builder.occs.push(Occ {
                    range: (tok.start, tok.end),
                    target: OccTarget::Macro { name },
                });
            }
        }
    }

    // Modules (including conditional) from the parser's header definitions.
    for def in module_defs {
        if def.name.is_empty() {
            continue;
        }
        build_module(&mut builder, def);
    }

    // Also scan modules missed by parser? parser includes all module/macromodule.
    // Sort occurrences/declarations not required internally; queries use ranges.

    let final_key = builder.key.to_string();
    NavDoc {
        key: final_key,
        text: text.to_string(),
        line_index: LineIndex::new(text),
        decls: builder.decls,
        occs: builder.occs,
        includes: builder.includes,
        scopes: builder.scopes,
        dialect,
    }
}

#[derive(Debug, Clone)]
struct TempName {
    kind: DeclKind,
    name: String,    name_range: (usize, usize),
    direction: Option<PortDirection>,
    type_text: String,
    width_text: String,
    init_range: Option<(usize, usize)>,
    full_range: (usize, usize),
    doc: Option<String>,
}

#[derive(Debug, Clone)]
struct TempSubprogram {
    kind: DeclKind,
    name: String,    name_range: (usize, usize),
    full_range: (usize, usize),
    doc: Option<String>,
    detail: String,
    body_start_idx: usize,
    end_kw_idx: usize,
    args: Vec<TempName>,
}

fn parse_decl_segment(
    b: &NavBuilder<'_>,
    start_idx: usize,
    end_idx: usize,
    text: &str,
) -> (Option<PortDirection>, bool, bool, String, String, Vec<TempName>, usize) {
    // Returns (direction, is_param, is_localparam, type_text, width_text, names, next_idx).
    let mut i = start_idx;
    let mut direction = None;
    let mut is_param = false;
    let mut is_localparam = false;
    let mut type_words: Vec<String> = Vec::new();
    let mut widths: Vec<String> = Vec::new();
    while i < end_idx {
        let t = b.t(i);
        if let Some(d) = direction_word(t) {
            direction = Some(d);
            i += 1;
            continue;
        }
        if t == "parameter" || t == "genvar" {
            is_param = true;
            i += 1;
            continue;
        }
        if t == "localparam" {
            is_param = true;
            is_localparam = true;
            i += 1;
            continue;
        }
        if is_type_word(t) {
            if t != "signed" && t != "unsigned" {
                type_words.push(t.to_string());
            }
            i += 1;
            continue;
        }
        if t == "[" || t == "(" {
            let close = if t == "[" { "]" } else { ")" };
            if let Some(c) = b.find_close(i, end_idx, t, close) {
                if t == "[" {
                    widths.push(text[b.toks[i].start..b.toks[c].end].trim().to_string());
                }
                i = c + 1;
                continue;
            }
            break;
        }
        if is_ident_like(b.toks[i], text) {
            // Custom type if followed by another identifier / dims then name.
            let mut j = i + 1;
            while j < end_idx && b.t(j) == "[" {
                j = b.find_close(j, end_idx, "[", "]").map(|c| c + 1).unwrap_or(end_idx);
            }
            if j < end_idx
                && is_ident_like(b.toks[j], text)
                && !is_type_word(b.t(j))
                && matches!(b.t(j + 1), ";" | "," | "=" | "[" | "" )
            {
                type_words.push(b.t(i).to_string());
                i += 1;
                continue;
            }
        }
        break;
    }
    let mut names: Vec<TempName> = Vec::new();
    loop {
        if i >= end_idx {
            break;
        }
        let t = b.t(i);
        if t == ";" {
            i += 1;
            break;
        }
        if t == "," {
            i += 1;
            continue;
        }
        if !is_ident_like(b.toks[i], text) || is_type_word(t) {
            i += 1;
            continue;
        }
        let name = t.to_string();
        let name_range = (b.toks[i].start, b.toks[i].end);
        i += 1;
        while i < end_idx && b.t(i) == "[" {
            i = b.find_close(i, end_idx, "[", "]").map(|c| c + 1).unwrap_or(end_idx);
        }
        let mut init_range = None;
        if i < end_idx && b.t(i) == "=" {
            i += 1;
            let init_start = i;
            let mut paren = 0i32;
            let mut brack = 0i32;
            let mut brace = 0i32;
            while i < end_idx {
                let tt = b.t(i);
                match tt {
                    "(" => paren += 1,
                    ")" => paren = (paren - 1).max(0),
                    "[" => brack += 1,
                    "]" => brack = (brack - 1).max(0),
                    "{" => brace += 1,
                    "}" => brace = (brace - 1).max(0),
                    "," | ";" if paren == 0 && brack == 0 && brace == 0 => break,
                    _ => {}
                }
                i += 1;
            }
            if init_start < i {
                init_range = Some((b.toks[init_start].start, b.toks[i - 1].end));
            }
        }
        names.push(TempName {
            kind: if is_param {
                if is_localparam {
                    DeclKind::LocalParam
                } else {
                    DeclKind::Parameter
                }
            } else if direction.is_some() {
                DeclKind::Port
            } else {
                DeclKind::Signal
            },
            name,
            name_range,
            direction,
            type_text: type_words.join(" "),
            width_text: widths.join(" "),
            init_range,
            full_range: name_range,
            doc: None,
        });
        if i < end_idx && b.t(i) == "," {
            i += 1;
            continue;
        }
        if i < end_idx && b.t(i) == ";" {
            i += 1;
            break;
        }
        if i < end_idx && !is_ident_like(b.toks[i], text) && !matches!(b.t(i), "," | ";") {
            // leave unusual punctuation to outer loop only when at boundary
            if matches!(b.t(i), "end" | "endmodule" | "endfunction" | "endtask" | "begin") {
                break;
            }
            i += 1;
        }
    }
    (direction, is_param, is_localparam, type_words.join(" "), widths.join(" "), names, i)
}

fn split_segments(b: &NavBuilder<'_>, start: usize, end: usize) -> Vec<(usize, usize, Option<usize>, Option<usize>)> {
    // (start, end, before_comma_idx, after_comma_idx)
    let mut segs = Vec::new();
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut brace = 0i32;
    let mut seg_start = start;
    let mut before = None;
    for i in start..end {
        match b.t(i) {
            "(" => paren += 1,
            ")" => paren = (paren - 1).max(0),
            "[" => bracket += 1,
            "]" => bracket = (bracket - 1).max(0),
            "{" => brace += 1,
            "}" => brace = (brace - 1).max(0),
            "," if paren == 0 && bracket == 0 && brace == 0 => {
                segs.push((seg_start, i, before, Some(i)));
                before = Some(i);
                seg_start = i + 1;
            }
            _ => {}
        }
    }
    segs.push((seg_start, end, before, None));
    segs
}

type FunctionHeaderParse = (String, usize, usize, usize, u8, usize, String, Vec<TempName>);

fn parse_function_header(
    b: &NavBuilder<'_>,
    start_idx: usize,
    module_end: usize,
) -> Option<FunctionHeaderParse> {
    // returns (name, name_idx, name_range start..end via idx, body_start_idx, end_kw_idx, kind flag, detail, args)
    let is_task = b.t(start_idx) == "task";
    let end_kw = if is_task { "endtask" } else { "endfunction" };
    let end_kw_idx = (start_idx + 1..module_end)
        .find(|&i| b.t(i) == end_kw)
        .unwrap_or(module_end);
    let mut i = start_idx + 1;
    let mut name_idx = None;
    let mut arg_range = None;
    let mut body_start_idx = end_kw_idx;
    while i < end_kw_idx {
        let t = b.t(i);
        if t == ";" {
            body_start_idx = i + 1;
            break;
        }
        if t == "(" {
            if let Some(c) = b.find_close(i, end_kw_idx, "(", ")") {
                arg_range = Some((i + 1, c));
                i = c + 1;
                continue;
            }
            break;
        }
        if t == "[" {
            if let Some(c) = b.find_close(i, end_kw_idx, "[", "]") {
                i = c + 1;
                continue;
            }
            break;
        }
        if is_ident_like(b.toks[i], b.text) && !is_type_word(t) && !is_parameter_word(t) {
            name_idx = Some(i);
        }
        i += 1;
    }
    let name_idx = name_idx?;
    let name = b.t(name_idx).to_string();
    let name_range = (b.toks[name_idx].start, b.toks[name_idx].end);
    let mut args = Vec::new();
    if let Some((as_, ae)) = arg_range {
        for (s, e, _, _) in split_segments(b, as_, ae) {
            if s >= e {
                continue;
            }
            let (dir, _, _, ttype, width, names, _) = parse_decl_segment(b, s, e, b.text);
            for mut n in names {
                if n.kind == DeclKind::Signal && dir.is_some() {
                    n.kind = DeclKind::Local;
                }
                n.kind = DeclKind::Local;
                n.direction = dir;
                n.type_text = ttype.clone();
                n.width_text = width.clone();
                args.push(n);
            }
            let _ = name_range;
        }
    }
    let detail_end = if body_start_idx > 0 && body_start_idx <= end_kw_idx {
        b.toks[body_start_idx - 1].end
    } else {
        b.toks[name_idx].end
    };
    let detail = b.text[b.toks[start_idx].start..detail_end].trim().to_string();
    Some((
        name,
        name_idx,
        name_range.0,
        name_range.1,
        if is_task { 1 } else { 0 },
        body_start_idx,
        detail,
        args,
    ))
}

fn build_module(b: &mut NavBuilder<'_>, def: &ModuleDefinition) {
    let text = b.text;
    let module_offset = def.module_range.0;
    let module_name = def.name.clone();
    let module_start_byte = def.module_range.0;
    let module_end_byte = def.module_range.1;
    let module_end_idx = b
        .toks
        .iter()
        .position(|t| t.start >= module_end_byte)
        .unwrap_or(b.toks.len());
    let mod_start_idx = b
        .toks
        .iter()
        .position(|t| t.start >= module_start_byte)
        .unwrap_or(0);
    let name_idx = b
        .toks
        .iter()
        .position(|t| t.start == def.name_range.0)
        .unwrap_or(mod_start_idx + 1);
    let body_start_idx = b
        .toks
        .iter()
        .position(|t| t.start >= def.body_start)
        .unwrap_or(module_end_idx);
    let mut body_end_idx = module_end_idx;
    if body_end_idx > body_start_idx
        && b.t(body_end_idx - 1) == "endmodule"
    {
        body_end_idx -= 1;
    }

    // Header metadata for ANSI ports and header parameters.
    let mut port_meta: HashMap<String, (Option<PortDirection>, String, String)> = HashMap::new();
    let mut header_params: Vec<TempName> = Vec::new();
    {
        let mut hi = name_idx + 1;
        while hi < body_start_idx && b.t(hi) != ";" {
            if b.t(hi) == "#" && hi + 1 < body_start_idx && b.t(hi + 1) == "(" {
                if let Some(close) = b.find_close(hi + 1, body_start_idx, "(", ")") {
                    for (s, e, _, _) in split_segments(b, hi + 2, close) {
                        if s >= e {
                            continue;
                        }
                        let mut ss = s;
                        let mut kind = DeclKind::Parameter;
                        if b.t(ss) == "localparam" {
                            kind = DeclKind::LocalParam;
                        }
                        if b.t(ss) == "parameter" || b.t(ss) == "localparam" {
                            ss += 1;
                        }
                        let (dir, _, _, ttype, width, mut names, _) =
                            parse_decl_segment(b, ss, e, text);
                        for mut n in names.drain(..) {
                            n.kind = kind;
                            n.direction = dir;
                            n.type_text = ttype.clone();
                            n.width_text = width.clone();
                            header_params.push(n);
                        }
                    }
                    hi = close + 1;
                    continue;
                }
            }
            if b.t(hi) == "(" {
                if let Some(close) = b.find_close(hi, body_start_idx, "(", ")") {
                    for (s, e, _, _) in split_segments(b, hi + 1, close) {
                        if s >= e {
                            continue;
                        }
                        let (dir, _, _, ttype, width, names, _) =
                            parse_decl_segment(b, s, e, text);
                        if let Some(n) = names.last() {
                            port_meta.insert(
                                n.name.clone(),
                                (dir, ttype, width),
                            );
                        }
                    }
                    hi = close + 1;
                    continue;
                }
            }
            hi += 1;
        }
    }

    // Pre-scan module-level declarations and subprograms (Pass A).
    let mut body_temps: Vec<TempName> = Vec::new();
    let mut subprograms: Vec<TempSubprogram> = Vec::new();
    {
        let mut i = body_start_idx;
        while i < body_end_idx {
            let t = b.t(i);
            if b.toks[i].kind == TokenKind::DirectiveLine {
                i += 1;
                continue;
            }
            if t == "function" || t == "task" {
                if let Some((name, name_idx, ns, ne, kind_flag, body_start, detail, args)) =
                    parse_function_header(b, i, body_end_idx)
                {
                    let end_kw = if kind_flag == 1 { "endtask" } else { "endfunction" };
                    let end_kw_idx = (i + 1..body_end_idx)
                        .find(|&k| b.t(k) == end_kw)
                        .unwrap_or(body_end_idx);
                    let full_end = if end_kw_idx < body_end_idx {
                        b.toks[end_kw_idx].end
                    } else {
                        b.toks[name_idx].end
                    };
                    subprograms.push(TempSubprogram {
                        kind: if kind_flag == 1 { DeclKind::Task } else { DeclKind::Function },
                        name: name.clone(),
                                    name_range: (ns, ne),
                        full_range: (b.toks[i].start, full_end),
                        doc: leading_doc_comment(text, b.toks[i].start),
                        detail,
                        body_start_idx: body_start,
                        end_kw_idx,
                        args,
                    });
                    i = if end_kw_idx < body_end_idx { end_kw_idx + 1 } else { body_end_idx };
                    continue;
                }
            }
            if t == "always" || t == "always_ff" || t == "always_comb" || t == "always_latch"
                || t == "initial" || t == "final"
            {
                i = skip_procedural_item(b, i, body_end_idx);
                continue;
            }
            if t == "generate" || t == "endgenerate" {
                i += 1;
                continue;
            }
            if is_instantiation_at(b, i, body_end_idx) {
                i = skip_instantiation(b, i, body_end_idx);
                continue;
            }
            if is_nav_decl_start(&b.toks, i, body_end_idx, text) {
                let (dir, is_param, is_lp, ttype, width, mut names, next) =
                    parse_decl_segment(b, i, body_end_idx, text);
                let stmt_start = b.toks[i].start;
                let stmt_end = if next > i {
                    b.toks[next - 1].end
                } else {
                    b.toks[i].end
                };
                for n in names.drain(..) {
                    let mut n = n;
                    n.kind = if is_param {
                        if is_lp {
                            DeclKind::LocalParam
                        } else {
                            DeclKind::Parameter
                        }
                    } else if dir.is_some() {
                        DeclKind::Port
                    } else {
                        DeclKind::Signal
                    };
                    n.direction = dir;
                    n.type_text = ttype.clone();
                    n.width_text = width.clone();
                    n.full_range = (stmt_start, stmt_end);
                    n.doc = leading_doc_comment(text, stmt_start);
                    body_temps.push(n);
                }
                i = if next > i { next } else { i + 1 };
                continue;
            }
            i += 1;
        }
    }

    // Module declaration symbol.
    let module_doc = leading_doc_comment(text, module_start_byte);
    let port_sig_parts: Vec<String> = def
        .ports
        .iter()
        .map(|p| {
            let dir = p.direction.map(|d| d.word()).unwrap_or("");
            if dir.is_empty() {
                p.name.clone()
            } else {
                format!("{dir} {}", p.name)
            }
        })
        .collect();
    let module_detail = format!(
        "module {}({})",
        def.name,
        port_sig_parts.join(", ")
    );
    b.push_decl(NavDecl {
        kind: DeclKind::Module,
        name: def.name.clone(),
        name_range: def.name_range,
        full_range: def.module_range,
        module_offset: Some(module_offset),
        module_name: Some(def.name.clone()),
        scope_id: 0,
        direction: None,
        type_text: String::new(),
        width_text: String::new(),
        detail: module_detail,
        doc_comment: module_doc,
        body_text: None,
        container: None,
    });
    // Register module scope symbols.
    let mut module_symbols: HashMap<String, usize> = HashMap::new();
    let mut subprograms_map: HashMap<String, usize> = HashMap::new();

    // Body declaration metadata (used to enrich non-ANSI ports too).
    let mut body_meta_by_name: HashMap<String, (Option<PortDirection>, String, String)> = HashMap::new();
    for t in &body_temps {
        if !body_meta_by_name.contains_key(&t.name) {
            body_meta_by_name.insert(
                t.name.clone(),
                (t.direction, t.type_text.clone(), t.width_text.clone()),
            );
        }
    }

    // Create ports from parser definitions.
    for port in &def.ports {
        let meta = port_meta
            .get(&port.name)
            .cloned()
            .or_else(|| body_meta_by_name.get(&port.name).cloned())
            .unwrap_or((port.direction, String::new(), String::new()));
        let direction = port.direction.or(meta.0);
        let type_text = meta.1;
        let width_text = meta.2;
        let doc = leading_doc_comment(text, port.range.0);
        let full = line_range_for(text, port.range.0, port.range.1);
        let idx = b.push_decl(NavDecl {
            kind: DeclKind::Port,
            name: port.name.clone(),
            name_range: port.range,
            full_range: full,
            module_offset: Some(module_offset),
            module_name: Some(module_name.clone()),
            scope_id: 0,
            direction,
            type_text,
            width_text,
            detail: String::new(),
            doc_comment: doc,
            body_text: None,
            container: Some(module_name.clone()),
        });
        module_symbols.entry(port.name.clone()).or_insert(idx);
    }

    // Header parameters.
    for n in header_params {
        let doc = leading_doc_comment(text, n.name_range.0);
        let full = line_range_for(text, n.name_range.0, n.name_range.1);
        let idx = b.push_decl(NavDecl {
            kind: n.kind,
            name: n.name.clone(),
            name_range: n.name_range,
            full_range: full,
            module_offset: Some(module_offset),
            module_name: Some(module_name.clone()),
            scope_id: 0,
            direction: n.direction,
            type_text: n.type_text,
            width_text: n.width_text,
            detail: String::new(),
            doc_comment: doc,
            body_text: None,
            container: Some(module_name.clone()),
        });
        module_symbols.entry(n.name).or_insert(idx);
    }

    // Body declarations.
    for n in body_temps {
        if module_symbols.contains_key(&n.name) {
            // Merge metadata into an existing port/symbol without duplicating it.
            if let Some(&existing) = module_symbols.get(&n.name) {
                let decl = &mut b.decls[existing];
                if decl.direction.is_none() {
                    decl.direction = n.direction;
                }
                if decl.type_text.is_empty() && !n.type_text.is_empty() {
                    decl.type_text = n.type_text.clone();
                }
                if decl.width_text.is_empty() && !n.width_text.is_empty() {
                    decl.width_text = n.width_text.clone();
                }
            }
            if n.direction.is_some() {
                if let Some(&existing) = module_symbols.get(&n.name) {
                    let range = n.name_range;
                    b.occs.push(Occ {
                        range,
                        target: OccTarget::Decl(existing),
                    });
                }
            }
            if let Some((is, ie)) = n.init_range {
                record_expr_refs_bytes(b, is, ie, &[], &module_symbols, &subprograms_map);
            }
            continue;
        }
        let idx = b.push_decl(NavDecl {
            kind: n.kind,
            name: n.name.clone(),
            name_range: n.name_range,
            full_range: n.full_range,
            module_offset: Some(module_offset),
            module_name: Some(module_name.clone()),
            scope_id: 0,
            direction: n.direction,
            type_text: n.type_text,
            width_text: n.width_text,
            detail: String::new(),
            doc_comment: n.doc,
            body_text: None,
            container: Some(module_name.clone()),
        });
        module_symbols.insert(n.name.clone(), idx);
        if let Some((is, ie)) = n.init_range {
            record_expr_refs_bytes(b, is, ie, &[], &module_symbols, &subprograms_map);
        }
    }

    // Record references inside header parameter defaults and port widths/types.
    {
        let skip_ranges: Vec<(usize, usize)> = b
            .decls
            .iter()
            .filter(|d| d.module_offset == Some(module_offset))
            .map(|d| d.name_range)
            .collect();
        record_header_refs(
            b,
            name_idx + 1,
            body_start_idx,
            &skip_ranges,
            &module_symbols,
            &subprograms_map,
        );
    }

    // Subprogram declarations.
    for sp in subprograms {
        let idx = b.push_decl(NavDecl {
            kind: sp.kind,
            name: sp.name.clone(),
            name_range: sp.name_range,
            full_range: sp.full_range,
            module_offset: Some(module_offset),
            module_name: Some(module_name.clone()),
            scope_id: 0,
            direction: None,
            type_text: String::new(),
            width_text: String::new(),
            detail: sp.detail,
            doc_comment: sp.doc,
            body_text: None,
            container: Some(module_name.clone()),
        });
        subprograms_map.insert(sp.name.clone(), idx);
        // Pass B will process function/task body using header info re-parsed.

        // Store args/body info to process after all declarations via a second loop below.
        // We keep a side table keyed by name range start.
        // (processed immediately in scan pass below)
        let _ = (sp.body_start_idx, sp.end_kw_idx, sp.args);
    }

    // Pass B: scan body for occurrences, local scopes, instances, connections.
    scan_module_body(
        b,
        body_start_idx,
        body_end_idx,
        module_offset,
        &module_name,
        &module_symbols,
        &subprograms_map,
    );
}

fn skip_procedural_item(b: &NavBuilder<'_>, start_idx: usize, end: usize) -> usize {
    let mut i = start_idx + 1;
    if i < end && b.t(i) == "@" {
        i += 1;
        if i < end && b.t(i) == "(" {
            if let Some(c) = b.find_close(i, end, "(", ")") {
                i = c + 1;
            }
        } else if i < end {
            i += 1;
        }
    }
    find_statement_end_idx(b, i, end)
}

fn find_statement_end_idx(b: &NavBuilder<'_>, start: usize, end: usize) -> usize {
    if start >= end {
        return end;
    }
    let t = b.t(start);
    if t == "begin" {
        let mut depth = 0i32;
        let mut i = start;
        while i < end {
            match b.t(i) {
                "begin" => depth += 1,
                "end" => {
                    depth -= 1;
                    if depth == 0 {
                        return i + 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        return end;
    }
    if t == "if" {
        let mut i = start + 1;
        if i < end && b.t(i) == "(" {
            i = b.find_close(i, end, "(", ")").map(|c| c + 1).unwrap_or(end);
        }
        i = find_statement_end_idx(b, i, end);
        if i < end && b.t(i) == "else" {
            return find_statement_end_idx(b, i + 1, end);
        }
        return i;
    }
    if t == "for" || t == "while" || t == "repeat" {
        let mut i = start + 1;
        if i < end && b.t(i) == "(" {
            i = b.find_close(i, end, "(", ")").map(|c| c + 1).unwrap_or(end);
        }
        return find_statement_end_idx(b, i, end);
    }
    let mut i = start;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut brace = 0i32;
    while i < end {
        match b.t(i) {
            "(" => paren += 1,
            ")" => paren = (paren - 1).max(0),
            "[" => bracket += 1,
            "]" => bracket = (bracket - 1).max(0),
            "{" => brace += 1,
            "}" => brace = (brace - 1).max(0),
            ";" if paren == 0 && bracket == 0 && brace == 0 => return i + 1,
            _ => {}
        }
        i += 1;
    }
    end
}

fn is_instantiation_at(b: &NavBuilder<'_>, pos: usize, end: usize) -> bool {
    if pos >= end || !is_ident_like(b.toks[pos], b.text) || is_type_word(b.t(pos)) {
        return false;
    }
    let mut j = pos + 1;
    if j < end && b.t(j) == "#" {
        j += 1;
        if j < end && b.t(j) == "(" {
            j = b.find_close(j, end, "(", ")").map(|c| c + 1).unwrap_or(end);
        } else if j < end {
            j += 1;
        }
    }
    if j >= end || !is_ident_like(b.toks[j], b.text) || is_type_word(b.t(j)) {
        return false;
    }
    j += 1;
    while j < end && b.t(j) == "[" {
        j = b.find_close(j, end, "[", "]").map(|c| c + 1).unwrap_or(end);
    }
    j < end && b.t(j) == "("
}

fn skip_instantiation(b: &NavBuilder<'_>, start: usize, end: usize) -> usize {
    let mut i = start;
    let mut found_open = None;
    while i < end {
        if b.t(i) == ";" {
            return i + 1;
        }
        if b.t(i) == "(" {
            if let Some(c) = b.find_close(i, end, "(", ")") {
                found_open = Some(c);
            }
            break;
        }
        i += 1;
    }
    if let Some(close) = found_open {
        let mut p = close + 1;
        while p < end && b.t(p) != ";" {
            if b.t(p) == "(" {
                if let Some(c) = b.find_close(p, end, "(", ")") {
                    p = c + 1;
                    continue;
                }
            }
            p += 1;
        }
        if p < end && b.t(p) == ";" {
            p += 1;
        }
        return p;
    }
    end
}

fn record_header_refs(
    b: &mut NavBuilder<'_>,
    start_idx: usize,
    end_idx: usize,
    skip_ranges: &[(usize, usize)],
    module_symbols: &HashMap<String, usize>,
    subprograms: &HashMap<String, usize>,
) {
    let end = end_idx.min(b.toks.len());
    let toks: Vec<NTok> = if start_idx < end {
        b.toks[start_idx..end].to_vec()
    } else {
        Vec::new()
    };
    for tok in toks {
        if skip_ranges
            .iter()
            .any(|&(s, e)| s == tok.start && e == tok.end)
        {
            continue;
        }
        record_token_occ(b, tok, &[], module_symbols, subprograms);
    }
}

fn record_bracket_refs(
    b: &mut NavBuilder<'_>,
    start_idx: usize,
    end_idx: usize,
    scopes: &[ScopeFrame],
    module_symbols: &HashMap<String, usize>,
    subprograms: &HashMap<String, usize>,
) {
    let end = end_idx.min(b.toks.len());
    let mut depth = 0i32;
    let mut k = start_idx;
    while k < end {
        let tok = b.toks[k];
        let t = tok.text(b.text);
        if t == "=" && depth == 0 {
            break;
        }
        if t == "[" {
            depth += 1;
            k += 1;
            continue;
        }
        if t == "]" {
            depth = (depth - 1).max(0);
            k += 1;
            continue;
        }
        if depth > 0 {
            record_token_occ(b, tok, scopes, module_symbols, subprograms);
        }
        k += 1;
    }
}

fn record_expr_refs_bytes(
    b: &mut NavBuilder<'_>,
    start_byte: usize,
    end_byte: usize,
    scopes: &[ScopeFrame],
    module_symbols: &HashMap<String, usize>,
    subprograms: &HashMap<String, usize>,
) {
    for t in b.toks.clone() {
        if t.start >= start_byte && t.end <= end_byte {
            record_token_occ(b, t, scopes, module_symbols, subprograms);
        }
    }
}

fn record_token_occ(
    b: &mut NavBuilder<'_>,
    tok: NTok,
    scopes: &[ScopeFrame],
    module_symbols: &HashMap<String, usize>,
    subprograms: &HashMap<String, usize>,
) {
    if !is_ident_like(tok, b.text) || is_type_word(tok.text(b.text)) {
        return;
    }
    let name = tok.text(b.text);
    let resolved = resolve_name(scopes, module_symbols, subprograms, name);
    if let Some(idx) = resolved {
        b.occs.push(Occ {
            range: (tok.start, tok.end),
            target: OccTarget::Decl(idx),
        });
    }
}

fn resolve_name(
    scopes: &[ScopeFrame],
    module_symbols: &HashMap<String, usize>,
    subprograms: &HashMap<String, usize>,
    name: &str,
) -> Option<usize> {
    for frame in scopes.iter().rev() {
        if let Some(&idx) = frame.symbols.get(name) {
            return Some(idx);
        }
    }
    if let Some(&idx) = module_symbols.get(name) {
        return Some(idx);
    }
    subprograms.get(name).copied()
}

#[derive(Debug, Clone)]
struct ScopeFrame {
    id: usize,
    symbols: HashMap<String, usize>,
    end_idx: usize,
}

fn scan_module_body(
    b: &mut NavBuilder<'_>,
    body_start_idx: usize,
    body_end_idx: usize,
    module_offset: usize,
    module_name: &str,
    module_symbols: &HashMap<String, usize>,
    subprograms: &HashMap<String, usize>,
) {
    let mut scopes: Vec<ScopeFrame> = Vec::new();
    let mut i = body_start_idx;
    while i < body_end_idx {
        while scopes.last().map(|s| i >= s.end_idx).unwrap_or(false) {
            scopes.pop();
        }
        if i >= body_end_idx {
            break;
        }
        let t = b.t(i);
        if b.toks[i].kind == TokenKind::DirectiveLine || b.toks[i].kind == TokenKind::MacroName {
            i += 1;
            continue;
        }
        if t == "endmodule" {
            break;
        }
        if t == "function" || t == "task" {
            if let Some((_name, _name_idx, _ns, _ne, _kind_flag, body_start, _detail, args)) =
                parse_function_header(b, i, body_end_idx)
            {
                let end_kw = if t == "task" { "endtask" } else { "endfunction" };
                let end_kw_idx = (i + 1..body_end_idx)
                    .find(|&k| b.t(k) == end_kw)
                    .unwrap_or(body_end_idx);
                let scope_id = b.next_scope_id;
                b.next_scope_id += 1;
                let scope_end = if end_kw_idx < body_end_idx {
                    b.toks[end_kw_idx].end
                } else {
                    b.toks[body_end_idx.saturating_sub(1)].end
                };
                b.scopes.push(NavScope {
                    id: scope_id,
                    parent: scopes.last().map(|s| s.id),
                    start: b.toks[i].start,
                    end: scope_end,
                });
                let mut frame = ScopeFrame {
                    id: scope_id,
                    symbols: HashMap::new(),
                    end_idx: end_kw_idx,
                };
                for arg in args {
                    let doc = None;
                    let full = line_range_for(b.text, arg.name_range.0, arg.name_range.1);
                    let idx = b.push_decl(NavDecl {
                        kind: DeclKind::Local,
                        name: arg.name.clone(),
                        name_range: arg.name_range,
                        full_range: full,
                        module_offset: Some(module_offset),
                        module_name: Some(module_name.to_string()),
                        scope_id,
                        direction: arg.direction,
                        type_text: arg.type_text,
                        width_text: arg.width_text,
                        detail: String::new(),
                        doc_comment: doc,
                        body_text: None,
                        container: Some(module_name.to_string()),
                    });
                    frame.symbols.insert(arg.name, idx);
                }
                scopes.push(frame);
                i = body_start;
                continue;
            }
        }
        if t == "begin" {
            let end_idx = find_statement_end_idx(b, i, body_end_idx)
                .saturating_sub(1)
                .max(i + 1);
            let scope_id = b.next_scope_id;
            b.next_scope_id += 1;
            let bounded_end = end_idx.min(body_end_idx);
            let scope_end = if bounded_end > 0 {
                b.toks[bounded_end.min(b.toks.len()) - 1].end
            } else {
                b.toks[i].end
            };
            b.scopes.push(NavScope {
                id: scope_id,
                parent: scopes.last().map(|s| s.id),
                start: b.toks[i].start,
                end: scope_end,
            });
            scopes.push(ScopeFrame {
                id: scope_id,
                symbols: HashMap::new(),
                end_idx: bounded_end,
            });
            i += 1;
            continue;
        }
        if t == "end" {
            if let Some(frame) = scopes.last() {
                if frame.end_idx <= i + 1 {
                    scopes.pop();
                }
            }
            i += 1;
            continue;
        }
        if t == "for" {
            let p = i + 1;
            if p < body_end_idx && b.t(p) == "(" {
                if let Some(close) = b.find_close(p, body_end_idx, "(", ")") {
                    let mut frame = ScopeFrame {
                        id: b.next_scope_id,
                        symbols: HashMap::new(),
                        end_idx: body_end_idx,
                    };
                    b.next_scope_id += 1;
                    // Init segment until first top-level ';'
                    let mut level = 0i32;
                    let init_start = p + 1;
                    let mut init_end = close;
                    let mut cond_start = None;
                    let mut cond_end = close;
                    let mut step_start = None;
                    let mut k = p + 1;
                    let mut semi_count = 0;
                    while k < close {
                        let tk = b.t(k);
                        match tk {
                            "(" | "[" | "{" => level += 1,
                            ")" | "]" | "}" => level = (level - 1).max(0),
                            ";" if level == 0 => {
                                if semi_count == 0 {
                                    init_end = k;
                                    cond_start = Some(k + 1);
                                } else if semi_count == 1 {
                                    cond_end = k;
                                    step_start = Some(k + 1);
                                }
                                semi_count += 1;
                            }
                            _ => {}
                        }
                        k += 1;
                    }
                    if init_start < init_end
                        && is_nav_decl_start(&b.toks, init_start, init_end, b.text)
                    {
                        let (dir, _, is_lp, ttype, width, names, _) =
                            parse_decl_segment(b, init_start, init_end, b.text);
                        for n in names {
                            let scope_id = frame.id;
                            let full = line_range_for(b.text, n.name_range.0, n.name_range.1);
                            let idx = b.push_decl(NavDecl {
                                kind: DeclKind::Local,
                                name: n.name.clone(),
                                name_range: n.name_range,
                                full_range: full,
                                module_offset: Some(module_offset),
                                module_name: Some(module_name.to_string()),
                                scope_id,
                                direction: dir,
                                type_text: ttype.clone(),
                                width_text: width.clone(),
                                detail: String::new(),
                                doc_comment: None,
                                body_text: None,
                                container: Some(module_name.to_string()),
                            });
                            frame.symbols.insert(n.name, idx);
                            let _ = is_lp;
                        }
                    } else if init_start < init_end {
                        // scan init refs later with frame active
                    }
                    let body_start = close + 1;
                    let body_end = find_statement_end_idx(b, body_start, body_end_idx);
                    frame.end_idx = body_end.max(close + 1);
                    let scope_end = if frame.end_idx > 0 {
                        b.toks[frame.end_idx.min(b.toks.len()) - 1].end
                    } else {
                        b.toks[i].end
                    };
                    b.scopes.push(NavScope {
                        id: frame.id,
                        parent: scopes.last().map(|s| s.id),
                        start: b.toks[i].start,
                        end: scope_end,
                    });
                    // Record refs in header segments with new scope active.
                    let mut temp_scopes = scopes.clone();
                    temp_scopes.push(ScopeFrame {
                        id: frame.id,
                        symbols: frame.symbols.clone(),
                        end_idx: frame.end_idx,
                    });
                    for (s, e) in [
                        (init_start, init_end),
                        (cond_start.unwrap_or(close), cond_end),
                        (step_start.unwrap_or(close), close),
                    ] {
                        if s < e {
                            let sb = b.toks[s].start;
                            let eb = b.toks[e - 1].end;
                            record_expr_refs_bytes(
                                b,
                                sb,
                                eb,
                                &temp_scopes,
                                module_symbols,
                                subprograms,
                            );
                        }
                    }
                    scopes.push(frame);
                    i = close + 1;
                    continue;
                }
            }
        }
        if is_instantiation_at(b, i, body_end_idx) {
            let site = InstanceSite {
                module_offset,
                module_name,
                scopes: &scopes,
                module_symbols,
                subprograms,
            };
            i = process_instance(b, i, body_end_idx, &site);
            continue;
        }
        if is_nav_decl_start(&b.toks, i, body_end_idx, b.text) {
            let (dir, is_param, is_lp, ttype, width, mut names, next) =
                parse_decl_segment(b, i, body_end_idx, b.text);
            let stmt_start = b.toks[i].start;
            let stmt_end = if next > i { b.toks[next - 1].end } else { b.toks[i].end };
            record_bracket_refs(
                b,
                i,
                if next > i { next } else { i + 1 },
                &scopes,
                module_symbols,
                subprograms,
            );
            if !scopes.is_empty() {
                let scope_id = scopes.last().unwrap().id;
                for n in names.drain(..) {
                    let full = line_range_for(b.text, n.name_range.0, n.name_range.1);
                    let idx = b.push_decl(NavDecl {
                        kind: if is_param {
                            if is_lp {
                                DeclKind::LocalParam
                            } else {
                                DeclKind::Parameter
                            }
                        } else {
                            DeclKind::Local
                        },
                        name: n.name.clone(),
                        name_range: n.name_range,
                        full_range: if stmt_start < stmt_end {
                            line_range_for(b.text, stmt_start, stmt_end)
                        } else {
                            full
                        },
                        module_offset: Some(module_offset),
                        module_name: Some(module_name.to_string()),
                        scope_id,
                        direction: dir,
                        type_text: ttype.clone(),
                        width_text: width.clone(),
                        detail: String::new(),
                        doc_comment: leading_doc_comment(b.text, stmt_start),
                        body_text: None,
                        container: Some(module_name.to_string()),
                    });
                    if let Some(frame) = scopes.last_mut() {
                        frame.symbols.insert(n.name.clone(), idx);
                    }
                    if let Some((is, ie)) = n.init_range {
                        let scopes_snapshot = scopes.clone();
                        record_expr_refs_bytes(
                            b,
                            is,
                            ie,
                            &scopes_snapshot,
                            module_symbols,
                            subprograms,
                        );
                    }
                }
            } else {
                // Module-scope declaration revisited: record body direction port occurrences and init refs.
                for n in names.drain(..) {
                    if dir.is_some() {
                        if let Some(&existing) = module_symbols.get(&n.name) {
                            b.occs.push(Occ {
                                range: n.name_range,
                                target: OccTarget::Decl(existing),
                            });
                        }
                    }
                    if let Some((is, ie)) = n.init_range {
                        record_expr_refs_bytes(b, is, ie, &[], module_symbols, subprograms);
                    }
                }
            }
            i = if next > i { next } else { i + 1 };
            continue;
        }
        if t == "assign" {
            let end = find_statement_end_idx(b, i, body_end_idx);
            let sb = b.toks[i].end;
            let eb = if end > i + 1 {
                b.toks[end - 1].start
            } else {
                b.toks[i].end
            };
            if sb < eb {
                record_expr_refs_bytes(b, sb, eb, &scopes, module_symbols, subprograms);
            }
            i = end;
            continue;
        }
        if t == "generate" || t == "endgenerate" || t == "else" || t == "endcase" || t == "end" {
            i += 1;
            continue;
        }
        if t == "case" || t == "casex" || t == "casez" || t == "if" || t == "while" || t == "repeat" {
            // Skip condition parens but scan identifiers inside; then continue body.
            let mut j = i + 1;
            if j < body_end_idx && b.t(j) == "(" {
                if let Some(close) = b.find_close(j, body_end_idx, "(", ")") {
                    let sb = b.toks[j].end;
                    let eb = if close > j { b.toks[close - 1].end } else { sb };
                    if sb < eb {
                        record_expr_refs_bytes(b, sb, eb, &scopes, module_symbols, subprograms);
                    }
                    j = close + 1;
                }
            }
            i = j;
            continue;
        }
        // Generic identifier occurrence.
        if is_ident_like(b.toks[i], b.text)
            && i > 0
            && b.t(i - 1) != "."
            && !is_type_word(t)
        {
            let tok = b.toks[i];
            record_token_occ(b, tok, &scopes, module_symbols, subprograms);
        }
        i += 1;
    }
}

struct InstanceSite<'a> {
    module_offset: usize,
    module_name: &'a str,
    scopes: &'a [ScopeFrame],
    module_symbols: &'a HashMap<String, usize>,
    subprograms: &'a HashMap<String, usize>,
}

fn process_instance(
    b: &mut NavBuilder<'_>,
    start_idx: usize,
    end_idx: usize,
    site: &InstanceSite<'_>,
) -> usize {
    let type_name = b.t(start_idx).to_string();
    let type_tok = b.toks[start_idx];
    b.occs.push(Occ {
        range: (type_tok.start, type_tok.end),
        target: OccTarget::Module {
            name: type_name.clone(),
        },
    });
    // Find first instance name token and connection open paren.
    let mut j = start_idx + 1;
    if j < end_idx && b.t(j) == "#" {
        j += 1;
        if j < end_idx && b.t(j) == "(" {
            j = b.find_close(j, end_idx, "(", ")").map(|c| c + 1).unwrap_or(end_idx);
        } else if j < end_idx {
            j += 1;
        }
    }
    if j >= end_idx || !is_ident_like(b.toks[j], b.text) {
        return skip_instantiation(b, start_idx, end_idx);
    }
    let mut p = match process_instance_one(
        b,
        &type_name,
        b.toks[start_idx].start,
        j,
        end_idx,
        site,
    ) {
        Some(next) => next,
        None => return skip_instantiation(b, start_idx, end_idx),
    };

    // Comma-separated multiple instances of the same module type. Each extra
    // instance contributes its own Instance declaration and port connections
    // (and therefore participates in navigation/references/rename).
    loop {
        while p < end_idx && b.t(p) != ";" && b.t(p) != "," {
            p += 1;
        }
        if p >= end_idx {
            break;
        }
        if b.t(p) == ";" {
            p += 1;
            break;
        }
        p += 1; // consume comma
        if p >= end_idx || !is_ident_like(b.toks[p], b.text) {
            break;
        }
        let next_inst = p;
        let mut next_open = next_inst + 1;
        while next_open < end_idx && b.t(next_open) == "[" {
            next_open = b
                .find_close(next_open, end_idx, "[", "]")
                .map(|c| c + 1)
                .unwrap_or(end_idx);
        }
        if next_open >= end_idx || b.t(next_open) != "(" {
            break;
        }
        match process_instance_one(
            b,
            &type_name,
            b.toks[next_inst].start,
            next_inst,
            end_idx,
            site,
        ) {
            Some(next) => p = next,
            None => break,
        }
    }
    p
}

fn process_instance_one(
    b: &mut NavBuilder<'_>,
    type_name: &str,
    inst_start_byte: usize,
    inst_idx: usize,
    end_idx: usize,
    site: &InstanceSite<'_>,
) -> Option<usize> {
    let host_module_offset = site.module_offset;
    let host_module_name = site.module_name;
    let scopes = site.scopes;
    let module_symbols = site.module_symbols;
    let subprograms = site.subprograms;
    let mut open_idx = inst_idx + 1;
    while open_idx < end_idx && b.t(open_idx) == "[" {
        open_idx = b
            .find_close(open_idx, end_idx, "[", "]")
            .map(|c| c + 1)
            .unwrap_or(end_idx);
    }
    if open_idx >= end_idx || b.t(open_idx) != "(" {
        return None;
    }
    let close = b
        .find_close(open_idx, end_idx, "(", ")")
        .unwrap_or(end_idx);
    // Instance declaration symbol.
    let inst_range = (b.toks[inst_idx].start, b.toks[inst_idx].end);
    let mut stmt_end = close + 1;
    while stmt_end < end_idx && b.t(stmt_end) != ";" {
        if b.t(stmt_end) == "(" {
            if let Some(c) = b.find_close(stmt_end, end_idx, "(", ")") {
                stmt_end = c + 1;
                continue;
            }
        }
        stmt_end += 1;
    }
    let full_end_byte = if stmt_end < end_idx && b.t(stmt_end) == ";" {
        b.toks[stmt_end].end
    } else if close < b.toks.len() {
        b.toks[close].end
    } else {
        b.text.len()
    };
    b.push_decl(NavDecl {
        kind: DeclKind::Instance,
        name: b.t(inst_idx).to_string(),
        name_range: inst_range,
        full_range: (inst_start_byte, full_end_byte),
        module_offset: Some(host_module_offset),
        module_name: Some(host_module_name.to_string()),
        scope_id: 0,
        direction: None,
        type_text: type_name.to_string(),
        width_text: String::new(),
        detail: type_name.to_string(),
        doc_comment: leading_doc_comment(b.text, inst_start_byte),
        body_text: None,
        container: Some(host_module_name.to_string()),
    });
    if open_idx + 1 >= close {
        return Some(close + 1);
    }
    let first_inner = open_idx + 1;
    let named_mode = b.t(first_inner) == ".";
    if named_mode {
        for (s, e, _, _) in split_segments(b, first_inner, close) {
            if s >= e || b.t(s) != "." {
                continue;
            }
            if s + 1 < e && b.t(s + 1) == "*" {
                continue;
            }
            if s + 1 < e && is_ident_like(b.toks[s + 1], b.text) {
                let port_idx = s + 1;
                let port_tok = b.toks[port_idx];
                let port_name = b.t(port_idx).to_string();
                if port_idx + 1 < e && b.t(port_idx + 1) == "(" {
                    if let Some(pclose) = b.find_close(port_idx + 1, e, "(", ")") {
                        if port_idx + 2 >= pclose {
                            // explicit empty .p()
                            b.occs.push(Occ {
                                range: (port_tok.start, port_tok.end),
                                target: OccTarget::PortConn {
                                    host_module_offset,
                                    submodule_name: type_name.to_string(),
                                    port_name,
                                    implicit: false,
                                },
                            });
                        } else {
                            let sb = b.toks[port_idx + 2].start;
                            let eb = b.toks[pclose - 1].end;
                            b.occs.push(Occ {
                                range: (port_tok.start, port_tok.end),
                                target: OccTarget::PortConn {
                                    host_module_offset,
                                    submodule_name: type_name.to_string(),
                                    port_name: port_name.clone(),
                                    implicit: false,
                                },
                            });
                            record_expr_refs_bytes(b, sb, eb, scopes, module_symbols, subprograms);
                        }
                    }
                } else {
                    // implicit .p
                    b.occs.push(Occ {
                        range: (port_tok.start, port_tok.end),
                        target: OccTarget::PortConn {
                            host_module_offset,
                            submodule_name: type_name.to_string(),
                            port_name,
                            implicit: true,
                        },
                    });
                }
            }
        }
    } else {
        for (s, e, _, _) in split_segments(b, first_inner, close) {
            if s < e {
                let sb = b.toks[s].start;
                let eb = b.toks[e - 1].end;
                record_expr_refs_bytes(b, sb, eb, scopes, module_symbols, subprograms);
            }
        }
    }
    Some(close + 1)
}

// ---------------------------------------------------------------------------
// Queries: document/workspace symbols, hover, definition, references
// ---------------------------------------------------------------------------

fn range_of(doc: &NavDoc, range: (usize, usize)) -> Range {
    Range::new(
        doc.line_index.byte_to_position(&doc.text, range.0.min(doc.text.len())),
        doc.line_index.byte_to_position(&doc.text, range.1.min(doc.text.len())),
    )
}

fn loc_of(doc: &NavDoc, range: (usize, usize)) -> Location {
    Location {
        uri: key_to_uri(&doc.key),
        range: range_of(doc, range),
    }
}

fn symbol_kind(kind: DeclKind) -> SymbolKind {
    match kind {
        DeclKind::Module => SymbolKind::MODULE,
        DeclKind::Port => SymbolKind::FIELD,
        DeclKind::Parameter | DeclKind::LocalParam => SymbolKind::CONSTANT,
        DeclKind::Signal => SymbolKind::VARIABLE,
        DeclKind::Local => SymbolKind::VARIABLE,
        DeclKind::Function => SymbolKind::FUNCTION,
        DeclKind::Task => SymbolKind::FUNCTION,
        DeclKind::Instance => SymbolKind::OBJECT,
        DeclKind::Define => SymbolKind::CONSTANT,
    }
}

fn escape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '`' => out.push_str("\\`"),
            '*' => out.push_str("\\*"),
            '_' => out.push_str("\\_"),
            '[' => out.push_str("\\["),
            ']' => out.push_str("\\]"),
            '|' => out.push_str("\\|"),
            '#' => out.push_str("\\#"),
            '\\' => out.push_str("\\\\"),
            _ => out.push(ch),
        }
    }
    out
}

fn code_fence(body: &str) -> String {
    let mut max_run = 0usize;
    let mut cur = 0usize;
    for ch in body.chars() {
        if ch == '`' {
            cur += 1;
            max_run = max_run.max(cur);
        } else {
            cur = 0;
        }
    }
    "`".repeat(max_run.max(2) + 1)
}

fn decl_hover_markdown(decl: &NavDecl) -> String {
    let mut md = String::new();
    let kind_label = match decl.kind {
        DeclKind::Module => "module",
        DeclKind::Port => "port",
        DeclKind::Parameter => "parameter",
        DeclKind::LocalParam => "localparam",
        DeclKind::Signal => "signal",
        DeclKind::Local => "local",
        DeclKind::Function => "function",
        DeclKind::Task => "task",
        DeclKind::Instance => "instance",
        DeclKind::Define => "define",
    };
    md.push_str(&format!("**{}** `{}`", kind_label, decl.name));
    if let Some(module) = &decl.module_name {
        md.push_str(&format!(" · module `{}`", module));
    }
    md.push('\n');
    if matches!(
        decl.kind,
        DeclKind::Module | DeclKind::Function | DeclKind::Task
    ) {
        md.push_str(&format!("```verilog\n{}\n```\n", decl.detail));
    } else if decl.kind == DeclKind::Define {
        let body = decl.body_text.as_deref().unwrap_or(&decl.detail);
        let fence = code_fence(body);
        md.push_str(&format!("```verilog\n`define {} {}\n```\n", decl.name, body));
        let _ = fence;
    } else {
        if let Some(dir) = decl.direction {
            md.push_str(&format!("- Direction: `{}`\n", dir.word()));
        }
        if !decl.type_text.is_empty() {
            md.push_str(&format!("- Type: `{}`\n", decl.type_text));
        }
        if !decl.width_text.is_empty() {
            md.push_str(&format!("- Width: `{}`\n", decl.width_text));
        }
        if let Some(module) = &decl.module_name {
            md.push_str(&format!("- Module: `{}`\n", module));
        }
    }
    if let Some(doc) = &decl.doc_comment {
        if !doc.is_empty() {
            md.push('\n');
            md.push_str(&escape_markdown(doc));
            md.push('\n');
        }
    }
    md
}

fn macro_hover_markdown(name: &str, decl: &NavDecl) -> String {
    let body = decl.body_text.as_deref().unwrap_or("");
    let mut fence = String::from("```");
    let mut run = 0usize;
    let mut max_run = 0usize;
    for ch in body.chars() {
        if ch == '`' {
            run += 1;
            max_run = max_run.max(run);
        } else {
            run = 0;
        }
    }
    let _ = &mut fence;
    let fence = "`".repeat(max_run.max(2) + 1);
    let mut md = format!("**macro** `{}`\n\n{fence}verilog\n`define {} {}\n{fence}\n", name, name, body);
    if let Some(doc) = &decl.doc_comment {
        if !doc.is_empty() {
            md.push('\n');
            md.push_str(&escape_markdown(doc));
            md.push('\n');
        }
    }
    md
}

fn module_decls<'a>(ws: &'a NavWorkspace, name: &str) -> Vec<(&'a NavDoc, &'a NavDecl)> {
    let mut out = Vec::new();
    for doc in &ws.docs {
        for decl in &doc.decls {
            if decl.kind == DeclKind::Module && decl.name == name {
                out.push((doc, decl));
            }
        }
    }
    out
}

fn port_decl_for<'a>(
    doc: &'a NavDoc,
    module_decl: &NavDecl,
    port_name: &str,
) -> Option<&'a NavDecl> {
    let offset = module_decl.module_offset.unwrap_or(0);
    doc.decls.iter().find(|d| {
        d.kind == DeclKind::Port
            && d.module_offset == Some(offset)
            && d.name == port_name
    })
}

fn host_signal_decl(doc: &NavDoc, module_offset: usize, name: &str) -> Option<usize> {
    doc.decls
        .iter()
        .enumerate()
        .find(|(_, d)| {
            d.module_offset == Some(module_offset)
                && d.scope_id == 0
                && d.name == name
                && matches!(
                    d.kind,
                    DeclKind::Signal | DeclKind::Port | DeclKind::Parameter | DeclKind::LocalParam
                )
        })
        .map(|(i, _)| i)
}

#[derive(Debug, Clone)]
pub(crate) enum QueryTarget {
    Decl {
        file_key: String,
        decl_idx: usize,
    },
    Module {
        name: String,
    },
    Macro {
        name: String,
    },
    Port {
        file_key: String,
        module_name: String,
        port_name: String,
        origin_module_offset: Option<usize>,
    },
    PortConn {
        file_key: String,
        host_module_offset: usize,
        submodule_name: String,
        port_name: String,
    },
    Include {
        file_key: String,
        raw_path: String,
    },
}

pub(crate) fn resolve_target_at(ws: &NavWorkspace, doc: &NavDoc, offset: usize) -> Option<(QueryTarget, (usize, usize))> {
    // Include path strings take precedence (inside DirectiveLine tokens).
    for inc in &doc.includes {
        let (s, e) = inc.path_range;
        if offset >= s && offset < e {
            return Some((
                QueryTarget::Include {
                    file_key: doc.key.clone(),
                    raw_path: inc.raw_path.clone(),
                },
                inc.path_range,
            ));
        }
    }
    // Declarations.
    for (idx, decl) in doc.decls.iter().enumerate() {
        let (s, e) = decl.name_range;
        if offset >= s && offset < e {
            let target = match decl.kind {
                DeclKind::Module => QueryTarget::Module {
                    name: decl.name.clone(),
                },
                DeclKind::Port => QueryTarget::Port {
                    file_key: doc.key.clone(),
                    module_name: decl.module_name.clone().unwrap_or_default(),
                    port_name: decl.name.clone(),
                    origin_module_offset: decl.module_offset,
                },
                DeclKind::Define => QueryTarget::Macro {
                    name: decl.name.clone(),
                },
                _ => QueryTarget::Decl {
                    file_key: doc.key.clone(),
                    decl_idx: idx,
                },
            };
            return Some((target, decl.name_range));
        }
    }
    // Occurrences.
    for occ in &doc.occs {
        let (s, e) = occ.range;
        if offset >= s && offset < e {
            let target = match &occ.target {
                OccTarget::Decl(idx) => {
                    let decl = doc.decls.get(*idx)?;
                    match decl.kind {
                        DeclKind::Port => QueryTarget::Port {
                            file_key: doc.key.clone(),
                            module_name: decl.module_name.clone().unwrap_or_default(),
                            port_name: decl.name.clone(),
                            origin_module_offset: decl.module_offset,
                        },
                        DeclKind::Module => QueryTarget::Module {
                            name: decl.name.clone(),
                        },
                        DeclKind::Define => QueryTarget::Macro {
                            name: decl.name.clone(),
                        },
                        _ => QueryTarget::Decl {
                            file_key: doc.key.clone(),
                            decl_idx: *idx,
                        },
                    }
                }
                OccTarget::Module { name } => QueryTarget::Module { name: name.clone() },
                OccTarget::Macro { name } => QueryTarget::Macro { name: name.clone() },
                OccTarget::PortConn {
                    host_module_offset,
                    submodule_name,
                    port_name,
                    implicit: _,
                } => QueryTarget::PortConn {
                    file_key: doc.key.clone(),
                    host_module_offset: *host_module_offset,
                    submodule_name: submodule_name.clone(),
                    port_name: port_name.clone(),
                },
            };
            return Some((target, occ.range));
        }
    }
    // `define name tokens (declarations already handled); macro use range includes backtick.
    let _ = ws;
    None
}

fn port_decl_locations(ws: &NavWorkspace, module_name: &str, port_name: &str) -> Vec<Location> {
    let mut out = Vec::new();
    for (doc, mdecl) in module_decls(ws, module_name) {
        if let Some(p) = port_decl_for(doc, mdecl, port_name) {
            out.push(loc_of(doc, p.name_range));
        }
    }
    out
}

fn port_hover(
    ws: &NavWorkspace,
    target: &QueryTarget,
    fallback_host: Option<(String, usize)>,
) -> Option<String> {
    let (module_name, port_name) = match target {
        QueryTarget::Port {
            module_name,
            port_name,
            ..
        } => (module_name.as_str(), port_name.as_str()),
        QueryTarget::PortConn {
            submodule_name,
            port_name,
            ..
        } => (submodule_name.as_str(), port_name.as_str()),
        _ => return None,
    };
    let mods = module_decls(ws, module_name);
    if mods.len() == 1 {
        let (doc, mdecl) = mods[0];
        if let Some(p) = port_decl_for(doc, mdecl, port_name) {
            return Some(decl_hover_markdown(p));
        }
    } else if mods.len() > 1 {
        let mut md = format!("**port** `{module_name}.{port_name}` — ambiguous module candidates:\n");
        for (doc, mdecl) in &mods {
            let port_info = match port_decl_for(doc, mdecl, port_name) {
                Some(p) => {
                    let mut sig = String::new();
                    if let Some(d) = p.direction {
                        sig.push_str(d.word());
                        sig.push(' ');
                    }
                    if !p.type_text.is_empty() {
                        sig.push_str(&p.type_text);
                        sig.push(' ');
                    }
                    if !p.width_text.is_empty() {
                        sig.push_str(&p.width_text);
                        sig.push(' ');
                    }
                    sig.push_str(port_name);
                    sig
                }
                None => "(no such port)".to_string(),
            };
            md.push_str(&format!("- `{}` in `{}`: `{}`\n", mdecl.name, doc.key, port_info));
        }
        return Some(md);
    }
    // Unknown module: fallback to host signal for named connection.
    if let Some((file_key, host_off)) = fallback_host {
        if let Some(doc) = ws.doc(&file_key) {
            if let Some(idx) = host_signal_decl(doc, host_off, port_name) {
                return Some(decl_hover_markdown(&doc.decls[idx]));
            }
        }
    }
    None
}

fn port_references(
    ws: &NavWorkspace,
    target: &QueryTarget,
    include_declaration: bool,
) -> Vec<Location> {
    let (module_name, port_name, origin): (&str, &str, Option<(&str, usize)>) = match target {
        QueryTarget::Port {
            file_key,
            module_name,
            port_name,
            origin_module_offset,
        } => (
            module_name.as_str(),
            port_name.as_str(),
            origin_module_offset.map(|off| (file_key.as_str(), off)),
        ),
        QueryTarget::PortConn {
            submodule_name,
            port_name,
            ..
        } => (submodule_name.as_str(), port_name.as_str(), None),
        _ => return Vec::new(),
    };
    let mods = module_decls(ws, module_name);
    let ambiguous = mods.len() > 1;
    let mut locs: Vec<Location> = Vec::new();
    let from_connection_entry = origin.is_none();

    // Port declarations across matching module definitions.
    let mut port_decl_map: Vec<(&NavDoc, usize)> = Vec::new();
    for (doc, mdecl) in &mods {
        if let Some((idx, p)) = doc
            .decls
            .iter()
            .enumerate()
            .find(|(_, d)| {
                d.kind == DeclKind::Port
                    && d.module_offset == mdecl.module_offset
                    && d.name == port_name
            })
        {
            port_decl_map.push((doc, idx));
            let declaration_allowed = !ambiguous
                || origin.is_none()
                || origin.map(|o| o.0) == Some(doc.key.as_str());
            if include_declaration && declaration_allowed {
                locs.push(loc_of(doc, p.name_range));
            }
        }
    }

    let include_internal = if ambiguous && from_connection_entry {
        // `.P` entry with ambiguous M: declarations + named references only.
        false
    } else if ambiguous {
        // Internal entry with duplicate M: limit internal refs to origin file.
        true
    } else {
        true
    };
    if include_internal {
        for (doc, port_idx) in &port_decl_map {
            if ambiguous && origin.map(|o| o.0) != Some(doc.key.as_str()) {
                continue;
            }
            for occ in &doc.occs {
                if let OccTarget::Decl(idx) = occ.target {
                    if idx == *port_idx {
                        locs.push(loc_of(doc, occ.range));
                    }
                }
            }
        }
    }

    // Named / implicit `.P` connections across all workspace modules M.
    for doc in &ws.docs {
        for occ in &doc.occs {
            if let OccTarget::PortConn {
                submodule_name,
                port_name: p,
                implicit,
                host_module_offset,
            } = &occ.target
            {
                if submodule_name == module_name && p == port_name {
                    locs.push(loc_of(doc, occ.range));
                    let _ = implicit;
                    let _ = host_module_offset;
                }
            }
        }
        // Implicit `.P` used as a host-signal reference for this module's port.
        if let Some((ofile, off)) = origin {
            if doc.key == ofile {
                for occ in &doc.occs {
                    if let OccTarget::PortConn {
                        host_module_offset,
                        port_name: p,
                        implicit: true,
                        ..
                    } = &occ.target
                    {
                        if *host_module_offset == off && p == port_name {
                            locs.push(loc_of(doc, occ.range));
                        }
                    }
                }
            }
        }
    }
    crate::workspace::sort_dedup_locations(&mut locs);
    locs
}

pub fn document_symbols(ws: &NavWorkspace, file_key: &str) -> Vec<DocumentSymbol> {
    let Some(doc) = ws.doc(file_key) else {
        return Vec::new();
    };
    let mut top: Vec<DocumentSymbol> = Vec::new();
    let mut top_decl_indices: Vec<usize> = Vec::new();
    for (idx, decl) in doc.decls.iter().enumerate() {
        if decl.kind == DeclKind::Module || decl.kind == DeclKind::Define {
            top_decl_indices.push(idx);
        }
    }
    top_decl_indices.sort_by_key(|&idx| (doc.decls[idx].name_range.0, doc.decls[idx].name.clone()));
    for idx in top_decl_indices {
        let decl = &doc.decls[idx];
        let children = if decl.kind == DeclKind::Module {
            let off = decl.module_offset.unwrap_or(0);
            let mut child_indices: Vec<usize> = doc
                .decls
                .iter()
                .enumerate()
                .filter(|(i, d)| {
                    *i != idx
                        && d.module_offset == Some(off)
                        && d.scope_id == 0
                        && matches!(
                            d.kind,
                            DeclKind::Port
                                | DeclKind::Parameter
                                | DeclKind::LocalParam
                                | DeclKind::Signal
                                | DeclKind::Function
                                | DeclKind::Task
                                | DeclKind::Instance
                        )
                })
                .map(|(i, _)| i)
                .collect();
            child_indices.sort_by_key(|&i| (doc.decls[i].name_range.0, doc.decls[i].name.clone()));
            Some(
                child_indices
                    .into_iter()
                    .map(|ci| make_document_symbol(doc, &doc.decls[ci], None))
                    .collect(),
            )
        } else {
            None
        };
        top.push(make_document_symbol(doc, decl, children));
    }
    top
}

#[allow(deprecated)]
fn make_document_symbol(
    doc: &NavDoc,
    decl: &NavDecl,
    children: Option<Vec<DocumentSymbol>>,
) -> DocumentSymbol {
    let range = range_of(doc, decl.full_range);
    let mut sel = range_of(doc, decl.name_range);
    if !range_contains(range, sel) {
        sel = range;
    }
    DocumentSymbol {
        name: decl.name.clone(),
        detail: if decl.detail.is_empty() {
            None
        } else {
            Some(decl.detail.clone())
        },
        kind: symbol_kind(decl.kind),
        tags: None,
        deprecated: None,
        range,
        selection_range: sel,
        children,
    }
}

fn range_contains(outer: Range, inner: Range) -> bool {
    let pos_ge = |a: Position, b: Position| (a.line, a.character) >= (b.line, b.character);
    pos_ge(inner.start, outer.start) && pos_ge(outer.end, inner.end)
}

pub fn workspace_symbols(ws: &NavWorkspace, query: &str) -> Vec<WorkspaceSymbol> {
    let q = query.to_lowercase();
    let mut items: Vec<(String, u32, u32, String, WorkspaceSymbol)> = Vec::new();
    for doc in &ws.docs {
        let uri = key_to_uri(&doc.key);
        for decl in &doc.decls {
            if !matches!(
                decl.kind,
                DeclKind::Module
                    | DeclKind::Function
                    | DeclKind::Task
                    | DeclKind::Parameter
                    | DeclKind::LocalParam
                    | DeclKind::Define
                    | DeclKind::Port
            ) {
                continue;
            }
            if !q.is_empty() && !decl.name.to_lowercase().contains(&q) {
                continue;
            }
            let range = range_of(doc, decl.name_range);
            let symbol = WorkspaceSymbol {
                name: decl.name.clone(),
                kind: symbol_kind(decl.kind),
                tags: None,
                container_name: decl.container.clone(),
                location: lsp_types::OneOf::Left(Location { uri: uri.clone(), range }),
                data: None,
            };
            items.push((
                doc.key.clone(),
                range.start.line,
                range.start.character,
                decl.name.to_lowercase(),
                symbol,
            ));
        }
    }
    items.sort_by(|a, b| {
        (a.0.as_str(), a.1, a.2, a.3.as_str())
            .cmp(&(b.0.as_str(), b.1, b.2, b.3.as_str()))
            .then_with(|| a.4.name.cmp(&b.4.name))
    });
    items.truncate(200);
    items.into_iter().map(|(_, _, _, _, s)| s).collect()
}

fn make_hover(value: String, range: Range) -> Hover {
    Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value,
        }),
        range: Some(range),
    }
}

pub fn hover(ws: &NavWorkspace, file_key: &str, offset: usize) -> Option<Hover> {
    let doc = ws.doc(file_key)?;
    let (target, range_bytes) = resolve_target_at(ws, doc, offset)?;
    let range = range_of(doc, range_bytes);
    match target {
        QueryTarget::Include { .. } => None,
        QueryTarget::Module { name } => {
            let mods = module_decls(ws, &name);
            if mods.is_empty() {
                return None;
            }
            let mut md = String::new();
            if mods.len() == 1 {
                md = decl_hover_markdown(mods[0].1);
            } else {
                md.push_str(&format!("**module** `{}` (ambiguous candidates)\n", name));
                for (doc, mdecl) in &mods {
                    md.push_str(&format!("- `{}` in `{}`\n", mdecl.detail, doc.key));
                }
            }
            Some(make_hover(md, range))
        }
        QueryTarget::Macro { name } => {
            let mut defs = Vec::new();
            for doc in &ws.docs {
                for decl in &doc.decls {
                    if decl.kind == DeclKind::Define && decl.name == name {
                        defs.push(decl);
                    }
                }
            }
            let first = defs.first()?;
            Some(make_hover(macro_hover_markdown(&name, first), range))
        }
        QueryTarget::Port { .. } | QueryTarget::PortConn { .. } => {
            let fallback = match &target {
                QueryTarget::PortConn {
                    file_key,
                    host_module_offset,
                    ..
                } => Some((file_key.clone(), *host_module_offset)),
                _ => None,
            };
            let md = port_hover(ws, &target, fallback)?;
            Some(make_hover(md, range))
        }
        QueryTarget::Decl { file_key, decl_idx } => {
            let d = ws.doc(&file_key)?;
            let decl = d.decls.get(decl_idx)?;
            Some(make_hover(decl_hover_markdown(decl), range))
        }
    }
}

pub fn definition(ws: &NavWorkspace, file_key: &str, offset: usize) -> Vec<Location> {
    let Some(doc) = ws.doc(file_key) else {
        return Vec::new();
    };
    let Some((target, _)) = resolve_target_at(ws, doc, offset) else {
        return Vec::new();
    };
    let mut locs: Vec<Location> = Vec::new();
    match target {
        QueryTarget::Module { name } => {
            for (doc, decl) in module_decls(ws, &name) {
                locs.push(loc_of(doc, decl.name_range));
            }
        }
        QueryTarget::Macro { name } => {
            for doc in &ws.docs {
                for decl in &doc.decls {
                    if decl.kind == DeclKind::Define && decl.name == name {
                        locs.push(loc_of(doc, decl.name_range));
                    }
                }
            }
        }
        QueryTarget::Include { file_key, raw_path } => {
            if let Some(target_key) = ws.resolve_include(&file_key, &raw_path) {
                let uri = key_to_uri(&target_key);
                let zero = Range::new(Position::new(0, 0), Position::new(0, 0));
                locs.push(Location { uri, range: zero });
            }
        }
        QueryTarget::Port { .. } => {
            let (m, p) = match &target {
                QueryTarget::Port {
                    module_name,
                    port_name,
                    ..
                } => (module_name.as_str(), port_name.as_str()),
                _ => unreachable!(),
            };
            locs.extend(port_decl_locations(ws, m, p));
        }
        QueryTarget::PortConn {
            file_key,
            host_module_offset,
            submodule_name,
            port_name,
        } => {
            locs.extend(port_decl_locations(ws, &submodule_name, &port_name));
            if locs.is_empty() {
                if let Some(hdoc) = ws.doc(&file_key) {
                    if let Some(idx) = host_signal_decl(hdoc, host_module_offset, &port_name) {
                        locs.push(loc_of(hdoc, hdoc.decls[idx].name_range));
                    }
                }
            }
        }
        QueryTarget::Decl { file_key, decl_idx } => {
            if let Some(d) = ws.doc(&file_key) {
                if let Some(decl) = d.decls.get(decl_idx) {
                    match decl.kind {
                        DeclKind::Module => {
                            for (mdoc, mdecl) in module_decls(ws, &decl.name) {
                                locs.push(loc_of(mdoc, mdecl.name_range));
                            }
                        }
                        DeclKind::Define => {
                            for xdoc in &ws.docs {
                                for xdecl in &xdoc.decls {
                                    if xdecl.kind == DeclKind::Define && xdecl.name == decl.name {
                                        locs.push(loc_of(xdoc, xdecl.name_range));
                                    }
                                }
                            }
                        }
                        _ => locs.push(loc_of(d, decl.name_range)),
                    }
                }
            }
        }
    }
    crate::workspace::sort_dedup_locations(&mut locs);
    locs
}

pub fn references(
    ws: &NavWorkspace,
    file_key: &str,
    offset: usize,
    include_declaration: bool,
) -> Vec<Location> {
    let Some(doc) = ws.doc(file_key) else {
        return Vec::new();
    };
    let Some((target, _)) = resolve_target_at(ws, doc, offset) else {
        return Vec::new();
    };
    let mut locs: Vec<Location> = Vec::new();
    match &target {
        QueryTarget::Module { name } => {
            if include_declaration {
                for (mdoc, mdecl) in module_decls(ws, name) {
                    locs.push(loc_of(mdoc, mdecl.name_range));
                }
            }
            for d in &ws.docs {
                for occ in &d.occs {
                    if let OccTarget::Module { name: n } = &occ.target {
                        if n == name {
                            locs.push(loc_of(d, occ.range));
                        }
                    }
                }
            }
        }
        QueryTarget::Macro { name } => {
            if include_declaration {
                for d in &ws.docs {
                    for decl in &d.decls {
                        if decl.kind == DeclKind::Define && decl.name == *name {
                            locs.push(loc_of(d, decl.name_range));
                        }
                    }
                }
            }
            for d in &ws.docs {
                for occ in &d.occs {
                    if let OccTarget::Macro { name: n } = &occ.target {
                        if n == name {
                            locs.push(loc_of(d, occ.range));
                        }
                    }
                }
            }
        }
        QueryTarget::Port { .. } | QueryTarget::PortConn { .. } => {
            locs = port_references(ws, &target, include_declaration);
        }
        QueryTarget::Include { .. } => {}
        QueryTarget::Decl { file_key: dkey, decl_idx } => {
            let Some(d) = ws.doc(dkey) else {
                return Vec::new();
            };
            let Some(decl) = d.decls.get(*decl_idx) else {
                return Vec::new();
            };
            if decl.kind == DeclKind::Module {
                return references(ws, dkey, decl.name_range.0, include_declaration);
            }
            if decl.kind == DeclKind::Define {
                return references(ws, dkey, decl.name_range.0, include_declaration);
            }
            if decl.kind == DeclKind::Port {
                let q = QueryTarget::Port {
                    file_key: d.key.clone(),
                    module_name: decl.module_name.clone().unwrap_or_default(),
                    port_name: decl.name.clone(),
                    origin_module_offset: decl.module_offset,
                };
                return port_references(ws, &q, include_declaration);
            }
            if include_declaration {
                locs.push(loc_of(d, decl.name_range));
            }
            // Occurrences in local/signal/param/function/task: same-document
            // (subprograms are module-scoped).
            for occ in &d.occs {
                if let OccTarget::Decl(idx) = occ.target {
                    if idx == *decl_idx {
                        locs.push(loc_of(d, occ.range));
                    }
                }
            }
            // Implicit `.P` host signal uses on module-scope signals/ports.
            if decl.scope_id == 0 {
                if let Some(off) = decl.module_offset {
                    for occ in &d.occs {
                        if let OccTarget::PortConn {
                            host_module_offset,
                            port_name,
                            implicit: true,
                            ..
                        } = &occ.target
                        {
                            if *host_module_offset == off && port_name == &decl.name {
                                locs.push(loc_of(d, occ.range));
                            }
                        }
                    }
                }
            }
        }
    }
    crate::workspace::sort_dedup_locations(&mut locs);
    locs
}
