use super::*;
use bifrost_core::file_access::{FileAccessPolicy, FileOp};

fn mk_policy(root: &Path) -> FileAccessPolicy {
    FileAccessPolicy::new_readonly("t", vec![root.to_path_buf()])
}

fn mk_rw_policy(root: &Path) -> FileAccessPolicy {
    FileAccessPolicy::new_read_write("t", vec![root.to_path_buf()])
}

// --- P1-3: multi-pattern OR search ---
#[tokio::test]
async fn search_multi_pattern_or_matches_either_p1_3() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("a.txt"),
        "alpha line\nbeta line\ngamma line\n",
    )
    .unwrap();
    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("."), tmp.path(), FileOp::Search)
        .unwrap();

    let patterns = vec!["alpha".to_string(), "gamma".to_string()];
    let v = handle_file_search(
        &dec,
        "alpha",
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
        &patterns,
        None,
        false,
        false,
    )
    .await
    .unwrap();
    let lines: Vec<u64> = v["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["line"].as_u64().unwrap())
        .collect();
    assert!(
        lines.contains(&1),
        "should match alpha on line 1: {:?}",
        lines
    );
    assert!(
        lines.contains(&3),
        "should match gamma on line 3: {:?}",
        lines
    );
    assert!(!lines.contains(&2), "must NOT match beta line: {:?}", lines);
}

// --- P1-3: fixed_strings treats regex metacharacters literally ---
#[tokio::test]
async fn search_fixed_strings_literal_match_p1_3() {
    let tmp = tempfile::tempdir().unwrap();
    // The literal text contains regex metacharacters; with fixed_strings
    // it must match the exact bytes, not be interpreted as a pattern.
    std::fs::write(tmp.path().join("a.txt"), "value = a.b(c)\nother\n").unwrap();
    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("."), tmp.path(), FileOp::Search)
        .unwrap();

    let patterns = vec!["a.b(c)".to_string()];
    let v = handle_file_search(
        &dec,
        "a.b(c)",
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
        &patterns,
        None,
        true,
        false,
    )
    .await
    .unwrap();
    let matches = v["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1, "literal must match exactly once");
    assert_eq!(matches[0]["line"].as_u64().unwrap(), 1);

    // Sanity: as a regex (fixed_strings=false), `a.b(c)` would also match
    // because `.` is wildcard — so prove the literal path rejects a near
    // miss that a regex would accept.
    std::fs::write(tmp.path().join("b.txt"), "aXb(c)\n").unwrap();
    let v2 = handle_file_search(
        &dec,
        "a.b(c)",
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
        &patterns,
        None,
        true,
        false,
    )
    .await
    .unwrap();
    let paths: Vec<String> = v2["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["path"].as_str().unwrap().to_string())
        .collect();
    assert!(
        !paths.iter().any(|p| p.contains("b.txt")),
        "literal search must not match aXb(c): {:?}",
        paths
    );
}

// --- P1-1: --around produces a joined snippet window ---
#[tokio::test]
async fn search_around_emits_snippet_p1_1() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), "L1\nL2\nNEEDLE\nL4\nL5\n").unwrap();
    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("."), tmp.path(), FileOp::Search)
        .unwrap();

    let patterns = vec!["NEEDLE".to_string()];
    let v = handle_file_search(
        &dec,
        "NEEDLE",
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
        &patterns,
        Some(1),
        false,
        false,
    )
    .await
    .unwrap();
    let matches = v["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1);
    let snippet = matches[0]["snippet"].as_str().expect("snippet present");
    // around=1 -> one line before + match + one line after.
    assert_eq!(snippet, "L2\nNEEDLE\nL4");
}

// ---------- P0-1 anchored edit ----------
#[tokio::test]
async fn edit_anchored_replaces_unique_occurrence() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, b"alpha\nbeta\ngamma\n").unwrap();
    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("a.txt"), tmp.path(), FileOp::Edit)
        .unwrap();
    let edits = vec![EditRange {
        start_line: 0,
        end_line: 0,
        replacement: String::new(),
        old_string: Some("beta".to_string()),
        new_string: Some("BETA".to_string()),
        expected_count: None,
    }];
    let v = handle_file_edit(&dec, None, &edits).await.unwrap();
    assert_eq!(v["applied_occurrences"].as_u64().unwrap(), 1);
    let got = std::fs::read_to_string(&file).unwrap();
    assert_eq!(got, "alpha\nBETA\ngamma\n");
}

#[tokio::test]
async fn edit_anchored_not_unique_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, b"x\nx\nx\n").unwrap();
    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("a.txt"), tmp.path(), FileOp::Edit)
        .unwrap();
    let edits = vec![EditRange {
        start_line: 0,
        end_line: 0,
        replacement: String::new(),
        old_string: Some("x".to_string()),
        new_string: Some("y".to_string()),
        expected_count: None, // defaults to 1, but 3 present
    }];
    let err = handle_file_edit(&dec, None, &edits).await.unwrap_err();
    assert!(err.to_string().contains("file.anchor_not_unique"));
    // File must be untouched.
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "x\nx\nx\n");
}

