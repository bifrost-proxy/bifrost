use std::path::{Path, PathBuf};

use super::{DesktopInstallSkillStatus, DESKTOP_INSTALL_SKILL_TIMEOUT};

const REQUIRED_BIFROST_SKILL_FILES: &[&str] = &[
    "SKILL.md",
    "references/remote-invoke.md",
    "references/remote-automation.md",
];

pub(super) fn install_result_fields(
    install_result: std::io::Result<DesktopInstallSkillStatus>,
    detected_skills_installed: Option<bool>,
) -> (Option<bool>, Option<String>) {
    match install_result {
        Ok(DesktopInstallSkillStatus::Success) => {
            let skills_installed = detected_skills_installed.unwrap_or(false);
            let message = if skills_installed {
                "Bifrost AI skills installed from embedded desktop bundle".to_string()
            } else {
                "install-skill completed, but the full AI skill bundle could not be verified; retry with `bifrost install-skill --tool all -y`".to_string()
            };
            (Some(skills_installed), Some(message))
        }
        Ok(DesktopInstallSkillStatus::Failed(message)) => (
            Some(false),
            Some(format!(
                "{message}; retry with `bifrost install-skill --tool all -y`"
            )),
        ),
        Ok(DesktopInstallSkillStatus::TimedOut) => (
            Some(false),
            Some(format!(
                "install-skill timed out after {}s; retry with `bifrost install-skill --tool all -y`",
                DESKTOP_INSTALL_SKILL_TIMEOUT.as_secs()
            )),
        ),
        Err(error) => (
            Some(false),
            Some(format!(
                "install-skill failed: {error}; retry with `bifrost install-skill --tool all -y`"
            )),
        ),
    }
}

pub(super) fn status_message(skills_installed: Option<bool>) -> Option<String> {
    (skills_installed == Some(true)).then(|| "Bifrost AI skills are installed".to_string())
}

pub(super) fn current_installed() -> Option<bool> {
    let home = dirs::home_dir();
    let override_dir = std::env::var_os("BIFROST_INSTALL_SKILL_DIR").map(PathBuf::from);
    installed(home.as_deref(), override_dir.as_deref())
}

fn installed(home: Option<&Path>, override_dir: Option<&Path>) -> Option<bool> {
    let skill_dirs = if let Some(primary_dir) = override_dir {
        vec![primary_dir.to_path_buf()]
    } else {
        let home = home?;
        vec![
            home.join(".agents/skills/bifrost"),
            home.join(".claude/skills/bifrost"),
        ]
    };

    Some(skill_dirs.iter().all(|dir| {
        REQUIRED_BIFROST_SKILL_FILES
            .iter()
            .all(|rel| dir.join(rel).is_file())
    }))
}

#[cfg(test)]
mod tests {
    use super::{install_result_fields, installed, status_message, REQUIRED_BIFROST_SKILL_FILES};
    use crate::handlers::system::DesktopInstallSkillStatus;
    use std::path::Path;

    fn seed_unified_skill_dir(skill_dir: &Path) {
        for rel in REQUIRED_BIFROST_SKILL_FILES {
            let path = skill_dir.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("create skill parent dir");
            }
            std::fs::write(&path, "---\nname: bifrost\n---\n").expect("write skill file");
        }
    }

    #[test]
    fn installed_requires_the_complete_unified_bundle() {
        let home = tempfile::tempdir().expect("temp home");
        let universal_skill = home.path().join(".agents/skills/bifrost");
        let claude_skill = home.path().join(".claude/skills/bifrost");

        assert_eq!(installed(Some(home.path()), None), Some(false));
        assert_eq!(installed(None, None), None);

        seed_unified_skill_dir(&universal_skill);
        seed_unified_skill_dir(&claude_skill);

        assert_eq!(installed(Some(home.path()), None), Some(true));

        std::fs::remove_file(claude_skill.join("references/remote-automation.md"))
            .expect("remove one reference file");
        assert_eq!(installed(Some(home.path()), None), Some(false));

        seed_unified_skill_dir(&claude_skill);
        std::fs::remove_file(universal_skill.join("references/remote-invoke.md"))
            .expect("remove remote-invoke reference");
        assert_eq!(installed(Some(home.path()), None), Some(false));
    }

    #[test]
    fn installed_honors_the_installer_override_dir() {
        let root = tempfile::tempdir().expect("temp skill root");
        let primary = root.path().join("bifrost");
        seed_unified_skill_dir(&primary);

        assert_eq!(installed(None, Some(primary.as_path())), Some(true));

        std::fs::remove_file(primary.join("references/remote-automation.md"))
            .expect("remove reference file");
        assert_eq!(installed(None, Some(primary.as_path())), Some(false));
    }

    #[test]
    fn install_success_requires_verified_files() {
        let (installed, message) =
            install_result_fields(Ok(DesktopInstallSkillStatus::Success), Some(true));
        assert_eq!(installed, Some(true));
        assert_eq!(
            message.as_deref(),
            Some("Bifrost AI skills installed from embedded desktop bundle")
        );

        let (installed, message) =
            install_result_fields(Ok(DesktopInstallSkillStatus::Success), None);
        assert_eq!(installed, Some(false));
        assert!(message
            .as_deref()
            .unwrap_or_default()
            .contains("could not be verified"));
        assert!(message
            .as_deref()
            .unwrap_or_default()
            .contains("bifrost install-skill --tool all -y"));

        let (installed, message) =
            install_result_fields(Ok(DesktopInstallSkillStatus::TimedOut), Some(true));
        assert_eq!(installed, Some(false));
        assert!(message
            .as_deref()
            .unwrap_or_default()
            .contains("timed out after 20s"));

        let (installed, message) =
            install_result_fields(Err(std::io::Error::other("spawn failed")), Some(true));
        assert_eq!(installed, Some(false));
        assert!(message
            .as_deref()
            .unwrap_or_default()
            .contains("install-skill failed: spawn failed"));

        assert_eq!(
            status_message(Some(true)).as_deref(),
            Some("Bifrost AI skills are installed")
        );
        assert_eq!(status_message(Some(false)), None);
        assert_eq!(status_message(None), None);
    }
}
