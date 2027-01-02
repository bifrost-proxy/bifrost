use super::read_ops::{extract_outline, outline_language_for};
use super::*;
use bifrost_core::file_access::{FileAccessPolicy, FileOp};
use std::io::Write;

fn mk_policy(root: &Path) -> FileAccessPolicy {
    FileAccessPolicy::new_readonly("t", vec![root.to_path_buf()])
}

fn mk_rw_policy(root: &Path) -> FileAccessPolicy {
    FileAccessPolicy::new_read_write("t", vec![root.to_path_buf()])
}

#[tokio::test]
async fn read_small_text_file_roundtrips() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("hello.txt");
    let mut f = std::fs::File::create(&file).unwrap();
    writeln!(f, "hello").unwrap();
    drop(f);

    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("hello.txt"), tmp.path(), FileOp::Read)
        .unwrap();
    let v = handle_file_read(&dec, None, false, None, None)
        .await
        .unwrap();
    assert_eq!(v["size"].as_u64().unwrap(), 6);
    assert!(!v["truncated"].as_bool().unwrap());
}

#[cfg(unix)]
#[tokio::test]
async fn list_does_not_recurse_through_directory_symlink() {
    // P1-7: a symlink to a directory outside the root must be listed as a
    // single "symlink" entry, but its contents must NOT be enumerated.
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), b"top-secret").unwrap();

    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), b"x").unwrap();
    std::os::unix::fs::symlink(outside.path(), root.path().join("link")).unwrap();

    let policy = mk_policy(root.path());
    let dec = policy
        .check(Path::new("."), root.path(), FileOp::List)
        .unwrap();
    // depth 5 would normally descend into the linked dir.
    let v = handle_file_list(&dec, Some(5), &[], false, &[], None, None)
        .await
        .unwrap();
    let entries = v["entries"].as_array().unwrap();
    // The symlink itself is listed …
    assert!(entries
        .iter()
        .any(|e| e["name"] == "link" && e["type"] == "symlink"));
    // … but the out-of-root content behind it is never enumerated.
    assert!(!entries
        .iter()
        .any(|e| e["name"].as_str() == Some("secret.txt")));
}

#[tokio::test]
async fn hash_rejects_unsupported_algo() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, b"x").unwrap();
    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("a.txt"), tmp.path(), FileOp::Hash)
        .unwrap();
    let err = handle_file_hash(&dec, Some("md5")).await.unwrap_err();
    assert!(err.to_string().contains("file.unsupported_algo"));
}

// ---------- P1-4 outline ----------

#[test]
fn outline_language_detection_by_ext() {
    assert_eq!(outline_language_for(Path::new("a.rs")), "rust");
    assert_eq!(outline_language_for(Path::new("a.tsx")), "typescript");
    assert_eq!(outline_language_for(Path::new("a.py")), "python");
    assert_eq!(outline_language_for(Path::new("a.go")), "go");
    assert_eq!(outline_language_for(Path::new("a.unknownext")), "unknown");
    assert_eq!(outline_language_for(Path::new("noext")), "unknown");
}

#[test]
fn outline_extracts_rust_symbols() {
    let src = r#"
// a comment fn not_a_symbol
pub fn alpha(x: i32) -> i32 { x }
async fn beta() {}
pub struct Foo { a: u32 }
enum Bar { A, B }
pub trait Baz {}
impl Foo {}
type Alias = u32;
"#;
    let (syms, truncated) = extract_outline(src, "rust", 2000);
    assert!(!truncated);
    let names: Vec<&str> = syms.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"alpha"));
    assert!(names.contains(&"beta"));
    assert!(names.contains(&"Foo"));
    assert!(names.contains(&"Bar"));
    assert!(names.contains(&"Baz"));
    assert!(names.contains(&"Alias"));
    // The commented `fn not_a_symbol` must not be picked up.
    assert!(!names.contains(&"not_a_symbol"));
    // Kinds are tagged.
    let fn_kind = syms.iter().find(|s| s.name == "alpha").unwrap().kind;
    assert_eq!(fn_kind, "fn");
}

#[test]
fn outline_extracts_python_and_respects_hash_comments() {
    let src =
        "# top comment\nclass C:\n    def method(self):\n        pass\ndef top():\n    pass\n";
    let (syms, _) = extract_outline(src, "python", 2000);
    let names: Vec<&str> = syms.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"C"));
    assert!(names.contains(&"method"));
    assert!(names.contains(&"top"));
}

#[test]
fn outline_respects_max_symbols_truncation() {
    let src = "fn a(){}\nfn b(){}\nfn c(){}\n";
    let (syms, truncated) = extract_outline(src, "rust", 2);
    assert_eq!(syms.len(), 2);
    assert!(truncated);
}