#[tokio::test]
async fn edit_anchored_not_found_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, b"hello\n").unwrap();
    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("a.txt"), tmp.path(), FileOp::Edit)
        .unwrap();
    let edits = vec![EditRange {
        start_line: 0,
        end_line: 0,
        replacement: String::new(),
        old_string: Some("nope".to_string()),
        new_string: Some("x".to_string()),
        expected_count: None,
    }];
    let err = handle_file_edit(&dec, None, &edits).await.unwrap_err();
    assert!(err.to_string().contains("file.anchor_not_found"));
}

// ---------- P0-3 read_many partial failure ----------
#[tokio::test]
async fn read_many_partial_failure() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("ok.txt"), b"hi\n").unwrap();
    let policy = mk_policy(tmp.path());
    let ok_dec = policy
        .check(Path::new("ok.txt"), tmp.path(), FileOp::Read)
        .unwrap();
    let items = vec![
        ("ok.txt".to_string(), Ok(ok_dec)),
        (
            "missing.txt".to_string(),
            Err("[file.not_found] missing.txt".to_string()),
        ),
    ];
    let v = handle_file_read_many(items, None, false).await.unwrap();
    assert_eq!(v["count"].as_u64().unwrap(), 2);
    assert_eq!(v["ok_count"].as_u64().unwrap(), 1);
    let files = v["files"].as_array().unwrap();
    // ok.txt succeeds, missing.txt carries an error but batch did not abort.
    let by_path = |p: &str| files.iter().find(|f| f["path"] == p).unwrap();
    assert_eq!(by_path("ok.txt")["ok"], serde_json::json!(true));
    assert_eq!(by_path("missing.txt")["ok"], serde_json::json!(false));
    assert!(by_path("missing.txt")["error"]
        .as_str()
        .unwrap()
        .contains("file.not_found"));
}
#[tokio::test]
async fn read_many_rejects_too_many_paths() {
    let items = (0..=MAX_READ_MANY_FILES)
        .map(|i| {
            (
                format!("file-{i}.txt"),
                Err("[file.not_found] missing".to_string()),
            )
        })
        .collect();

    let err = handle_file_read_many(items, None, false).await.unwrap_err();
    assert!(err.to_string().contains("file.invalid_args"));
    assert!(err.to_string().contains(&MAX_READ_MANY_FILES.to_string()));
}

#[tokio::test]
async fn read_many_rejects_too_many_total_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let file_a = tmp.path().join("a.bin");
    let file_b = tmp.path().join("b.bin");
    std::fs::write(&file_a, vec![b'a'; 8 * 1024 * 1024]).unwrap();
    std::fs::write(&file_b, vec![b'b'; 8 * 1024 * 1024 + 1]).unwrap();
    let policy = mk_policy(tmp.path());
    let mut dec_a = policy
        .check(Path::new("a.bin"), tmp.path(), FileOp::Read)
        .unwrap();
    dec_a.max_read_bytes = MAX_READ_MANY_TOTAL_BYTES + 1;
    let mut dec_b = policy
        .check(Path::new("b.bin"), tmp.path(), FileOp::Read)
        .unwrap();
    dec_b.max_read_bytes = MAX_READ_MANY_TOTAL_BYTES + 1;
    let items = vec![
        ("a.bin".to_string(), Ok(dec_a)),
        ("b.bin".to_string(), Ok(dec_b)),
    ];

    let err = handle_file_read_many(items, Some(MAX_READ_MANY_TOTAL_BYTES + 1), true)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("file.size_too_large"));
}

// ---------- P1-2 patch rename ----------
#[tokio::test]
async fn apply_patch_rename_only() {
    use std::collections::HashMap;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("from.txt"), b"content\n").unwrap();
    let policy = mk_rw_policy(tmp.path());
    let mut decisions = HashMap::new();
    decisions.insert(
        "from.txt".to_string(),
        policy
            .check(Path::new("from.txt"), tmp.path(), FileOp::Move)
            .unwrap(),
    );
    decisions.insert(
        "to.txt".to_string(),
        policy
            .check(Path::new("to.txt"), tmp.path(), FileOp::Move)
            .unwrap(),
    );
    let patch = concat!(
        "diff --git a/from.txt b/to.txt\n",
        "similarity index 100%\n",
        "rename from from.txt\n",
        "rename to to.txt\n",
    );
    let v = handle_file_apply_patch(&decisions, patch, &HashMap::new())
        .await
        .unwrap();
    assert_eq!(v["files"].as_array().unwrap().len(), 1);
    assert!(!tmp.path().join("from.txt").exists());
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("to.txt")).unwrap(),
        "content\n"
    );
}
#[tokio::test]
async fn apply_patch_rename_only_rejects_stale_source_base_sha() {
    use std::collections::HashMap;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("from.txt"), b"content\n").unwrap();
    let policy = mk_rw_policy(tmp.path());
    let mut decisions = HashMap::new();
    decisions.insert(
        "from.txt".to_string(),
        policy
            .check(Path::new("from.txt"), tmp.path(), FileOp::Move)
            .unwrap(),
    );
    decisions.insert(
        "to.txt".to_string(),
        policy
            .check(Path::new("to.txt"), tmp.path(), FileOp::Move)
            .unwrap(),
    );
    let patch = concat!(
        "diff --git a/from.txt b/to.txt\n",
        "similarity index 100%\n",
        "rename from from.txt\n",
        "rename to to.txt\n",
    );
    let mut base = HashMap::new();
    base.insert("from.txt".to_string(), "deadbeef".repeat(8));

    let err = handle_file_apply_patch(&decisions, patch, &base)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("file.sha_mismatch"));
    assert!(tmp.path().join("from.txt").exists());
    assert!(!tmp.path().join("to.txt").exists());
}

