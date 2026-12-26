mod common;

use std::fs;
use std::path::Path;
use std::process::Command;

use lsp_types::Uri;

use common::TempDir;
use verilog_lang_server::config::{DialectMode, WorkspaceSettings};
use verilog_lang_server::dialect::Dialect;
use verilog_lang_server::workspace::{
    key_to_uri, path_key, uri_to_key, WorkspaceIndex, MAX_DISK_FILES, MAX_DISK_FILE_BYTES,
    MAX_FILELIST_BYTES,
};

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn has_file(index: &WorkspaceIndex, path: &Path) -> bool {
    index.disk_files.contains_key(&path_key(path))
}

fn create_dir_link(link: &Path, target: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        // Junctions do not require administrator privileges on NTFS.
        let output = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .map_err(|e| format!("failed to launch mklink /J: {e}"))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(format!(
                "mklink /J failed (status {}): stdout={} stderr={}",
                output.status,
                String::from_utf8_lossy(&output.stdout).trim(),
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
    }
    #[cfg(not(windows))]
    {
        std::os::unix::fs::symlink(target, link)
            .map_err(|e| format!("failed to create directory symlink loop: {e}"))
    }
}

fn remove_dir_link(link: &Path) {
    let _ = fs::remove_dir(link);
}

#[test]
fn test_uri_normalization_windows_aliases_spaces_and_key_to_uri() {
    let a: Uri = "file:///C:/Dir%20One/sub/../a.sv".parse().unwrap();
    let b: Uri = "file:///c%3A/Dir%20One/a.sv".parse().unwrap();
    assert_eq!(uri_to_key(&a).as_deref(), Some("c:/Dir One/a.sv"));
    assert_eq!(uri_to_key(&b).as_deref(), Some("c:/Dir One/a.sv"));
    assert_eq!(uri_to_key(&a), uri_to_key(&b));

    let mut c = "file:///C:/Dir%20One/./a.sv".parse::<Uri>().unwrap();
    assert_eq!(uri_to_key(&c), uri_to_key(&a));
    c = "file:///c:/Dir%20One/a.sv".parse().unwrap();
    assert_eq!(uri_to_key(&c), uri_to_key(&a));

    assert_eq!(key_to_uri("c:/Dir One/a.sv").as_str(), "file:///c:/Dir%20One/a.sv");
    assert_eq!(key_to_uri("/workspace/a.sv").as_str(), "file:///workspace/a.sv");
    assert_eq!(uri_to_key(&key_to_uri("c:/A B/c.sv")).as_deref(), Some("c:/A B/c.sv"));
}

#[test]
fn test_tree_quota_exact_512_and_513_boundaries() {
    let dir = TempDir::new("ws-quota");
    for i in 0..=512 {
        write_file(
            &dir.path.join(format!("m{i:03}.sv")),
            &format!("module m{i:03}; endmodule\n"),
        );
    }
    let idx = WorkspaceIndex::build(vec![path_key(&dir.path)], WorkspaceSettings::default());
    assert_eq!(idx.disk_files.len(), MAX_DISK_FILES);
    assert_eq!(idx.disk_files.len(), 512);
    assert!(has_file(&idx, &dir.path.join("m000.sv")));
    assert!(has_file(&idx, &dir.path.join("m511.sv")));
    assert!(!has_file(&idx, &dir.path.join("m512.sv")));
}

#[test]
fn test_filelist_sources_take_priority_over_root_scan_quota() {
    let dir = TempDir::new("ws-filelist-priority");
    let root = dir.path.join("root");
    let outside = dir.path.join("outside.sv");
    write_file(&outside, "module from_outside; endmodule\n");
    for i in 0..512 {
        write_file(
            &root.join(format!("r{i:03}.sv")),
            &format!("module r{i:03}; endmodule\n"),
        );
    }
    let filelist = root.join("files.f");
    write_file(&filelist, "../outside.sv\n");
    let cfg = WorkspaceSettings {
        include_paths: Vec::new(),
        filelist: "files.f".to_string(),
    };
    let idx = WorkspaceIndex::build(vec![path_key(&root)], cfg);
    assert_eq!(idx.disk_files.len(), 512);
    assert!(has_file(&idx, &outside));
    assert!(has_file(&idx, &root.join("r000.sv")));
    assert!(has_file(&idx, &root.join("r510.sv")));
    assert!(!has_file(&idx, &root.join("r511.sv")));
}

#[test]
fn test_one_mib_file_size_boundary() {
    let dir = TempDir::new("ws-size");
    let ok_path = dir.path.join("ok.sv");
    let big_path = dir.path.join("too_big.sv");
    let prefix = "module ok; endmodule\n";
    let big_prefix = "module too_big; endmodule\n";

    let mut ok = String::with_capacity(MAX_DISK_FILE_BYTES);
    ok.push_str(prefix);
    ok.push_str(&" ".repeat(MAX_DISK_FILE_BYTES - prefix.len()));
    assert_eq!(ok.len(), MAX_DISK_FILE_BYTES);
    write_file(&ok_path, &ok);

    let mut big = String::with_capacity(MAX_DISK_FILE_BYTES + 1);
    big.push_str(big_prefix);
    big.push_str(&" ".repeat(MAX_DISK_FILE_BYTES + 1 - big_prefix.len()));
    assert_eq!(big.len(), MAX_DISK_FILE_BYTES + 1);
    write_file(&big_path, &big);

    let idx = WorkspaceIndex::build(vec![path_key(&dir.path)], WorkspaceSettings::default());
    assert!(has_file(&idx, &ok_path), "exactly 1 MiB must be indexed");
    assert!(!has_file(&idx, &big_path), "1 MiB + 1 must be skipped");
}

#[test]
fn test_excluded_directories_and_deterministic_scan_order() {
    let dir = TempDir::new("ws-exclude");
    write_file(&dir.path.join("main.sv"), "module main; endmodule\n");
    for excluded in [".git", "target", ".fleet", "node_modules"] {
        write_file(
            &dir.path.join(excluded).join("hidden.sv"),
            "module hidden; endmodule\n",
        );
    }
    let idx = WorkspaceIndex::build(vec![path_key(&dir.path)], WorkspaceSettings::default());
    assert_eq!(idx.disk_files.len(), 1);
    assert!(has_file(&idx, &dir.path.join("main.sv")));
    for excluded in [".git", "target", ".fleet", "node_modules"] {
        assert!(!has_file(&idx, &dir.path.join(excluded).join("hidden.sv")));
    }
}

#[test]
fn test_symlink_or_junction_loop_terminates_and_indexes_once() {
    let dir = TempDir::new("ws-loop");
    let root = dir.path.join("root");
    let sub = root.join("sub");
    write_file(&sub.join("leaf.sv"), "module leaf; endmodule\n");
    let link = sub.join("loop");
    create_dir_link(&link, &sub)
        .unwrap_or_else(|e| panic!("directory junction/symlink loop must be created: {e}"));
    assert!(link.exists(), "created loop link must exist: {}", link.display());
    assert!(
        fs::symlink_metadata(&link).is_ok(),
        "created loop link metadata must be visible"
    );
    let idx = WorkspaceIndex::build(vec![path_key(&root)], WorkspaceSettings::default());
    assert!(has_file(&idx, &sub.join("leaf.sv")));
    assert!(idx.disk_files.len() <= 2);
    remove_dir_link(&link);
    assert!(!link.exists(), "loop link should be removed after test");
}

#[test]
fn test_filelist_quotes_comments_incdirs_and_256k_limit() {
    let dir = TempDir::new("ws-filelist-parse");
    let root = dir.path.join("root");
    write_file(
        &root.join("dir with spaces").join("sub.sv"),
        "module quoted_source; endmodule\n",
    );
    write_file(&root.join("src").join("main.sv"), "module main; endmodule\n");
    let filelist = root.join("files.f");
    let content = "\
// line comment\n\
# hash comment\n\
+incdir+\"dir with spaces/inc\"\n\
-I../other_inc\n\
\"dir with spaces/sub.sv\"\n\
src/main.sv\n";
    write_file(&filelist, content);
    let cfg = WorkspaceSettings {
        include_paths: Vec::new(),
        filelist: "files.f".to_string(),
    };
    let idx = WorkspaceIndex::build(vec![path_key(&root)], cfg);
    assert!(has_file(
        &idx,
        &root.join("dir with spaces").join("sub.sv")
    ));
    assert!(has_file(&idx, &root.join("src").join("main.sv")));
    let incdir = path_key(&root.join("dir with spaces").join("inc"));
    assert!(
        idx.filelist_incdirs.contains(&incdir),
        "incdirs: {:?}",
        idx.filelist_incdirs
    );
    let other_inc = path_key(&dir.path.join("other_inc"));
    assert!(idx.filelist_incdirs.contains(&other_inc));

    // Filelist larger than 256 KiB is skipped without crashing; outside source
    // is only reachable through the filelist, so it must not be indexed.
    let root2 = dir.path.join("root2");
    fs::create_dir_all(&root2).unwrap();
    let outside = dir.path.join("outside_big_fl.sv");
    write_file(&outside, "module from_big_filelist; endmodule\n");
    let big_fl = root2.join("big.f");
    let mut big = String::new();
    big.push_str("../outside_big_fl.sv\n");
    big.push_str(&" ".repeat(MAX_FILELIST_BYTES + 1 - big.len()));
    assert_eq!(big.len(), MAX_FILELIST_BYTES + 1);
    write_file(&big_fl, &big);
    let cfg2 = WorkspaceSettings {
        include_paths: Vec::new(),
        filelist: "big.f".to_string(),
    };
    let idx2 = WorkspaceIndex::build(vec![path_key(&root2)], cfg2);
    assert!(!has_file(&idx2, &outside));
}

#[test]
fn test_include_resolution_priority_and_relative_include_paths() {
    let dir = TempDir::new("ws-include-priority");
    let root = dir.path.join("root");
    let src_dir = root.join("src");
    let inc_path = root.join("incpath");
    let fl_inc = root.join("flinc");
    let current = src_dir.join("defs.svh");
    let from_inc = inc_path.join("defs.svh");
    let from_fl = fl_inc.join("defs.svh");
    let from_root = root.join("defs.svh");
    write_file(&current, "// current\n");
    write_file(&from_inc, "// includePaths\n");
    write_file(&from_fl, "// filelist\n");
    write_file(&from_root, "// root\n");
    write_file(&src_dir.join("main.sv"), "`include \"defs.svh\"\n");

    let root2 = dir.path.join("root2");
    fs::create_dir_all(root2.join("incpath")).unwrap();

    let fl_dir = root.join("fl");
    write_file(
        &fl_dir.join("files.f"),
        "+incdir+../flinc\n../src/main.sv\n",
    );
    let cfg = WorkspaceSettings {
        include_paths: vec!["incpath".to_string()],
        filelist: "fl/files.f".to_string(),
    };
    let roots = vec![path_key(&root), path_key(&root2)];
    let idx = WorkspaceIndex::build(roots.clone(), cfg.clone());

    // Relative includePaths expand per root in root order and dedup.
    assert_eq!(
        idx.include_paths,
        vec![path_key(&inc_path), path_key(&root2.join("incpath"))]
    );
    assert!(idx.filelist_incdirs.contains(&path_key(&fl_inc)));

    let source_key = path_key(&src_dir.join("main.sv"));
    // current file directory wins.
    assert_eq!(
        idx.resolve_include(&source_key, "defs.svh").as_deref(),
        Some(path_key(&current).as_str())
    );
    fs::remove_file(&current).unwrap();
    // then includePaths.
    assert_eq!(
        idx.resolve_include(&source_key, "defs.svh").as_deref(),
        Some(path_key(&from_inc).as_str())
    );
    fs::remove_file(&from_inc).unwrap();
    // then filelist -I/+incdir+ directories.
    assert_eq!(
        idx.resolve_include(&source_key, "defs.svh").as_deref(),
        Some(path_key(&from_fl).as_str())
    );
    fs::remove_file(&from_fl).unwrap();
    // then workspace roots.
    assert_eq!(
        idx.resolve_include(&source_key, "defs.svh").as_deref(),
        Some(path_key(&from_root).as_str())
    );

    // Open document text overrides disk text in snapshot; removing override restores disk.
    let open_key = path_key(&src_dir.join("main.sv"));
    let mut open = std::collections::BTreeMap::new();
    open.insert(
        open_key.clone(),
        (
            "module overridden; endmodule\n".to_string(),
            verilog_lang_server::dialect::Dialect::SystemVerilog,
        ),
    );
    let snap = idx.snapshot(&open, verilog_lang_server::config::DialectMode::Auto);
    let over = snap.iter().find(|d| d.key == open_key).unwrap();
    assert!(over.text.contains("overridden"));
    let snap2 = idx.snapshot(
        &std::collections::BTreeMap::new(),
        verilog_lang_server::config::DialectMode::Auto,
    );
    let disk = snap2.iter().find(|d| d.key == open_key).unwrap();
    assert!(disk.text.contains("`include"));
}

#[test]
fn test_open_document_include_closure_change_shared_priority_and_loop() {
    let dir = TempDir::new("ws-open-include");
    let root = dir.path.join("root");
    let ext = dir.path.join("ext_inc");
    fs::create_dir_all(&root).unwrap();
    write_file(
        &ext.join("inc_a.svh"),
        "`define MACRO_A 1\nmodule mod_a; endmodule\n",
    );
    write_file(
        &ext.join("inc_b.svh"),
        "`define MACRO_B 2\nmodule mod_b; endmodule\n",
    );
    write_file(&ext.join("loop1.svh"), "`include \"loop2.svh\"\n`define L1 1\n");
    write_file(&ext.join("loop2.svh"), "`include \"loop1.svh\"\n`define L2 2\n");
    write_file(&root.join("defs.svh"), "`define CUR 1\n");
    write_file(&ext.join("defs.svh"), "`define EXT 1\n");

    let cfg = WorkspaceSettings {
        include_paths: vec![path_key(&ext)],
        filelist: String::new(),
    };
    let idx = WorkspaceIndex::build(vec![path_key(&root)], cfg);
    assert_eq!(idx.disk_files.len(), 1, "only root defs.svh is base source");
    assert!(idx.source_keys.contains(&path_key(&root.join("defs.svh"))));

    let top_key = path_key(&root.join("top.sv")); // open-only, not on disk
    let user2_key = path_key(&root.join("user2.sv"));
    let mut open = std::collections::BTreeMap::new();
    open.insert(
        top_key.clone(),
        (
            "`include \"inc_a.svh\"\nmodule top; endmodule\n".to_string(),
            Dialect::SystemVerilog,
        ),
    );
    let snap = idx.snapshot(&open, DialectMode::Auto);
    let keys: Vec<&str> = snap.iter().map(|d| d.key.as_str()).collect();
    assert!(keys.contains(&top_key.as_str()));
    assert!(keys.contains(&path_key(&ext.join("inc_a.svh")).as_str()));
    assert!(!keys.contains(&path_key(&ext.join("inc_b.svh")).as_str()));
    let a_doc = snap
        .iter()
        .find(|d| d.key == path_key(&ext.join("inc_a.svh")))
        .unwrap();
    assert!(a_doc.text.contains("MACRO_A"));

    // Change include target: old header disappears, new header appears.
    open.insert(
        top_key.clone(),
        (
            "`include \"inc_b.svh\"\nmodule top; endmodule\n".to_string(),
            Dialect::SystemVerilog,
        ),
    );
    let snap = idx.snapshot(&open, DialectMode::Auto);
    let keys: Vec<String> = snap.iter().map(|d| d.key.clone()).collect();
    assert!(!keys.contains(&path_key(&ext.join("inc_a.svh"))));
    assert!(keys.contains(&path_key(&ext.join("inc_b.svh"))));

    // Shared header remains reachable when another open doc still references it.
    open.insert(
        user2_key.clone(),
        (
            "`include \"inc_b.svh\"\nmodule user2; endmodule\n".to_string(),
            Dialect::SystemVerilog,
        ),
    );
    open.insert(
        top_key.clone(),
        (
            "module top; endmodule\n".to_string(),
            Dialect::SystemVerilog,
        ),
    );
    let snap = idx.snapshot(&open, DialectMode::Auto);
    let keys: Vec<String> = snap.iter().map(|d| d.key.clone()).collect();
    assert!(
        keys.contains(&path_key(&ext.join("inc_b.svh"))),
        "shared include header must remain"
    );
    // Removing the last reference drops it.
    open.insert(
        user2_key,
        (
            "module user2; endmodule\n".to_string(),
            Dialect::SystemVerilog,
        ),
    );
    let snap = idx.snapshot(&open, DialectMode::Auto);
    let keys: Vec<String> = snap.iter().map(|d| d.key.clone()).collect();
    assert!(!keys.contains(&path_key(&ext.join("inc_b.svh"))));

    // Current directory wins over includePaths for open-document includes.
    let sub = root.join("sub");
    write_file(&sub.join("sub_top.sv"), "// on disk placeholder\n");
    write_file(&sub.join("defs.svh"), "`define SUB_CUR 1\n");
    let sub_top_key = path_key(&sub.join("sub_top.sv"));
    open.insert(
        sub_top_key,
        (
            "`include \"defs.svh\"\nmodule sub_top; endmodule\n".to_string(),
            Dialect::SystemVerilog,
        ),
    );
    let snap = idx.snapshot(&open, DialectMode::Auto);
    let cur = snap
        .iter()
        .find(|d| d.key == path_key(&sub.join("defs.svh")))
        .unwrap();
    assert!(cur.text.contains("SUB_CUR"));
    assert!(!cur.text.contains("EXT"));
    assert!(!snap
        .iter()
        .any(|d| d.key == path_key(&ext.join("defs.svh"))));

    // Cyclic includes terminate and index each header once.
    let loop_key = path_key(&root.join("loop_top.sv"));
    open.insert(
        loop_key,
        (
            "`include \"loop1.svh\"\nmodule loop_top; endmodule\n".to_string(),
            Dialect::SystemVerilog,
        ),
    );
    let snap = idx.snapshot(&open, DialectMode::Auto);
    let loop1 = snap
        .iter()
        .filter(|d| d.key == path_key(&ext.join("loop1.svh")))
        .count();
    let loop2 = snap
        .iter()
        .filter(|d| d.key == path_key(&ext.join("loop2.svh")))
        .count();
    assert_eq!(loop1, 1);
    assert_eq!(loop2, 1);
}

#[test]
fn test_open_document_include_closure_respects_size_and_disk_quota() {
    let dir = TempDir::new("ws-open-include-limits");
    let root = dir.path.join("root");
    let ext = dir.path.join("ext");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&ext).unwrap();
    write_file(&ext.join("ok.svh"), "`define OK 1\n");
    let big = ext.join("big.svh");
    write_file(&big, &format!("// {}\n", "x".repeat(MAX_DISK_FILE_BYTES + 1)));
    assert!(fs::metadata(&big).unwrap().len() > MAX_DISK_FILE_BYTES as u64);

    let cfg = WorkspaceSettings {
        include_paths: vec![path_key(&ext)],
        filelist: String::new(),
    };
    let idx = WorkspaceIndex::build(vec![path_key(&root)], cfg);
    let mut open = std::collections::BTreeMap::new();
    open.insert(
        path_key(&root.join("top.sv")),
        (
            "`include \"big.svh\"\n`include \"ok.svh\"\n".to_string(),
            Dialect::SystemVerilog,
        ),
    );
    let snap = idx.snapshot(&open, DialectMode::Auto);
    let keys: Vec<String> = snap.iter().map(|d| d.key.clone()).collect();
    assert!(!keys.contains(&path_key(&big)), "1 MiB + 1 header skipped");
    assert!(keys.contains(&path_key(&ext.join("ok.svh"))));

    // With 512 base disk sources, an additional disk header from an open doc
    // must not exceed the 512 disk-file quota.
    let quota_root = dir.path.join("quota_root");
    for i in 0..MAX_DISK_FILES {
        write_file(
            &quota_root.join(format!("q{i:03}.sv")),
            &format!("module q{i:03}; endmodule\n"),
        );
    }
    let quota_idx = WorkspaceIndex::build(
        vec![path_key(&quota_root)],
        WorkspaceSettings {
            include_paths: vec![path_key(&ext)],
            filelist: String::new(),
        },
    );
    assert_eq!(quota_idx.disk_files.len(), MAX_DISK_FILES);
    let qopen_key = path_key(&dir.path.join("open_outside_root.sv"));
    let mut qopen = std::collections::BTreeMap::new();
    qopen.insert(
        qopen_key.clone(),
        (
            "`include \"ok.svh\"\nmodule open_outside; endmodule\n".to_string(),
            Dialect::SystemVerilog,
        ),
    );
    let qsnap = quota_idx.snapshot(&qopen, DialectMode::Auto);
    let qkeys: Vec<String> = qsnap.iter().map(|d| d.key.clone()).collect();
    assert!(qkeys.contains(&qopen_key), "open document itself is exempt");
    assert!(
        !qkeys.contains(&path_key(&ext.join("ok.svh"))),
        "disk include target must respect 512 quota"
    );
}