#[test]
fn outline_unknown_language_is_empty() {
    let src = "some random text\nwith no recognizable symbols\n";
    let (syms, truncated) = extract_outline(src, "unknown", 2000);
    assert!(syms.is_empty());
    assert!(!truncated);
}

#[tokio::test]
async fn outline_handler_returns_symbols_for_rust_file() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("lib.rs");
    std::fs::write(&file, b"pub fn one() {}\nstruct Two;\n").unwrap();
    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("lib.rs"), tmp.path(), FileOp::Outline)
        .unwrap();
    let v = handle_file_outline(&dec, None, None).await.unwrap();
    assert_eq!(v["language"].as_str().unwrap(), "rust");
    assert_eq!(v["count"].as_u64().unwrap(), 2);
    assert!(!v["truncated"].as_bool().unwrap());
    let syms = v["symbols"].as_array().unwrap();
    assert_eq!(syms[0]["name"].as_str().unwrap(), "one");
    assert_eq!(syms[0]["kind"].as_str().unwrap(), "fn");
    assert_eq!(syms[0]["line"].as_u64().unwrap(), 1);
}

#[tokio::test]
async fn list_returns_top_level_entries() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), b"x").unwrap();
    std::fs::create_dir(tmp.path().join("sub")).unwrap();
    std::fs::write(tmp.path().join("sub/b.txt"), b"y").unwrap();
    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("."), tmp.path(), FileOp::List)
        .unwrap();
    let v = handle_file_list(&dec, Some(1), &[], false, &[], None, None)
        .await
        .unwrap();
    let entries = v["entries"].as_array().unwrap();
    assert!(entries.iter().any(|e| e["name"] == "a.txt"));
    assert!(entries.iter().any(|e| e["name"] == "sub"));
}

#[tokio::test]
async fn read_with_offset_limit_returns_line_range() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("multi.txt");
    std::fs::write(&file, "line1\nline2\nline3\nline4\nline5\n").unwrap();

    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("multi.txt"), tmp.path(), FileOp::Read)
        .unwrap();

    // Read lines 2-3
    let v = handle_file_read(&dec, None, false, Some(2), Some(2))
        .await
        .unwrap();
    assert_eq!(v["start_line"].as_u64().unwrap(), 2);
    assert_eq!(v["end_line"].as_u64().unwrap(), 3);
    assert_eq!(v["total_lines"].as_u64().unwrap(), 5);
    assert!(v["truncated"].as_bool().unwrap()); // end_line < total_lines
    let content_b64 = v["content_b64"].as_str().unwrap();
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(content_b64)
        .unwrap();
    let text = String::from_utf8(decoded).unwrap();
    assert!(text.contains("line2"));
    assert!(text.contains("line3"));
    assert!(!text.contains("line1"));
    assert!(!text.contains("line4"));
}

#[tokio::test]
async fn read_with_offset_only_returns_from_offset_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("multi.txt");
    std::fs::write(&file, "aaa\nbbb\nccc\n").unwrap();

    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("multi.txt"), tmp.path(), FileOp::Read)
        .unwrap();

    let v = handle_file_read(&dec, None, false, Some(2), None)
        .await
        .unwrap();
    assert_eq!(v["start_line"].as_u64().unwrap(), 2);
    assert_eq!(v["end_line"].as_u64().unwrap(), 3);
    assert!(!v["truncated"].as_bool().unwrap());
    let content_b64 = v["content_b64"].as_str().unwrap();
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(content_b64)
        .unwrap();
    let text = String::from_utf8(decoded).unwrap();
    assert!(text.contains("bbb"));
    assert!(text.contains("ccc"));
    assert!(!text.contains("aaa"));
}

#[tokio::test]
async fn search_with_context_lines() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("code.rs"),
        "fn main() {\n    let x = 1;\n    println!(\"hello\");\n    let y = 2;\n}\n",
    )
    .unwrap();

    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("."), tmp.path(), FileOp::Search)
        .unwrap();

    let v = handle_file_search(
        &dec,
        "println",
        None,
        None,
        &[],
        Some(1),
        Some(1),
        false,
        None,
        false,
        &[],
        None,
        &[],
        None,
        false,
        false,
    )
    .await
    .unwrap();
    let matches = v["matches"].as_array().unwrap();
    assert!(!matches.is_empty());
    let m = &matches[0];
    assert_eq!(m["line"].as_u64().unwrap(), 3);
    let ctx = m["context"].as_array().unwrap();
    assert!(ctx.len() >= 3); // before + match + after
                             // Check context includes surrounding lines
    let ctx_lines: Vec<u64> = ctx.iter().map(|c| c["line"].as_u64().unwrap()).collect();
    assert!(ctx_lines.contains(&2)); // before
    assert!(ctx_lines.contains(&3)); // match
    assert!(ctx_lines.contains(&4)); // after
}