#[tokio::test]
async fn apply_patch_rename_only_rechecks_overwrite_at_commit() {
    use std::collections::HashMap;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("from.txt"), b"content\n").unwrap();
    let policy = mk_rw_policy(tmp.path());
    let mut decisions = HashMap::new();
    decisions.insert(
        "from.txt".to_string(),
        policy
            .check(Path::new("from.txt"), tmp.path(), FileOp::Move)
            .unwrap(),
    );
    let mut to_dec = policy
        .check(Path::new("to.txt"), tmp.path(), FileOp::Move)
        .unwrap();
    to_dec.allow_overwrite = false;
    let to_path = to_dec.path.clone();
    decisions.insert("to.txt".to_string(), to_dec);
    let mut existing_dec = policy
        .check(Path::new("existing.txt"), tmp.path(), FileOp::ApplyPatch)
        .unwrap();
    existing_dec.path = to_path;
    decisions.insert("existing.txt".to_string(), existing_dec);
    let patch = concat!(
        "--- /dev/null\n",
        "+++ b/existing.txt\n",
        "@@ -0,0 +1 @@\n",
        "+created first\n",
        "diff --git a/from.txt b/to.txt\n",
        "similarity index 100%\n",
        "rename from from.txt\n",
        "rename to to.txt\n",
    );

    let err = handle_file_apply_patch(&decisions, patch, &HashMap::new())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("file.precondition_failed"));
    assert!(tmp.path().join("from.txt").exists());
    assert!(!tmp.path().join("to.txt").exists());
}

// ---------- P1-2 patch copy ----------
#[tokio::test]
async fn apply_patch_copy_only() {
    use std::collections::HashMap;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("orig.txt"), b"dup-me\n").unwrap();
    let policy = mk_rw_policy(tmp.path());
    let mut decisions = HashMap::new();
    decisions.insert(
        "orig.txt".to_string(),
        policy
            .check(Path::new("orig.txt"), tmp.path(), FileOp::Read)
            .unwrap(),
    );
    decisions.insert(
        "dup.txt".to_string(),
        policy
            .check(Path::new("dup.txt"), tmp.path(), FileOp::Write)
            .unwrap(),
    );
    let patch = concat!(
        "diff --git a/orig.txt b/dup.txt\n",
        "similarity index 100%\n",
        "copy from orig.txt\n",
        "copy to dup.txt\n",
    );
    let v = handle_file_apply_patch(&decisions, patch, &HashMap::new())
        .await
        .unwrap();
    assert_eq!(v["files"].as_array().unwrap().len(), 1);
    // Source remains, dest is an identical copy.
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("orig.txt")).unwrap(),
        "dup-me\n"
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("dup.txt")).unwrap(),
        "dup-me\n"
    );
}
#[tokio::test]
async fn apply_patch_copy_only_rejects_stale_source_base_sha() {
    use std::collections::HashMap;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("orig.txt"), b"dup-me\n").unwrap();
    let policy = mk_rw_policy(tmp.path());
    let mut decisions = HashMap::new();
    decisions.insert(
        "orig.txt".to_string(),
        policy
            .check(Path::new("orig.txt"), tmp.path(), FileOp::Read)
            .unwrap(),
    );
    decisions.insert(
        "dup.txt".to_string(),
        policy
            .check(Path::new("dup.txt"), tmp.path(), FileOp::Write)
            .unwrap(),
    );
    let patch = concat!(
        "diff --git a/orig.txt b/dup.txt\n",
        "similarity index 100%\n",
        "copy from orig.txt\n",
        "copy to dup.txt\n",
    );
    let mut base = HashMap::new();
    base.insert("orig.txt".to_string(), "deadbeef".repeat(8));

    let err = handle_file_apply_patch(&decisions, patch, &base)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("file.sha_mismatch"));
    assert!(tmp.path().join("orig.txt").exists());
    assert!(!tmp.path().join("dup.txt").exists());
}

