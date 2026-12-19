//! Naming for imported shares. The description retains the original source and hash.
use super::{RuleFile, RuleSyncStatus, RulesStorage};
use bifrost_core::rule_share::{
    imported_rule_content_hash, imported_rule_name, imported_rule_source_name,
    RULE_SHARE_IMPORTED_RULE_PREFIX,
};
use bifrost_core::Result;
use std::collections::HashSet;

// Keep the complete name within the sync model's character limit and the
// percent-encoded filename (including ".bifrost") within one filesystem component.
const MAX_NAME_CHARS: usize = 40;
const MAX_FILENAME_BYTES: usize = 255;

fn candidate(source: &str, index: usize) -> String {
    let suffix = if index == 1 {
        String::new()
    } else {
        format!("-{index}")
    };
    let mut name = RULE_SHARE_IMPORTED_RULE_PREFIX.to_owned();
    let mut bytes = urlencoding::encode(&name).len() + suffix.len() + ".bifrost".len();
    for ch in source
        .chars()
        .take(MAX_NAME_CHARS - name.len() - suffix.len())
    {
        let ch = if ch.is_whitespace() || ch.is_control() || "@\"'`{}()[]/\\\u{feff}".contains(ch) {
            '-'
        } else {
            ch
        };
        bytes += urlencoding::encode(ch.encode_utf8(&mut [0; 4])).len();
        if bytes > MAX_FILENAME_BYTES {
            break;
        }
        name.push(ch);
    }
    name.push_str(&suffix);
    name
}

fn numeric_suffix(value: &str) -> Option<usize> {
    let number = value.parse::<u32>().ok()? as usize;
    (number >= 2 && number.to_string() == value).then_some(number)
}

fn legacy_index(source: &str, name: &str) -> Option<usize> {
    let tail = name.strip_prefix(&imported_rule_name(source))?;
    if tail.is_empty() {
        return Some(1);
    }
    numeric_suffix(tail.strip_prefix(' ')?)
}

impl RuleFile {
    pub fn matches_imported_share(&self, source: &str, hash: &str) -> bool {
        let description = self.description.as_deref();
        if imported_rule_source_name(description).as_deref() != Some(source)
            || imported_rule_content_hash(description).as_deref() != Some(hash)
        {
            return false;
        }
        legacy_index(source, &self.name).is_some()
            || self.name == candidate(source, 1)
            || self
                .name
                .rsplit_once('-')
                .and_then(|(_, suffix)| numeric_suffix(suffix))
                .is_some_and(|index| self.name == candidate(source, index))
    }
}

impl RulesStorage {
    fn free_share_name(&self, source: &str, start: usize, reserved: &HashSet<String>) -> String {
        for index in start.. {
            let name = candidate(source, index);
            if !reserved.contains(&name.to_lowercase()) && !self.exists(&name) {
                return name;
            }
        }
        unreachable!()
    }

    /// Install a new import without replacing a file created since the initial scan.
    pub fn create_imported_share(
        &self,
        rule: &mut RuleFile,
        source: &str,
        rules: &[RuleFile],
    ) -> Result<()> {
        let reserved = rules.iter().map(|r| r.name.to_lowercase()).collect();
        rule.name = self.free_share_name(source, 1, &reserved);
        self.stage_rule(rule)?
            .persist_noclobber(self.rule_path(&rule.name))
            .map_err(|error| error.error)?;
        Ok(())
    }