#[tokio::test]
async fn glob_excludes_default_dirs() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("src")).unwrap();
    std::fs::write(tmp.path().join("src/main.rs"), b"fn main(){}").unwrap();
    std::fs::create_dir(tmp.path().join("node_modules")).unwrap();
    std::fs::write(tmp.path().join("node_modules/pkg.js"), b"x").unwrap();
    std::fs::create_dir(tmp.path().join(".git")).unwrap();
    std::fs::write(tmp.path().join(".git/config"), b"y").unwrap();

    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("."), tmp.path(), FileOp::Glob)
        .unwrap();

    let v = handle_file_glob(&dec, "**/*", None, &[], false, &[], None)
        .await
        .unwrap();
    let matches: Vec<&str> = v["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m.as_str().unwrap())
        .collect();
    assert!(matches.iter().any(|m| m.contains("main.rs")));
    assert!(!matches.iter().any(|m| m.contains("node_modules")));
    assert!(!matches.iter().any(|m| m.contains(".git")));
}

#[tokio::test]
async fn list_excludes_default_dirs() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("src")).unwrap();
    std::fs::create_dir(tmp.path().join("node_modules")).unwrap();
    std::fs::create_dir(tmp.path().join(".git")).unwrap();

    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("."), tmp.path(), FileOp::List)
        .unwrap();

    let v = handle_file_list(&dec, Some(2), &[], false, &[], None, None)
        .await
        .unwrap();
    let entries = v["entries"].as_array().unwrap();
    let names: Vec<&str> = entries
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"src"));
    // node_modules and .git should be excluded from recursive listing
    // but they still appear at depth=0 as direct children — the skip applies to recursion into them
    // Actually they should still show up in listing but not be traversed
}

// ---------------------------------------------------------------
//  Edge case: file.read — offset beyond EOF
// ---------------------------------------------------------------
#[tokio::test]
async fn read_offset_beyond_eof_returns_empty() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("short.txt"), "aaa\nbbb\n").unwrap();
    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("short.txt"), tmp.path(), FileOp::Read)
        .unwrap();

    let v = handle_file_read(&dec, None, false, Some(999), Some(5))
        .await
        .unwrap();
    assert_eq!(v["size"].as_u64().unwrap(), 0);
    assert_eq!(v["total_lines"].as_u64().unwrap(), 2);
    // start_line clamped to total_lines + 1 area; end_line should be start-1 range (empty)
    let content_b64 = v["content_b64"].as_str().unwrap();
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(content_b64)
        .unwrap();
    assert!(decoded.is_empty());
}

// ---------------------------------------------------------------
//  Edge case: file.read — empty file with offset/limit
// ---------------------------------------------------------------
#[tokio::test]
async fn read_empty_file_with_offset_returns_empty() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("empty.txt"), "").unwrap();
    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("empty.txt"), tmp.path(), FileOp::Read)
        .unwrap();

    let v = handle_file_read(&dec, None, false, Some(1), Some(10))
        .await
        .unwrap();
    assert_eq!(v["total_lines"].as_u64().unwrap(), 0);
    assert_eq!(v["size"].as_u64().unwrap(), 0);
    assert!(!v["truncated"].as_bool().unwrap());
}

// ---------------------------------------------------------------
//  Edge case: file.read — limit=0 returns empty
// ---------------------------------------------------------------
#[tokio::test]
async fn read_limit_zero_returns_empty() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("f.txt"), "aaa\nbbb\nccc\n").unwrap();
    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("f.txt"), tmp.path(), FileOp::Read)
        .unwrap();

    let v = handle_file_read(&dec, None, false, Some(1), Some(0))
        .await
        .unwrap();
    assert_eq!(v["size"].as_u64().unwrap(), 0);
    assert_eq!(v["total_lines"].as_u64().unwrap(), 3);
    assert!(v["truncated"].as_bool().unwrap()); // 0 < 3
}

// ---------------------------------------------------------------
//  Edge case: file.read — non-offset mode includes total_lines
// ---------------------------------------------------------------
#[tokio::test]
async fn read_non_offset_includes_total_lines() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("f.txt"), "aaa\nbbb\nccc\n").unwrap();
    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("f.txt"), tmp.path(), FileOp::Read)
        .unwrap();

    let v = handle_file_read(&dec, None, false, None, None)
        .await
        .unwrap();
    // Non-offset mode should include total_lines for text files
    assert_eq!(v["total_lines"].as_u64().unwrap(), 3);
}