#[tokio::test]
async fn move_rejects_stale_source_base_sha() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("from.txt"), b"content\n").unwrap();
    let policy = mk_rw_policy(tmp.path());
    let from_dec = policy
        .check(Path::new("from.txt"), tmp.path(), FileOp::Move)
        .unwrap();
    let to_dec = policy
        .check(Path::new("to.txt"), tmp.path(), FileOp::Move)
        .unwrap();

    let err = handle_file_move(&from_dec, &to_dec, Some(&"deadbeef".repeat(8)), None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("file.sha_mismatch"));
    assert!(tmp.path().join("from.txt").exists());
    assert!(!tmp.path().join("to.txt").exists());
}

#[tokio::test]
async fn move_respects_destination_overwrite_override() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("from.txt"), b"new\n").unwrap();
    std::fs::write(tmp.path().join("to.txt"), b"old\n").unwrap();
    let policy = mk_rw_policy(tmp.path());
    let from_dec = policy
        .check(Path::new("from.txt"), tmp.path(), FileOp::Move)
        .unwrap();
    let to_dec = policy
        .check(Path::new("to.txt"), tmp.path(), FileOp::Move)
        .unwrap();

    let err = handle_file_move(&from_dec, &to_dec, None, Some(false))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("file.precondition_failed"));
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("from.txt")).unwrap(),
        "new\n"
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("to.txt")).unwrap(),
        "old\n"
    );
}

#[tokio::test]
async fn search_respects_policy_denies() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("secrets")).unwrap();
    std::fs::write(tmp.path().join("secrets/api.key"), "SECRET_TOKEN=xyz\n").unwrap();
    std::fs::write(tmp.path().join("notes.txt"), "SECRET_TOKEN=visible\n").unwrap();

    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("."), tmp.path(), FileOp::Search)
        .unwrap();

    // Without denies: both files match.
    let v_all = handle_file_search(
        &dec,
        "SECRET_TOKEN",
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
    let all_paths: Vec<String> = v_all["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["path"].as_str().unwrap().to_string())
        .collect();
    assert!(all_paths.iter().any(|p| p.contains("api.key")));

    // With denies on **/*.key: only notes.txt should surface.
    let denies = vec!["**/*.key".to_string()];
    let v = handle_file_search(
        &dec,
        "SECRET_TOKEN",
        None,
        None,
        &[],
        None,
        None,
        false,
        None,
        false,
        &denies,
        None,
        &[],
        None,
        false,
        false,
    )
    .await
    .unwrap();
    let paths: Vec<String> = v["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["path"].as_str().unwrap().to_string())
        .collect();
    assert!(
        !paths.iter().any(|p| p.contains("api.key")),
        "denies should filter out api.key, got {:?}",
        paths
    );
    assert!(
        paths.iter().any(|p| p.contains("notes.txt")),
        "denies should still surface notes.txt, got {:?}",
        paths
    );
}

// ---------------------------------------------------------------
//  P0-2: parse_patch — git extended headers
// ---------------------------------------------------------------

#[test]
fn parse_patch_handles_diff_git_wrapper() {
    let patch = concat!(
        "diff --git a/f.txt b/f.txt\n",
        "index 0000001..0000002 100644\n",
        "--- a/f.txt\n",
        "+++ b/f.txt\n",
        "@@ -1 +1 @@\n",
        "-old\n",
        "+new\n",
    );
    let entries = parse_patch(patch).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].old_path, "f.txt");
    assert_eq!(entries[0].new_path, "f.txt");
    assert!(matches!(entries[0].kind, PatchKind::Modify));
    assert!(entries[0].body.starts_with("@@ "));
}

#[test]
fn parse_patch_classifies_new_file_mode_as_create() {
    let patch = concat!(
        "diff --git a/new.txt b/new.txt\n",
        "new file mode 100644\n",
        "index 0000000..abc1234\n",
        "--- /dev/null\n",
        "+++ b/new.txt\n",
        "@@ -0,0 +1 @@\n",
        "+hi\n",
    );
    let entries = parse_patch(patch).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(matches!(entries[0].kind, PatchKind::Create));
    assert_eq!(entries[0].new_path, "new.txt");
}

#[test]
fn parse_patch_classifies_deleted_file_mode_as_delete() {
    let patch = concat!(
        "diff --git a/gone.txt b/gone.txt\n",
        "deleted file mode 100644\n",
        "--- a/gone.txt\n",
        "+++ /dev/null\n",
        "@@ -1 +0,0 @@\n",
        "-bye\n",
    );
    let entries = parse_patch(patch).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(matches!(entries[0].kind, PatchKind::Delete));
    assert_eq!(entries[0].decision_key(), "gone.txt");
}

#[test]
fn parse_patch_rename_only_is_classified() {
    let patch = concat!(
        "diff --git a/from.txt b/to.txt\n",
        "similarity index 100%\n",
        "rename from from.txt\n",
        "rename to to.txt\n",
    );
    let entries = parse_patch(patch).unwrap();
    assert_eq!(entries.len(), 1);
    match &entries[0].kind {
        PatchKind::RenameOnly { from, to } => {
            assert_eq!(from, "from.txt");
            assert_eq!(to, "to.txt");
        }
        other => panic!("expected RenameOnly, got {:?}", other),
    }
}

