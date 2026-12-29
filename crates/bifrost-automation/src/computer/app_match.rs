//! Prioritized application and window name/bundle-ID matching.
//!
//! Enforces strict precedence so short names such as `Code` never false-match
//! unrelated applications via mid-word substrings (e.g. `com.openai.codex`).
//!
//! Precedence (lowest numeric rank wins):
//! 1. `ExactBundleId`: case-insensitive exact match on bundle ID.
//! 2. `ExactName`: case-insensitive exact match on app / localized name or executable name.
//! 3. `ExactToken`: exact word token in app/executable name, exact `.`/`-`/`_`-delimited
//!    bundle ID segment, or dot-boundary bundle ID prefix (e.g. `com.microsoft.edgemac`).
//! 4. `NamePrefix`: word-boundary prefix match on app/executable name only (never mid-word
//!    and never on bundle ID segments).

use super::WindowSummary;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum AppMatchRank {
    ExactBundleId = 0,
    ExactName = 1,
    ExactToken = 2,
    NamePrefix = 3,
}

fn normalize(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

fn strip_app_suffix(name: &str) -> &str {
    name.strip_suffix(".app").unwrap_or(name)
}

fn is_word_boundary_prefix(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || !haystack.starts_with(needle) {
        return false;
    }
    match haystack[needle.len()..].chars().next() {
        None => true,
        Some(next) => !next.is_alphanumeric(),
    }
}

fn has_exact_word_token(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    haystack
        .split(|c: char| !c.is_alphanumeric())
        .any(|tok| !tok.is_empty() && tok == needle)
}

fn has_exact_bundle_segment_or_dot_prefix(bundle: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    if bundle.starts_with(needle)
        && bundle[needle.len()..]
            .chars()
            .next()
            .is_some_and(|c| c == '.')
    {
        return true;
    }
    bundle
        .split(['.', '-', '_'])
        .any(|seg| !seg.is_empty() && seg == needle)
}

/// Scores how well an explicit `bundle_id` filter matches a candidate `bundle_id`.
pub(crate) fn match_bundle_filter_rank(
    bundle_filter: &str,
    candidate_bundle: Option<&str>,
) -> Option<AppMatchRank> {
    let needle = normalize(bundle_filter);
    if needle.is_empty() {
        return None;
    }
    let bundle = candidate_bundle.map(normalize).filter(|s| !s.is_empty())?;
    if bundle == needle {
        return Some(AppMatchRank::ExactBundleId);
    }
    if has_exact_bundle_segment_or_dot_prefix(&bundle, &needle) {
        return Some(AppMatchRank::ExactToken);
    }
    None
}

/// Scores how well a user-supplied `--app` selector matches a candidate application
/// identified by display/localized name, bundle ID, and optional executable name.
pub(crate) fn match_app_rank(
    query: &str,
    app_name: Option<&str>,
    bundle_id: Option<&str>,
    executable_name: Option<&str>,
) -> Option<AppMatchRank> {
    let needle_raw = normalize(query);
    let needle = strip_app_suffix(&needle_raw);
    if needle.is_empty() {
        return None;
    }

    let bundle = bundle_id.map(normalize).filter(|s| !s.is_empty());
    let name = app_name
        .map(normalize)
        .map(|s| strip_app_suffix(&s).to_string())
        .filter(|s| !s.is_empty());
    let exec = executable_name
        .map(normalize)
        .map(|s| strip_app_suffix(&s).to_string())
        .filter(|s| !s.is_empty());

    // Tier 1: exact bundle ID (case-insensitive).
    if bundle.as_deref() == Some(needle) || bundle.as_deref() == Some(needle_raw.as_str()) {
        return Some(AppMatchRank::ExactBundleId);
    }

    // Tier 2: exact app/localized name or executable name (case-insensitive).
    if name.as_deref() == Some(needle) || exec.as_deref() == Some(needle) {
        return Some(AppMatchRank::ExactName);
    }

    // Tier 3: exact word token in app/executable name, or exact bundle-ID segment / dot-prefix.
    if name
        .as_deref()
        .is_some_and(|n| has_exact_word_token(n, needle))
        || exec
            .as_deref()
            .is_some_and(|e| has_exact_word_token(e, needle))
        || bundle
            .as_deref()
            .is_some_and(|b| has_exact_bundle_segment_or_dot_prefix(b, needle))
    {
        return Some(AppMatchRank::ExactToken);
    }

    // Tier 4: word-boundary prefix on app/executable name only (never mid-word or bundle ID).
    if name
        .as_deref()
        .is_some_and(|n| is_word_boundary_prefix(n, needle))
        || exec
            .as_deref()
            .is_some_and(|e| is_word_boundary_prefix(e, needle))
    {
        return Some(AppMatchRank::NamePrefix);
    }

    None
}

/// Scores a window against optional `app` and/or `bundle_id` selectors.
/// When both are provided, both must match (returning the stricter combined rank).
pub(crate) fn match_window_rank(
    window: &WindowSummary,
    app: Option<&str>,
    bundle_id: Option<&str>,
    executable_name: Option<&str>,
) -> Option<AppMatchRank> {
    let app_q = app.map(str::trim).filter(|s| !s.is_empty());
    let bundle_q = bundle_id.map(str::trim).filter(|s| !s.is_empty());
    match (app_q, bundle_q) {
        (None, None) => None,
        (Some(aq), None) => match_app_rank(
            aq,
            Some(&window.app),
            window.bundle_id.as_deref(),
            executable_name,
        ),
        (None, Some(bq)) => match_bundle_filter_rank(bq, window.bundle_id.as_deref()),
        (Some(aq), Some(bq)) => {
            let a_rank = match_app_rank(
                aq,
                Some(&window.app),
                window.bundle_id.as_deref(),
                executable_name,
            )?;
            let b_rank = match_bundle_filter_rank(bq, window.bundle_id.as_deref())?;
            Some(a_rank.min(b_rank))
        }
    }
}

/// Filters windows matching `app_filter`, preferring exact matches (`ExactBundleId`/`ExactName`)
/// when any exist so `--app Code` returns only VS Code without unrelated prefix hits.
pub(crate) fn filter_windows_by_app(
    windows: Vec<WindowSummary>,
    app_filter: &str,
) -> Vec<WindowSummary> {
    let ranked: Vec<(AppMatchRank, WindowSummary)> = windows
        .into_iter()
        .filter_map(|w| {
            let rank = match_app_rank(app_filter, Some(&w.app), w.bundle_id.as_deref(), None)?;
            Some((rank, w))
        })
        .collect();
    let has_exact = ranked
        .iter()
        .any(|(r, _)| matches!(r, AppMatchRank::ExactBundleId | AppMatchRank::ExactName));
    ranked
        .into_iter()
        .filter(|(r, _)| {
            !has_exact || matches!(r, AppMatchRank::ExactBundleId | AppMatchRank::ExactName)
        })
        .map(|(_, w)| w)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(id: u64, app: &str, bundle: Option<&str>) -> WindowSummary {
        WindowSummary {
            id,
            app: app.to_string(),
            bundle_id: bundle.map(str::to_string),
            pid: id as u32,
            title: app.to_string(),
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
            minimized: None,
            is_private_browser: None,
        }
    }

    #[test]
    fn code_never_false_matches_chatgpt_codex_bundle_or_codex_app_name() {
        // Running ChatGPT with bundle com.openai.codex must NEVER match --app Code.
        assert_eq!(
            match_app_rank(
                "Code",
                Some("ChatGPT"),
                Some("com.openai.codex"),
                Some("ChatGPT")
            ),
            None
        );
        // Even an app literally named "Codex" must NOT match --app Code (mid-word prefix rejected).
        assert_eq!(
            match_app_rank(
                "Code",
                Some("Codex"),
                Some("com.openai.codex"),
                Some("Codex")
            ),
            None
        );
        // VS Code matches strictly at ExactName via localizedName or executableName.
        assert_eq!(
            match_app_rank(
                "Code",
                Some("Code"),
                Some("com.microsoft.VSCode"),
                Some("Code")
            ),
            Some(AppMatchRank::ExactName)
        );
        assert_eq!(
            match_app_rank(
                "Code",
                Some("Visual Studio Code"),
                Some("com.microsoft.VSCode"),
                Some("Code")
            ),
            Some(AppMatchRank::ExactName)
        );
        // Without executable name, "Visual Studio Code" still matches "Code" via ExactToken.
        assert_eq!(
            match_app_rank(
                "Code",
                Some("Visual Studio Code"),
                Some("com.microsoft.VSCode"),
                None
            ),
            Some(AppMatchRank::ExactToken)
        );
    }

    #[test]
    fn enforces_strict_priority_ordering_across_all_tiers() {
        let r_bundle = match_app_rank(
            "com.microsoft.vscode",
            Some("Code"),
            Some("com.microsoft.VSCode"),
            Some("Code"),
        );
        let r_name = match_app_rank(
            "Code",
            Some("Code"),
            Some("com.microsoft.VSCode"),
            Some("Code"),
        );
        let r_token = match_app_rank(
            "edge",
            Some("Microsoft Edge"),
            Some("com.microsoft.edgemac"),
            None,
        );
        let r_prefix = match_app_rank(
            "Visual Studio",
            Some("Visual Studio Code"),
            Some("com.microsoft.VSCode"),
            None,
        );
        assert_eq!(r_bundle, Some(AppMatchRank::ExactBundleId));
        assert_eq!(r_name, Some(AppMatchRank::ExactName));
        assert_eq!(r_token, Some(AppMatchRank::ExactToken));
        assert_eq!(r_prefix, Some(AppMatchRank::NamePrefix));
        assert!(r_bundle < r_name);
        assert!(r_name < r_token);
        assert!(r_token < r_prefix);
    }

    #[test]
    fn localized_app_name_matches_via_executable_or_bundle_segment_and_strips_app_suffix() {
        assert_eq!(
            match_app_rank(
                "TextEdit",
                Some("文本编辑"),
                Some("com.apple.TextEdit"),
                Some("TextEdit")
            ),
            Some(AppMatchRank::ExactName)
        );
        assert_eq!(
            match_app_rank(
                "TextEdit",
                Some("文本编辑"),
                Some("com.apple.TextEdit"),
                None
            ),
            Some(AppMatchRank::ExactToken)
        );
        assert_eq!(
            match_app_rank(
                "TextEdit.app",
                Some("文本编辑"),
                Some("com.apple.TextEdit"),
                None
            ),
            Some(AppMatchRank::ExactToken)
        );
        assert_eq!(
            match_app_rank(
                "文本编辑",
                Some("文本编辑"),
                Some("com.apple.TextEdit"),
                None
            ),
            Some(AppMatchRank::ExactName)
        );
        assert_eq!(match_app_rank("   ", Some("Code"), None, None), None);
        assert!(!is_word_boundary_prefix("Code", ""));
        assert!(!has_exact_word_token("Code", ""));
        assert!(!has_exact_bundle_segment_or_dot_prefix(
            "com.example.app",
            ""
        ));
    }

    #[test]
    fn filter_windows_by_app_isolates_vscode_from_chatgpt_and_prefers_exact_matches() {
        let windows = vec![
            win(1, "ChatGPT", Some("com.openai.codex")),
            win(2, "Code", Some("com.microsoft.VSCode")),
            win(3, "Code - Insiders", Some("com.microsoft.VSCodeInsiders")),
        ];
        let matched = filter_windows_by_app(windows.clone(), "Code");
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].id, 2);

        // When VS Code is absent, --app Code returns empty instead of ChatGPT.
        let without_vscode = vec![win(1, "ChatGPT", Some("com.openai.codex"))];
        assert!(filter_windows_by_app(without_vscode, "Code").is_empty());

        // Bundle filter checks exact and dot-prefix without mid-segment substring matching.
        assert_eq!(
            match_bundle_filter_rank("com.apple.safari", Some("com.apple.Safari")),
            Some(AppMatchRank::ExactBundleId)
        );
        assert_eq!(
            match_bundle_filter_rank(
                "com.microsoft.edgemac",
                Some("com.microsoft.edgemac.helper")
            ),
            Some(AppMatchRank::ExactToken)
        );
        assert_eq!(
            match_bundle_filter_rank("code", Some("com.openai.codex")),
            None
        );
        assert_eq!(
            match_bundle_filter_rank("  ", Some("com.openai.codex")),
            None
        );
    }

    #[test]
    fn match_window_rank_combines_app_and_bundle_filters() {
        let w = win(10, "Code", Some("com.microsoft.VSCode"));
        assert_eq!(match_window_rank(&w, None, None, None), None);
        assert_eq!(
            match_window_rank(&w, Some("Code"), None, Some("Code")),
            Some(AppMatchRank::ExactName)
        );
        assert_eq!(
            match_window_rank(&w, None, Some("com.microsoft.VSCode"), None),
            Some(AppMatchRank::ExactBundleId)
        );
        assert_eq!(
            match_window_rank(&w, Some("Code"), Some("com.microsoft.VSCode"), None),
            Some(AppMatchRank::ExactBundleId)
        );
        assert_eq!(
            match_window_rank(&w, Some("Code"), Some("com.openai.codex"), None),
            None
        );
        assert!(is_word_boundary_prefix("code", "code"));
    }
}