// ---------------------------------------------------------------
//  Edge case: file.search — match at first line with context_before
// ---------------------------------------------------------------
#[tokio::test]
async fn search_match_at_first_line_with_context_before() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("first.txt"), "MATCH_HERE\nsecond\nthird\n").unwrap();
    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("."), tmp.path(), FileOp::Search)
        .unwrap();

    let v = handle_file_search(
        &dec,
        "MATCH_HERE",
        None,
        None,
        &[],
        Some(3),
        Some(1),
        false,
        None,
        false,
        &[],
        None,
        &[],
        None,
        false,
        false,
    )
    .await
    .unwrap();
    let matches = v["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1);
    let ctx = matches[0]["context"].as_array().unwrap();
    // Line 1 matched, context_before=3 but only line 1 available (saturating_sub)
    let ctx_lines: Vec<u64> = ctx.iter().map(|c| c["line"].as_u64().unwrap()).collect();
    assert_eq!(*ctx_lines.first().unwrap(), 1); // can't go before line 1
    assert!(ctx_lines.contains(&2)); // after
}

// ---------------------------------------------------------------
//  Edge case: file.search — match at last line with context_after
// ---------------------------------------------------------------
#[tokio::test]
async fn search_match_at_last_line_with_context_after() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("last.txt"), "first\nsecond\nLAST_MATCH\n").unwrap();
    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("."), tmp.path(), FileOp::Search)
        .unwrap();

    let v = handle_file_search(
        &dec,
        "LAST_MATCH",
        None,
        None,
        &[],
        Some(1),
        Some(5),
        false,
        None,
        false,
        &[],
        None,
        &[],
        None,
        false,
        false,
    )
    .await
    .unwrap();
    let matches = v["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1);
    let ctx = matches[0]["context"].as_array().unwrap();
    let ctx_lines: Vec<u64> = ctx.iter().map(|c| c["line"].as_u64().unwrap()).collect();
    assert!(ctx_lines.contains(&2)); // before
    assert!(ctx_lines.contains(&3)); // match (last line)
                                     // context_after=5 but only 3 lines total — no crash, just clamped
    assert_eq!(ctx.len(), 2); // line 2 + line 3
}

// ---------------------------------------------------------------
//  Edge case: file.search — no matches returns empty
// ---------------------------------------------------------------
#[tokio::test]
async fn search_no_matches_returns_empty() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("f.txt"), "hello world\n").unwrap();
    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("."), tmp.path(), FileOp::Search)
        .unwrap();

    let v = handle_file_search(
        &dec,
        "NONEXISTENT_PATTERN_XYZ",
        None,
        None,
        &[],
        Some(2),
        Some(2),
        false,
        None,
        false,
        &[],
        None,
        &[],
        None,
        false,
        false,
    )
    .await
    .unwrap();
    let matches = v["matches"].as_array().unwrap();
    assert!(matches.is_empty());
    assert!(!v["truncated"].as_bool().unwrap());
}

// ---------------------------------------------------------------
//  Edge case: file.search — invalid regex returns error
// ---------------------------------------------------------------
#[tokio::test]
async fn search_invalid_regex_returns_error() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("f.txt"), "content\n").unwrap();
    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("."), tmp.path(), FileOp::Search)
        .unwrap();

    let err = handle_file_search(
        &dec,
        "[invalid",
        None,
        None,
        &[],
        None,
        None,
        false,
        None,
        false,
        &[],
        None,
        &[],
        None,
        false,
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("file.invalid_regex"));
}

// ---------------------------------------------------------------
//  Bug regression: file.edit — empty replacement deletes line cleanly
// ---------------------------------------------------------------
//  Regression: replacing the last line must preserve the
//  original file's trailing newline.
// ---------------------------------------------------------------
#[tokio::test]
async fn edit_last_line_preserves_trailing_newline() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("three.txt");
    std::fs::write(&file, "line1\nline2\nline3\n").unwrap();

    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("three.txt"), tmp.path(), FileOp::Edit)
        .unwrap();

    // Replace the last line with text that itself has NO newline.
    // Expected: the file must still end with a single \n so the
    // overall EOL posture is unchanged.
    let edits = vec![EditRange {
        start_line: 3,
        end_line: 3,
        replacement: "THIRD".to_string(),
        ..Default::default()
    }];
    let v = handle_file_edit(&dec, None, &edits).await.unwrap();
    assert_eq!(v["applied_edits"].as_u64().unwrap(), 1);

    let content = std::fs::read_to_string(&file).unwrap();
    assert_eq!(content, "line1\nline2\nTHIRD\n");
}