#[test]
fn parse_patch_copy_only_is_classified() {
    let patch = concat!(
        "diff --git a/orig.txt b/dup.txt\n",
        "similarity index 100%\n",
        "copy from orig.txt\n",
        "copy to dup.txt\n",
    );
    let entries = parse_patch(patch).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(matches!(entries[0].kind, PatchKind::CopyOnly { .. }));
}

#[test]
fn parse_patch_mode_only_is_classified() {
    let patch = concat!(
        "diff --git a/run.sh b/run.sh\n",
        "old mode 100644\n",
        "new mode 100755\n",
    );
    let entries = parse_patch(patch).unwrap();
    assert_eq!(entries.len(), 1);
    match &entries[0].kind {
        PatchKind::ModeOnly { path } => assert_eq!(path, "run.sh"),
        other => panic!("expected ModeOnly, got {:?}", other),
    }
}

#[test]
fn parse_patch_binary_patch_is_classified() {
    let patch = concat!(
        "diff --git a/img.png b/img.png\n",
        "index 1111..2222 100644\n",
        "Binary files a/img.png and b/img.png differ\n",
    );
    let entries = parse_patch(patch).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(matches!(entries[0].kind, PatchKind::Binary { .. }));
}

#[test]
fn parse_patch_multi_file_mixed() {
    let patch = concat!(
        "diff --git a/a.txt b/a.txt\n",
        "--- a/a.txt\n",
        "+++ b/a.txt\n",
        "@@ -1 +1 @@\n",
        "-x\n",
        "+y\n",
        "diff --git a/b.txt b/b.txt\n",
        "new file mode 100644\n",
        "--- /dev/null\n",
        "+++ b/b.txt\n",
        "@@ -0,0 +1 @@\n",
        "+new\n",
    );
    let entries = parse_patch(patch).unwrap();
    assert_eq!(entries.len(), 2);
    assert!(matches!(entries[0].kind, PatchKind::Modify));
    assert!(matches!(entries[1].kind, PatchKind::Create));
}

#[tokio::test]
async fn apply_patch_rejects_binary_with_clear_code() {
    let tmp = tempfile::tempdir().unwrap();
    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("img.png"), tmp.path(), FileOp::ApplyPatch)
        .unwrap();
    let mut decisions = std::collections::HashMap::new();
    decisions.insert("img.png".to_string(), dec);
    let patch = concat!(
        "diff --git a/img.png b/img.png\n",
        "Binary files a/img.png and b/img.png differ\n",
    );
    let err = handle_file_apply_patch(&decisions, patch, &std::collections::HashMap::new())
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("file.binary_patch_unsupported"), "got {}", msg);
}

#[tokio::test]
async fn apply_patch_rejects_rename_only_with_clear_code() {
    // P1-2: rename-only diffs are now SUPPORTED (previously rejected).
    // This verifies the rename is applied end-to-end when both endpoints
    // carry policy decisions keyed on the patch's from/to paths.
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("from.txt"), b"payload\n").unwrap();
    let pol = bifrost_core::file_access::FileAccessPolicy::new_read_write(
        "t".to_string(),
        vec![tmp.path().to_path_buf()],
    );
    let d_from = pol
        .check(Path::new("from.txt"), tmp.path(), FileOp::Move)
        .unwrap();
    let d_to = pol
        .check(Path::new("to.txt"), tmp.path(), FileOp::Move)
        .unwrap();
    let mut decisions = std::collections::HashMap::new();
    decisions.insert("from.txt".to_string(), d_from);
    decisions.insert("to.txt".to_string(), d_to);
    let patch = concat!(
        "diff --git a/from.txt b/to.txt\n",
        "similarity index 100%\n",
        "rename from from.txt\n",
        "rename to to.txt\n",
    );
    handle_file_apply_patch(&decisions, patch, &std::collections::HashMap::new())
        .await
        .unwrap();
    assert!(
        !tmp.path().join("from.txt").exists(),
        "source should be gone"
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("to.txt")).unwrap(),
        "payload\n"
    );
}

#[tokio::test]
async fn apply_patch_still_works_with_diff_git_wrapper() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("f.txt"), "old\n").unwrap();
    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("f.txt"), tmp.path(), FileOp::ApplyPatch)
        .unwrap();
    let mut decisions = std::collections::HashMap::new();
    decisions.insert("f.txt".to_string(), dec);
    let patch = concat!(
        "diff --git a/f.txt b/f.txt\n",
        "index 0000001..0000002 100644\n",
        "--- a/f.txt\n",
        "+++ b/f.txt\n",
        "@@ -1 +1 @@\n",
        "-old\n",
        "+new\n",
    );
    handle_file_apply_patch(&decisions, patch, &std::collections::HashMap::new())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("f.txt")).unwrap(),
        "new\n"
    );
}

// ---- P1-5 / P1-6: move/delete optimistic lock (base_sha256/if_match_sha256) ----