    /// Repair only recognizable, unbound imports from older clients. Persist the
    /// choice before POST so a failed upload retries with the same name and ID.
    pub fn repair_imported_share_names<'a>(
        &self,
        rules: &mut [RuleFile],
        mut remote_names: impl Iterator<Item = &'a str>,
    ) -> Result<bool> {
        let mut reserved = None;
        let mut changed = false;
        for i in 0..rules.len() {
            let rule = &rules[i];
            if rule.sync.status != RuleSyncStatus::LocalOnly
                || rule.sync.remote_id.is_some()
                || !rule.name.starts_with(RULE_SHARE_IMPORTED_RULE_PREFIX)
            {
                continue;
            }
            let Some(source) = imported_rule_source_name(rule.description.as_deref()) else {
                continue;
            };
            let Some(index) = legacy_index(&source, &rule.name) else {
                continue;
            };
            if candidate(&source, index) == rule.name
                || imported_rule_content_hash(rule.description.as_deref()).is_none()
            {
                continue;
            }
            let names = reserved.get_or_insert_with(|| {
                rules
                    .iter()
                    .map(|r| r.name.to_lowercase())
                    .chain(remote_names.by_ref().map(str::to_lowercase))
                    .collect::<HashSet<_>>()
            });
            let mut renamed = rule.clone();
            renamed.name = self.free_share_name(&source, index, names);
            let mut snapshot = self.load_share_env_state()?;
            self.save_remote_rename(rule, &renamed)?;
            if let Some(state) = snapshot.as_mut() {
                for name in std::iter::once(&mut state.imported_rule_name)
                    .chain(&mut state.enabled_rule_names)
                {
                    if *name == rule.name {
                        name.clone_from(&renamed.name);
                    }
                }
                self.save_share_env_state(state)?;
            }
            names.insert(renamed.name.to_lowercase());
            rules[i] = renamed;
            changed = true;
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ShareEnvState;
    use bifrost_core::rule_share::{content_sha256, imported_rule_description};

    fn imported(source: &str, name: &str) -> RuleFile {
        RuleFile::new(name, "# original").with_description(Some(imported_rule_description(
            source,
            &content_sha256("# original"),
        )))
    }

    #[test]
    fn share_candidates_fit_both_limits_and_retain_the_source_identity() {
        assert_eq!(candidate("release-2", 1), "share/release-2");
        assert_eq!(candidate("a b@c(d)", 2), "share/a-b-c-d--2");
        assert_eq!(candidate(&"a".repeat(34), 1).len(), 40);
        assert_eq!(
            candidate(&"a".repeat(34), 12),
            format!("share/{}-12", "a".repeat(31))
        );
        for source in ["a".repeat(100), "环境".repeat(35), "🌈".repeat(50)] {
            let name = candidate(&source, 12);
            assert!(name.chars().count() <= 40);
            assert!(urlencoding::encode(&name).len() + ".bifrost".len() <= 255);
            assert!(name.ends_with("-12"));
            let rule = imported(&source, &name);
            assert!(rule.matches_imported_share(&source, &content_sha256("# original")));
            assert!(!rule.matches_imported_share(&source, "different"));
            assert!(!rule.matches_imported_share(&name, &content_sha256("# original")));
        }
    }

    #[test]
    fn legacy_repair_preserves_share_state_and_excludes_unrelated_or_bound_rules() {
        let dir = tempfile::tempdir().unwrap();
        let storage = RulesStorage::with_dir(dir.path().join("rules")).unwrap();
        let old = imported("demo", "share/demo 2");
        let mut bound = imported("demo", "share/demo 3");
        bound.mark_synced("id", "user", "created", "updated");
        let others = [
            bound,
            imported("demo", "share/demo-2"),
            imported("demo", "share/demo 02"),
            imported("demo", "share/demo 1"),
            imported("demo", "share/renamed"),
            imported("demo", "demo 2"),
            RuleFile::new("share/demo 4", "# user"),
            imported("stable", "share/stable"),
        ];
        for rule in others.iter().chain([&old]) {
            storage.save(rule).unwrap();
        }
        let mut snapshot = ShareEnvState {
            active: true,
            imported_rule_name: old.name.clone(),
            requested_name: "demo".into(),
            content_hash: content_sha256("# original"),
            enabled_rule_names: vec!["unrelated".into(), old.name.clone()],
            entered_at: "then".into(),
            exit_token: "test".into(),
        };
        storage.save_share_env_state(&snapshot).unwrap();
        let mut rules = storage.load_all().unwrap();
        assert!(storage
            .repair_imported_share_names(&mut rules, ["share/DEMO-3"].into_iter())
            .unwrap());
        assert!(!storage.exists(&old.name));
        let mut expected = old;
        expected.name = "share/demo-4".into();
        assert_eq!(storage.load(&expected.name).unwrap(), expected);
        snapshot.imported_rule_name.clone_from(&expected.name);
        snapshot.enabled_rule_names[1].clone_from(&expected.name);
        assert_eq!(storage.load_share_env_state().unwrap(), Some(snapshot));
        assert!(!storage
            .repair_imported_share_names(&mut rules, std::iter::empty())
            .unwrap());
        for rule in others {
            assert_eq!(storage.load(&rule.name).unwrap(), rule);
        }
    }
}