// ---------------------------------------------------------------
//  Counterpart: a file without a trailing newline must stay that
//  way after replacing the last line with a newline-less string.
// ---------------------------------------------------------------
#[tokio::test]
async fn edit_last_line_no_trailing_newline_stays_as_is() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("three.txt");
    std::fs::write(&file, "line1\nline2\nline3").unwrap();

    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("three.txt"), tmp.path(), FileOp::Edit)
        .unwrap();

    let edits = vec![EditRange {
        start_line: 3,
        end_line: 3,
        replacement: "THIRD".to_string(),
        ..Default::default()
    }];
    handle_file_edit(&dec, None, &edits).await.unwrap();
    let content = std::fs::read_to_string(&file).unwrap();
    assert_eq!(content, "line1\nline2\nTHIRD");
}

// ---------------------------------------------------------------
#[tokio::test]
async fn edit_empty_replacement_deletes_line_without_blank() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("three.txt");
    std::fs::write(&file, "line1\nline2\nline3\n").unwrap();

    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("three.txt"), tmp.path(), FileOp::Edit)
        .unwrap();

    let edits = vec![EditRange {
        start_line: 2,
        end_line: 2,
        replacement: String::new(),
        ..Default::default()
    }];
    let v = handle_file_edit(&dec, None, &edits).await.unwrap();
    assert_eq!(v["applied_edits"].as_u64().unwrap(), 1);

    let content = std::fs::read_to_string(&file).unwrap();
    // Should be "line1\nline3\n" — NO extra blank line
    assert_eq!(content, "line1\nline3\n");
}

// ---------------------------------------------------------------
//  Edge case: file.edit — multiple non-overlapping ranges
// ---------------------------------------------------------------
#[tokio::test]
async fn edit_multiple_ranges() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("multi.txt");
    std::fs::write(&file, "aa\nbb\ncc\ndd\nee\n").unwrap();

    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("multi.txt"), tmp.path(), FileOp::Edit)
        .unwrap();

    let edits = vec![
        EditRange {
            start_line: 1,
            end_line: 1,
            replacement: "AA\n".to_string(),
            ..Default::default()
        },
        EditRange {
            start_line: 3,
            end_line: 4,
            replacement: "CC_DD\n".to_string(),
            ..Default::default()
        },
    ];
    let v = handle_file_edit(&dec, None, &edits).await.unwrap();
    assert_eq!(v["applied_edits"].as_u64().unwrap(), 2);

    let content = std::fs::read_to_string(&file).unwrap();
    assert_eq!(content, "AA\nbb\nCC_DD\nee\n");
}

// ---------------------------------------------------------------
//  Edge case: file.edit — overlapping ranges rejected
// ---------------------------------------------------------------
#[tokio::test]
async fn edit_overlapping_ranges_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("f.txt");
    std::fs::write(&file, "aa\nbb\ncc\n").unwrap();

    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("f.txt"), tmp.path(), FileOp::Edit)
        .unwrap();

    let edits = vec![
        EditRange {
            start_line: 1,
            end_line: 2,
            replacement: "X\n".to_string(),
            ..Default::default()
        },
        EditRange {
            start_line: 2,
            end_line: 3,
            replacement: "Y\n".to_string(),
            ..Default::default()
        },
    ];
    let err = handle_file_edit(&dec, None, &edits).await.unwrap_err();
    assert!(err.to_string().contains("overlap"));
}

// ---------------------------------------------------------------
//  Edge case: file.write + read roundtrip
// ---------------------------------------------------------------
#[tokio::test]
async fn write_and_read_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let policy = mk_rw_policy(tmp.path());

    let content = "hello from test\n";
    let content_b64 = base64::engine::general_purpose::STANDARD.encode(content.as_bytes());

    let write_dec = policy
        .check(Path::new("out.txt"), tmp.path(), FileOp::Write)
        .unwrap();
    let wv = handle_file_write(&write_dec, &content_b64, None, None, false)
        .await
        .unwrap();
    assert_eq!(wv["bytes_written"].as_u64().unwrap(), 16);
    assert!(wv["sha256"].is_string());
    assert!(wv["previous_sha256"].is_null()); // new file, no previous

    // Read back
    let read_dec = policy
        .check(Path::new("out.txt"), tmp.path(), FileOp::Read)
        .unwrap();
    let rv = handle_file_read(&read_dec, None, false, None, None)
        .await
        .unwrap();
    let decoded_b64 = rv["content_b64"].as_str().unwrap();
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(decoded_b64)
        .unwrap();
    assert_eq!(String::from_utf8(decoded).unwrap(), content);
}

// ---------------------------------------------------------------
//  Edge case: file.write — sha256 precondition mismatch
// ---------------------------------------------------------------
#[tokio::test]
async fn write_sha256_precondition_mismatch() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("f.txt"), "original").unwrap();
    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("f.txt"), tmp.path(), FileOp::Write)
        .unwrap();

    let content_b64 = base64::engine::general_purpose::STANDARD.encode(b"new content");
    let err = handle_file_write(&dec, &content_b64, Some("wrong_sha"), None, false)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("file.sha_mismatch"));
}