#[tokio::test]
async fn move_accepts_matching_base_sha_p1_5() {
    let tmp = tempfile::tempdir().unwrap();
    let from = tmp.path().join("a.txt");
    let to = tmp.path().join("b.txt");
    std::fs::write(&from, b"hello").unwrap();
    let sha = crate::file_ops::sha256_hex(b"hello");

    let pol = bifrost_core::file_access::FileAccessPolicy::new_read_write(
        "t".to_string(),
        vec![tmp.path().to_path_buf()],
    );
    let d_from = pol
        .check(Path::new("a.txt"), tmp.path(), FileOp::Move)
        .unwrap();
    let d_to = pol
        .check(Path::new("b.txt"), tmp.path(), FileOp::Move)
        .unwrap();
    let out = handle_file_move(&d_from, &d_to, Some(&sha), None)
        .await
        .unwrap();
    assert!(out["from"].as_str().unwrap().ends_with("a.txt"));
    assert!(to.exists());
    assert!(!from.exists());
}

#[tokio::test]
async fn move_rejects_base_sha_mismatch_p1_5() {
    let tmp = tempfile::tempdir().unwrap();
    let from = tmp.path().join("a.txt");
    let to = tmp.path().join("b.txt");
    std::fs::write(&from, b"hello").unwrap();
    let bogus = "0".repeat(64);
    let pol = bifrost_core::file_access::FileAccessPolicy::new_read_write(
        "t".to_string(),
        vec![tmp.path().to_path_buf()],
    );
    let d_from = pol
        .check(Path::new("a.txt"), tmp.path(), FileOp::Move)
        .unwrap();
    let d_to = pol
        .check(Path::new("b.txt"), tmp.path(), FileOp::Move)
        .unwrap();
    let err = handle_file_move(&d_from, &d_to, Some(&bogus), None)
        .await
        .err()
        .unwrap();
    assert!(
        err.to_string().contains("[file.sha_mismatch]"),
        "expected sha_mismatch, got {}",
        err
    );
    // Source must be unchanged on mismatch.
    assert!(from.exists(), "source file must survive rejected move");
    assert!(!to.exists());
}

#[tokio::test]
async fn move_rejects_base_sha_for_directory_p1_5() {
    let tmp = tempfile::tempdir().unwrap();
    let from = tmp.path().join("dir_a");
    let _to = tmp.path().join("dir_b");
    std::fs::create_dir(&from).unwrap();
    let pol = bifrost_core::file_access::FileAccessPolicy::new_read_write(
        "t".to_string(),
        vec![tmp.path().to_path_buf()],
    );
    let d_from = pol
        .check(Path::new("dir_a"), tmp.path(), FileOp::Move)
        .unwrap();
    let d_to = pol
        .check(Path::new("dir_b"), tmp.path(), FileOp::Move)
        .unwrap();
    let err = handle_file_move(&d_from, &d_to, Some(&"0".repeat(64)), None)
        .await
        .err()
        .unwrap();
    assert!(
        err.to_string().contains("[file.sha_mismatch]"),
        "directory move with base_sha256 must reject, got {}",
        err
    );
}

#[tokio::test]
async fn delete_accepts_matching_if_match_p1_6() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("a.txt");
    std::fs::write(&p, b"bye").unwrap();
    let sha = crate::file_ops::sha256_hex(b"bye");
    let pol = bifrost_core::file_access::FileAccessPolicy::new_read_write(
        "t".to_string(),
        vec![tmp.path().to_path_buf()],
    );
    let d = pol
        .check(Path::new("a.txt"), tmp.path(), FileOp::Delete)
        .unwrap();
    let out = handle_file_delete(&d, false, Some(&sha)).await.unwrap();
    assert_eq!(out["deleted"], serde_json::Value::Bool(true));
    assert!(!p.exists());
}

#[tokio::test]
async fn delete_rejects_if_match_mismatch_p1_6() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("a.txt");
    std::fs::write(&p, b"bye").unwrap();
    let pol = bifrost_core::file_access::FileAccessPolicy::new_read_write(
        "t".to_string(),
        vec![tmp.path().to_path_buf()],
    );
    let d = pol
        .check(Path::new("a.txt"), tmp.path(), FileOp::Delete)
        .unwrap();
    let err = handle_file_delete(&d, false, Some(&"1".repeat(64)))
        .await
        .err()
        .unwrap();
    assert!(
        err.to_string().contains("[file.sha_mismatch]"),
        "expected sha_mismatch, got {}",
        err
    );
    // File must survive.
    assert!(p.exists(), "file must survive rejected delete");
}

#[tokio::test]
async fn delete_skips_sha_check_for_directory_p1_6() {
    // Directory deletion never computes a sha; a bogus if_match_sha256
    // is silently ignored for dirs (a single sha is undefined for a
    // multi-file target). The recursive + allow_recursive_delete flags
    // remain the authoritative protection for directories.
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("sub");
    std::fs::create_dir(&p).unwrap();
    let mut pol = bifrost_core::file_access::FileAccessPolicy::new_read_write(
        "t".to_string(),
        vec![tmp.path().to_path_buf()],
    );
    pol.allow_recursive_delete = true;
    let d = pol
        .check(Path::new("sub"), tmp.path(), FileOp::Delete)
        .unwrap();
    let _ = handle_file_delete(&d, false, Some(&"2".repeat(64)))
        .await
        .unwrap();
    assert!(!p.exists());
}