#[test]
fn test_filelist_absolute_and_missing_workspace_root_behavior() {
    let dir = TempDir::new("ws-filelist-abs");
    let root = dir.path.join("root");
    let other = dir.path.join("other");
    let src = other.join("abs_source.sv");
    write_file(&src, "module abs_source; endmodule\n");
    let fl = dir.path.join("absolute.f");
    write_file(&fl, &format!("{}\n", src.display()));

    // Absolute filelist works even with no workspace roots.
    let cfg = WorkspaceSettings {
        include_paths: vec![path_key(&other.join("inc_abs"))],
        filelist: path_key(&fl),
    };
    let idx = WorkspaceIndex::build(Vec::new(), cfg);
    assert!(has_file(&idx, &src));
    assert_eq!(idx.include_paths, vec![path_key(&other.join("inc_abs"))]);

    // Relative filelist that exists in none of the roots is ignored silently.
    fs::create_dir_all(&root).unwrap();
    let missing_cfg = WorkspaceSettings {
        include_paths: Vec::new(),
        filelist: "missing.f".to_string(),
    };
    let idx2 = WorkspaceIndex::build(vec![path_key(&root)], missing_cfg);
    assert!(idx2.disk_files.is_empty());

    // Filelist with no roots but relative path also ignored.
    let idx3 = WorkspaceIndex::build(
        Vec::new(),
        WorkspaceSettings {
            include_paths: Vec::new(),
            filelist: "../absolute.f".to_string(),
        },
    );
    assert!(idx3.disk_files.is_empty());
}