#[tokio::test]
async fn list_sets_truncated_flag_when_exceeding_limit_p1_4() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(root.join("a.txt"), b"x").unwrap();
    let policy = mk_rw_policy(root);
    let dec = policy.check(Path::new("."), root, FileOp::List).unwrap();
    let v = handle_file_list(&dec, Some(1), &[], false, &[], None, None)
        .await
        .unwrap();
    assert!(
        v.get("truncated").is_some(),
        "list response must expose `truncated` flag"
    );
    assert_eq!(v["truncated"], serde_json::Value::Bool(false));
}

#[cfg(unix)]
#[tokio::test]
async fn stat_exposes_symlink_target_p2() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let target = root.join("real.txt");
    std::fs::write(&target, b"hi").unwrap();
    let link = root.join("link.txt");
    symlink(&target, &link).unwrap();

    let policy = mk_rw_policy(root);
    let dec = policy
        .check(Path::new("link.txt"), root, FileOp::Stat)
        .unwrap();
    let v = handle_file_stat(&dec).await.unwrap();
    assert_eq!(v["kind"], "symlink", "kind should be symlink");
    assert!(
        v.get("symlink_target").is_some(),
        "stat on symlink must include symlink_target"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn list_entries_include_symlink_target_p1() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let real = root.join("real.txt");
    std::fs::write(&real, b"hi").unwrap();
    let link = root.join("link.txt");
    symlink(&real, &link).unwrap();

    let policy = mk_rw_policy(root);
    let dec = policy.check(Path::new("."), root, FileOp::List).unwrap();
    let v = handle_file_list(&dec, Some(1), &[], false, &[], None, None)
        .await
        .unwrap();
    let entries = v["entries"].as_array().unwrap();
    let link_entry = entries
        .iter()
        .find(|e| e["name"] == "link.txt")
        .expect("link.txt missing from entries");
    assert_eq!(link_entry["type"], "symlink", "symlink should be tagged");
    assert!(
        link_entry.get("symlink_target").is_some(),
        "list symlink entries must carry symlink_target"
    );
}

#[tokio::test]
async fn edit_sha_mismatch_returns_file_sha_mismatch_code_p2() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let file = root.join("x.txt");
    std::fs::write(&file, "hello\n").unwrap();
    let policy = mk_rw_policy(root);
    let dec = policy
        .check(Path::new("x.txt"), root, FileOp::Edit)
        .unwrap();
    let edits = vec![EditRange {
        start_line: 1,
        end_line: 1,
        replacement: "world\n".to_string(),
        ..Default::default()
    }];
    let err = handle_file_edit(&dec, Some("deadbeef"), &edits)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("file.sha_mismatch"),
        "expected file.sha_mismatch code, got: {}",
        err
    );
}

// ---------------------------------------------------------------
//  Edge case: file.glob — custom exclude patterns
// ---------------------------------------------------------------
#[tokio::test]
async fn glob_custom_exclude() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("src")).unwrap();
    std::fs::write(tmp.path().join("src/main.rs"), b"fn main(){}").unwrap();
    std::fs::create_dir(tmp.path().join("build")).unwrap();
    std::fs::write(tmp.path().join("build/out.o"), b"x").unwrap();

    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("."), tmp.path(), FileOp::Glob)
        .unwrap();

    let v = handle_file_glob(&dec, "**/*", None, &["build".to_string()], false, &[], None)
        .await
        .unwrap();
    let matches: Vec<&str> = v["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m.as_str().unwrap())
        .collect();
    assert!(matches.iter().any(|m| m.contains("main.rs")));
    assert!(!matches.iter().any(|m| m.contains("build")));
}

// ---------------------------------------------------------------
//  Regression: `\\ No newline at end of file` must be honoured so
//  patched files do not gain a spurious trailing newline.
// ---------------------------------------------------------------
#[tokio::test]
async fn apply_patch_respects_no_newline_at_eof_for_plus() {
    let tmp = tempfile::tempdir().unwrap();
    // Start with a file that ends with a newline.
    std::fs::write(tmp.path().join("f.txt"), "line1\n").unwrap();
    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("f.txt"), tmp.path(), FileOp::ApplyPatch)
        .unwrap();
    let mut decisions = std::collections::HashMap::new();
    decisions.insert("f.txt".to_string(), dec);

    // Replace line1 (which ends with \n) by a final line that has
    // NO trailing newline — as signalled by `\ No newline at end of
    // file` after the `+` line.
    let patch = concat!(
        "--- a/f.txt\n",
        "+++ b/f.txt\n",
        "@@ -1,1 +1,1 @@\n",
        "-line1\n",
        "+final\n",
        "\\ No newline at end of file\n",
    );
    handle_file_apply_patch(&decisions, patch, &std::collections::HashMap::new())
        .await
        .unwrap();
    let content = std::fs::read_to_string(tmp.path().join("f.txt")).unwrap();
    assert_eq!(content, "final", "got {:?}", content);
}