// ===============================================================
//  E2E coverage for the P0/P1 hardening batch
// ===============================================================

// --- P1-17: list/glob enforce deny rules per-entry ---
#[tokio::test]
async fn list_filters_denied_entries_p1_17() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("ok.txt"), b"x").unwrap();
    std::fs::create_dir(tmp.path().join(".ssh")).unwrap();
    std::fs::write(tmp.path().join(".ssh/id_rsa"), b"SECRET").unwrap();
    std::fs::write(tmp.path().join(".env"), b"TOKEN=1").unwrap();

    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("."), tmp.path(), FileOp::List)
        .unwrap();
    let denies = vec!["**/.ssh/**".to_string(), "**/.env".to_string()];
    let v = handle_file_list(&dec, Some(3), &[], false, &denies, None, None)
        .await
        .unwrap();
    let names: Vec<String> = v["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap_or_default().to_string())
        .collect();
    assert!(names.iter().any(|p| p.contains("ok.txt")));
    assert!(
        !names.iter().any(|p| p.contains("id_rsa")),
        "denied ssh key must not leak via list: {:?}",
        names
    );
    assert!(
        !names.iter().any(|p| p.ends_with(".env")),
        "denied env file must not leak via list: {:?}",
        names
    );
}

#[tokio::test]
async fn glob_filters_denied_entries_p1_17() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("src")).unwrap();
    std::fs::write(tmp.path().join("src/main.rs"), b"fn main(){}").unwrap();
    std::fs::create_dir(tmp.path().join("secrets")).unwrap();
    std::fs::write(tmp.path().join("secrets/key.pem"), b"PRIV").unwrap();

    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("."), tmp.path(), FileOp::Glob)
        .unwrap();
    let denies = vec!["**/*.pem".to_string()];
    let v = handle_file_glob(&dec, "**/*", None, &[], false, &denies, None)
        .await
        .unwrap();
    let matches: Vec<&str> = v["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m.as_str().unwrap())
        .collect();
    assert!(matches.iter().any(|m| m.contains("main.rs")));
    assert!(
        !matches.iter().any(|m| m.contains("key.pem")),
        "denied pem must not leak via glob: {:?}",
        matches
    );
}

#[cfg(unix)]
#[tokio::test]
async fn glob_does_not_follow_symlink_outside_root() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("inside.txt"), b"ok").unwrap();
    std::fs::write(outside.path().join("secret.txt"), b"secret").unwrap();
    std::os::unix::fs::symlink(outside.path(), tmp.path().join("outside-link")).unwrap();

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
    assert!(matches.contains(&"inside.txt"));
    assert!(
        !matches
            .iter()
            .any(|m| m.contains("secret.txt") || m.contains("outside-link")),
        "glob must not leak outside symlink paths: {:?}",
        matches
    );
}

// --- P1-19: pagination cursor for traversal ops ---
#[tokio::test]
async fn list_pagination_cursor_walks_all_entries_p1_19() {
    let tmp = tempfile::tempdir().unwrap();
    for i in 0..5 {
        std::fs::write(tmp.path().join(format!("f{i}.txt")), b"x").unwrap();
    }
    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("."), tmp.path(), FileOp::List)
        .unwrap();

    // page 1: limit 2
    let p1 = handle_file_list(&dec, Some(1), &[], false, &[], Some(2), None)
        .await
        .unwrap();
    assert_eq!(p1["entries"].as_array().unwrap().len(), 2);
    assert!(p1["truncated"].as_bool().unwrap());
    let c1 = p1["next_cursor"].as_u64().expect("page1 next_cursor");
    assert_eq!(c1, 2);

    // page 2
    let p2 = handle_file_list(&dec, Some(1), &[], false, &[], Some(2), Some(c1))
        .await
        .unwrap();
    assert_eq!(p2["entries"].as_array().unwrap().len(), 2);
    let c2 = p2["next_cursor"].as_u64().expect("page2 next_cursor");
    assert_eq!(c2, 4);

    // page 3: last entry, no more cursor
    let p3 = handle_file_list(&dec, Some(1), &[], false, &[], Some(2), Some(c2))
        .await
        .unwrap();
    assert_eq!(p3["entries"].as_array().unwrap().len(), 1);
    assert!(p3.get("next_cursor").map(|c| c.is_null()).unwrap_or(true));
}