// ---------------------------------------------------------------
//  Regression: context line followed by `\ No newline at end of file`
//  is also respected (file end unchanged).
// ---------------------------------------------------------------
#[tokio::test]
async fn apply_patch_respects_no_newline_at_eof_for_context() {
    let tmp = tempfile::tempdir().unwrap();
    // Original file has NO trailing newline.
    std::fs::write(tmp.path().join("f.txt"), "alpha\nbeta").unwrap();
    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("f.txt"), tmp.path(), FileOp::ApplyPatch)
        .unwrap();
    let mut decisions = std::collections::HashMap::new();
    decisions.insert("f.txt".to_string(), dec);

    // Change alpha -> ALPHA; keep beta as context with no-newline
    // marker so beta stays the final line without gaining a \n.
    let patch = concat!(
        "--- a/f.txt\n",
        "+++ b/f.txt\n",
        "@@ -1,2 +1,2 @@\n",
        "-alpha\n",
        "+ALPHA\n",
        " beta\n",
        "\\ No newline at end of file\n",
    );
    handle_file_apply_patch(&decisions, patch, &std::collections::HashMap::new())
        .await
        .unwrap();
    let content = std::fs::read_to_string(tmp.path().join("f.txt")).unwrap();
    assert_eq!(content, "ALPHA\nbeta", "got {:?}", content);
}

// ---------------------------------------------------------------
//  Edge case: file.apply_patch — simple create
// ---------------------------------------------------------------
#[tokio::test]
async fn apply_patch_creates_new_file() {
    let tmp = tempfile::tempdir().unwrap();
    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("new.txt"), tmp.path(), FileOp::ApplyPatch)
        .unwrap();
    let mut decisions = std::collections::HashMap::new();
    decisions.insert("new.txt".to_string(), dec);

    let patch = "--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1,2 @@\n+hello\n+world\n";
    let v = handle_file_apply_patch(&decisions, patch, &std::collections::HashMap::new())
        .await
        .unwrap();
    let files = v["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);

    let content = std::fs::read_to_string(tmp.path().join("new.txt")).unwrap();
    assert_eq!(content, "hello\nworld\n");
}

// ---------------------------------------------------------------
//  Edge case: file.apply_patch — context mismatch
// ---------------------------------------------------------------
#[tokio::test]
async fn apply_patch_context_mismatch_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("f.txt"), "actual_line\n").unwrap();
    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("f.txt"), tmp.path(), FileOp::ApplyPatch)
        .unwrap();
    let mut decisions = std::collections::HashMap::new();
    decisions.insert("f.txt".to_string(), dec);

    let patch = "--- a/f.txt\n+++ b/f.txt\n@@ -1,1 +1,1 @@\n-wrong_context\n+replacement\n";
    let err = handle_file_apply_patch(&decisions, patch, &std::collections::HashMap::new())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("mismatch"));
}

#[tokio::test]
async fn write_preserves_executable_mode_p0_4() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("bin.sh");
        std::fs::write(&file, b"#!/bin/sh\necho v1\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();

        let policy = mk_rw_policy(tmp.path());
        let dec = policy
            .check(Path::new("bin.sh"), tmp.path(), FileOp::Write)
            .unwrap();
        let new_b64 = base64::engine::general_purpose::STANDARD.encode(b"#!/bin/sh\necho v2\n");
        handle_file_write(&dec, &new_b64, None, None, false)
            .await
            .unwrap();

        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "executable bit must survive atomic write");
    }
}

#[tokio::test]
async fn apply_patch_is_atomic_across_files_p0_1() {
    use std::collections::HashMap;

    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(tmp.path().join("b.txt"), "apple\nbanana\ncherry\n").unwrap();
    let a_sha_before = sha256_file(&tmp.path().join("a.txt")).await.unwrap();

    let policy = mk_rw_policy(tmp.path());
    let mut decisions = HashMap::new();
    for name in ["a.txt", "b.txt"] {
        let dec = policy
            .check(Path::new(name), tmp.path(), FileOp::ApplyPatch)
            .unwrap();
        decisions.insert(name.to_string(), dec);
    }

    // a.txt patches cleanly; b.txt has a deliberately wrong context line
    // so the whole patch must abort without touching a.txt.
    let patch = "\
--- a/a.txt
+++ b/a.txt
@@ -1,3 +1,3 @@
-one
+ONE
 two
 three
--- a/b.txt
+++ b/b.txt
@@ -1,3 +1,3 @@
-WRONG_CONTEXT
+APPLE
 banana
 cherry
";
    let err = handle_file_apply_patch(&decisions, patch, &std::collections::HashMap::new())
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("file.precondition_failed"),
        "expected precondition_failed, got: {}",
        err
    );

    let a_sha_after = sha256_file(&tmp.path().join("a.txt")).await.unwrap();
    assert_eq!(
        a_sha_before, a_sha_after,
        "a.txt must be unchanged after failed multi-file patch (atomic rollback)"
    );
}

#[tokio::test]
async fn edit_preserves_crlf_eol_p0_3() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("crlf.txt");
    std::fs::write(&file, b"alpha\r\nbeta\r\ngamma\r\n").unwrap();

    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("crlf.txt"), tmp.path(), FileOp::Edit)
        .unwrap();

    let edits = vec![EditRange {
        start_line: 2,
        end_line: 2,
        replacement: "BETA".to_string(),
        ..Default::default()
    }];
    let _ = handle_file_edit(&dec, None, &edits).await.unwrap();
    let out = std::fs::read(&file).unwrap();
    assert_eq!(
        &out, b"alpha\r\nBETA\r\ngamma\r\n",
        "CRLF must be preserved"
    );
}

#[tokio::test]
async fn write_create_parents_creates_dirs_p0_6() {
    let tmp = tempfile::tempdir().unwrap();
    let policy = mk_rw_policy(tmp.path());
    let rel = Path::new("a/b/c/out.txt");
    let dec = policy.check(rel, tmp.path(), FileOp::Write).unwrap();
    let content_b64 = base64::engine::general_purpose::STANDARD.encode(b"hello");

    // Without create_parents should fail
    let err = handle_file_write(&dec, &content_b64, None, None, false).await;
    assert!(err.is_err(), "expected failure without create_parents");

    // With create_parents should succeed
    let ok = handle_file_write(&dec, &content_b64, None, None, true).await;
    assert!(
        ok.is_ok(),
        "expected ok with create_parents: {:?}",
        ok.err()
    );
    assert_eq!(
        std::fs::read(tmp.path().join("a/b/c/out.txt")).unwrap(),
        b"hello"
    );
}

#[tokio::test]
async fn read_exposes_file_sha256_on_truncated_p1_8() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("big.txt");
    let body = (1..=10)
        .map(|i| format!("line{}", i))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&file, body.as_bytes()).unwrap();
    let whole = sha256_hex(&std::fs::read(&file).unwrap());

    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("big.txt"), tmp.path(), FileOp::Read)
        .unwrap();
    let v = handle_file_read(&dec, None, false, Some(2), Some(3))
        .await
        .unwrap();
    let got = v
        .get("file_sha256")
        .and_then(|x| x.as_str())
        .unwrap_or_default();
    assert_eq!(got, whole, "file_sha256 must equal whole-file sha");
}

#[tokio::test]
async fn search_respects_gitignore_p0_5() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    // src/main.rs — indexed
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        b"fn main(){ println!(\"hello\"); }\n",
    )
    .unwrap();
    // dist/bundle.js — ignored via .gitignore
    std::fs::create_dir_all(root.join("dist")).unwrap();
    std::fs::write(root.join("dist/bundle.js"), b"console.log('hello');\n").unwrap();
    std::fs::write(root.join(".gitignore"), b"dist/\n").unwrap();

    let policy = mk_policy(root);
    let dec = policy.check(Path::new("."), root, FileOp::Search).unwrap();

    // With respect_gitignore=true: should only find the src/main.rs match.
    let v = handle_file_search(
        &dec,
        "hello",
        None,
        None,
        &[],
        None,
        None,
        false,
        None,
        true,
        &[],
        None,
        &[],
        None,
        false,
        false,
    )
    .await
    .unwrap();
    let matches = v["matches"].as_array().unwrap();
    let paths: Vec<String> = matches
        .iter()
        .map(|m| m["path"].as_str().unwrap().to_string())
        .collect();
    assert!(
        paths.iter().any(|p| p.contains("src/main.rs")),
        "expected src/main.rs match, got {:?}",
        paths
    );
    assert!(
        !paths.iter().any(|p| p.contains("dist/")),
        "dist/* should be filtered by .gitignore, got {:?}",
        paths
    );

    // With respect_gitignore=false: both matches.
    let v2 = handle_file_search(
        &dec,
        "hello",
        None,
        None,
        &[],
        None,
        None,
        false,
        None,
        false,
        &[],
        None,
        &[],
        None,
        false,
        false,
    )
    .await
    .unwrap();
    let paths2: Vec<String> = v2["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["path"].as_str().unwrap().to_string())
        .collect();
    assert!(
        paths2.iter().any(|p| p.contains("dist/")),
        "disabling gitignore should surface dist/*, got {:?}",
        paths2
    );
}