#[tokio::test]
async fn glob_pagination_cursor_is_deterministic_p1_19() {
    let tmp = tempfile::tempdir().unwrap();
    for i in 0..4 {
        std::fs::write(tmp.path().join(format!("a{i}.log")), b"x").unwrap();
    }
    let policy = mk_policy(tmp.path());
    let dec = policy
        .check(Path::new("."), tmp.path(), FileOp::Glob)
        .unwrap();

    let p1 = handle_file_glob(&dec, "**/*.log", Some(2), &[], false, &[], None)
        .await
        .unwrap();
    let m1: Vec<String> = p1["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m.as_str().unwrap().to_string())
        .collect();
    assert_eq!(m1.len(), 2);
    let c1 = p1["next_cursor"].as_u64().expect("glob next_cursor");

    let p2 = handle_file_glob(&dec, "**/*.log", Some(2), &[], false, &[], Some(c1))
        .await
        .unwrap();
    let m2: Vec<String> = p2["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m.as_str().unwrap().to_string())
        .collect();
    assert_eq!(m2.len(), 2);
    // pages must not overlap (deterministic sort + offset slicing)
    for m in &m2 {
        assert!(!m1.contains(m), "page overlap: {} in both", m);
    }
}

// --- P0-1: apply_patch per-file base_sha256 optimistic lock ---
#[tokio::test]
async fn apply_patch_rejects_stale_base_sha_p0_1() {
    use std::collections::HashMap;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();

    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("a.txt"), tmp.path(), FileOp::ApplyPatch)
        .unwrap();
    let mut decisions = HashMap::new();
    decisions.insert("a.txt".to_string(), dec);

    let patch = "--- a/a.txt\n+++ b/a.txt\n@@ -1,3 +1,3 @@\n-one\n+ONE\n two\n three\n";

    // Wrong base sha -> must be rejected before any write.
    let mut base = HashMap::new();
    base.insert("a.txt".to_string(), "deadbeef".repeat(8));
    let err = handle_file_apply_patch(&decisions, patch, &base)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("file.sha_mismatch") || err.to_string().contains("mismatch"),
        "expected sha mismatch, got: {}",
        err
    );
    let still = std::fs::read_to_string(tmp.path().join("a.txt")).unwrap();
    assert_eq!(
        still, "one\ntwo\nthree\n",
        "file must be untouched on stale base"
    );
}

#[tokio::test]
async fn apply_patch_accepts_matching_base_sha_p0_1() {
    use std::collections::HashMap;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
    let good = sha256_file(&tmp.path().join("a.txt")).await.unwrap();

    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("a.txt"), tmp.path(), FileOp::ApplyPatch)
        .unwrap();
    let mut decisions = HashMap::new();
    decisions.insert("a.txt".to_string(), dec);

    let patch = "--- a/a.txt\n+++ b/a.txt\n@@ -1,3 +1,3 @@\n-one\n+ONE\n two\n three\n";
    let mut base = HashMap::new();
    base.insert("a.txt".to_string(), good);
    handle_file_apply_patch(&decisions, patch, &base)
        .await
        .unwrap();
    let out = std::fs::read_to_string(tmp.path().join("a.txt")).unwrap();
    assert_eq!(out, "ONE\ntwo\nthree\n");
}

// --- P1-20: patch_target_paths surfaces every touched file for audit ---
#[test]
fn patch_target_paths_lists_all_targets_p1_20() {
    let patch = "\
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,1 +1,1 @@
-x
+y
--- /dev/null
+++ b/src/new.rs
@@ -0,0 +1,1 @@
+z
";
    let mut paths = patch_target_paths(patch);
    paths.sort();
    assert_eq!(
        paths,
        vec!["src/a.rs".to_string(), "src/new.rs".to_string()]
    );
}

// --- P1-18: structured io error codes ---
#[tokio::test]
async fn mkdir_existing_yields_already_exists_code_p1_18() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("d")).unwrap();
    let policy = mk_rw_policy(tmp.path());
    let dec = policy
        .check(Path::new("d"), tmp.path(), FileOp::Mkdir)
        .unwrap();
    let err = handle_file_mkdir(&dec, false).await.unwrap_err();
    assert!(
        err.to_string().contains("file.already_exists"),
        "expected file.already_exists, got: {}",
        err
    );
}

// --- paginate() unit semantics ---
#[test]
fn paginate_helper_offsets_and_terminates() {
    let items: Vec<u32> = (0..5).collect();
    let (p1, n1) = paginate(items.clone(), None, 2);
    assert_eq!(p1, vec![0, 1]);
    assert_eq!(n1, Some(2));
    let (p2, n2) = paginate(items.clone(), Some(2), 2);
    assert_eq!(p2, vec![2, 3]);
    assert_eq!(n2, Some(4));
    let (p3, n3) = paginate(items.clone(), Some(4), 2);
    assert_eq!(p3, vec![4]);
    assert_eq!(n3, None);
    // cursor past end -> empty, no next
    let (p4, n4) = paginate(items.clone(), Some(99), 2);
    assert!(p4.is_empty());
    assert_eq!(n4, None);
    // limit 0 -> all, no next
    let (p5, n5) = paginate(items, None, 0);
    assert_eq!(p5.len(), 5);
    assert_eq!(n5, None);
}
