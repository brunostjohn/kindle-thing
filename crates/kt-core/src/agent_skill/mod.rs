//! Global AI agent skill installer (`~/.agents/skills/` & `~/.claude/skills/`)
//! and bundled `kt` CLI discovery / PATH integration.
//!
//! `SKILL.md` is embedded at compile time from `skills/kindle-thing-cli/SKILL.md` so
//! the desktop app and CLI share one source of truth. Whenever the user upgrades
//! Kindle Thing, [`sync_installed_agent_skills`] refreshes any already-installed
//! skill copies on first launch without creating files for users who never opted in.

mod cli_link;

pub use cli_link::{
    CLI_BINARY_NAME, CliInstallStatus, CliLinkOutcome, find_bundled_cli_from,
    find_bundled_cli_path, find_cli_on_path, inspect_cli_status, inspect_cli_status_in,
    install_cli_link, uninstall_cli_link,
};
#[cfg(unix)]
pub use cli_link::{install_cli_link_in, uninstall_cli_link_in};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub const SKILL_SLUG: &str = "kindle-thing-cli";
pub const SKILL_FILENAME: &str = "SKILL.md";
pub const AGENT_SKILL_MD: &str = include_str!("../../../../skills/kindle-thing-cli/SKILL.md");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillTargetKind {
    Agents,
    Claude,
}

impl SkillTargetKind {
    pub const fn root_dir_name(self) -> &'static str {
        match self {
            Self::Agents => ".agents",
            Self::Claude => ".claude",
        }
    }

    pub const fn display_dir(self) -> &'static str {
        match self {
            Self::Agents => "~/.agents/skills/kindle-thing-cli",
            Self::Claude => "~/.claude/skills/kindle-thing-cli",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillTargetStatus {
    NotInstalled,
    Installed,
    Outdated,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct SkillTargetInfo {
    pub kind: SkillTargetKind,
    pub display_dir: String,
    pub skill_dir: PathBuf,
    pub skill_file: PathBuf,
    pub status: SkillTargetStatus,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize)]
pub struct AgentSkillStatus {
    pub targets: Vec<SkillTargetInfo>,
}

impl AgentSkillStatus {
    pub fn all_current(&self) -> bool {
        !self.targets.is_empty()
            && self
                .targets
                .iter()
                .all(|t| t.status == SkillTargetStatus::Installed)
    }

    pub fn any_installed(&self) -> bool {
        self.targets
            .iter()
            .any(|t| t.status != SkillTargetStatus::NotInstalled)
    }

    pub fn any_outdated(&self) -> bool {
        self.targets
            .iter()
            .any(|t| t.status == SkillTargetStatus::Outdated)
    }
}

pub fn user_home_dir() -> Result<PathBuf> {
    if let Some(base) = directories::BaseDirs::new() {
        return Ok(base.home_dir().to_path_buf());
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
        && !home.is_empty()
    {
        return Ok(PathBuf::from(home));
    }
    bail!("Could not determine the user's home directory.")
}

fn target_paths(home: &Path, kind: SkillTargetKind) -> (PathBuf, PathBuf) {
    let dir = home
        .join(kind.root_dir_name())
        .join("skills")
        .join(SKILL_SLUG);
    let file = dir.join(SKILL_FILENAME);
    (dir, file)
}

fn write_file_atomic(dest: &Path, content: &str) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create directory {}", parent.display()))?;
    }
    let tmp = dest.with_extension("md.tmp");
    fs::write(&tmp, content)
        .with_context(|| format!("Failed to write temporary skill file {}", tmp.display()))?;
    if fs::rename(&tmp, dest).is_err() {
        let _ = fs::remove_file(&tmp);
        fs::write(dest, content)
            .with_context(|| format!("Failed to write skill file {}", dest.display()))?;
    }
    Ok(())
}

pub fn inspect_agent_skills_in(home: &Path) -> AgentSkillStatus {
    let targets = [SkillTargetKind::Agents, SkillTargetKind::Claude]
        .into_iter()
        .map(|kind| {
            let (skill_dir, skill_file) = target_paths(home, kind);
            let status = match fs::read_to_string(&skill_file) {
                Ok(existing) if existing == AGENT_SKILL_MD => SkillTargetStatus::Installed,
                Ok(_) => SkillTargetStatus::Outdated,
                Err(_) => SkillTargetStatus::NotInstalled,
            };
            SkillTargetInfo {
                kind,
                display_dir: kind.display_dir().to_owned(),
                skill_dir,
                skill_file,
                status,
            }
        })
        .collect();
    AgentSkillStatus { targets }
}

pub fn inspect_agent_skills() -> Result<AgentSkillStatus> {
    Ok(inspect_agent_skills_in(&user_home_dir()?))
}

/// Install or update the global `kindle-thing-cli` agent skill into both
/// `~/.agents/skills/kindle-thing-cli/SKILL.md` and `~/.claude/skills/kindle-thing-cli/SKILL.md`.
pub fn install_agent_skills_in(home: &Path) -> Result<Vec<PathBuf>> {
    let mut written = Vec::with_capacity(2);
    for kind in [SkillTargetKind::Agents, SkillTargetKind::Claude] {
        let (_, skill_file) = target_paths(home, kind);
        write_file_atomic(&skill_file, AGENT_SKILL_MD)?;
        written.push(skill_file);
    }
    Ok(written)
}

pub fn install_agent_skills() -> Result<Vec<PathBuf>> {
    install_agent_skills_in(&user_home_dir()?)
}

/// Silently refresh any already-installed global skill files whose contents differ from the
/// bundled version (run on app startup so app updates automatically keep installed skills current).
/// Does nothing for targets that were never installed.
pub fn sync_installed_agent_skills_in(home: &Path) -> Result<Vec<PathBuf>> {
    let status = inspect_agent_skills_in(home);
    let mut updated = Vec::new();
    for target in status.targets {
        if target.status == SkillTargetStatus::Outdated {
            write_file_atomic(&target.skill_file, AGENT_SKILL_MD)?;
            updated.push(target.skill_file);
        }
    }
    Ok(updated)
}

pub fn sync_installed_agent_skills() -> Result<Vec<PathBuf>> {
    sync_installed_agent_skills_in(&user_home_dir()?)
}

/// Remove installed `kindle-thing-cli` skill files from both `~/.agents` and `~/.claude`.
pub fn uninstall_agent_skills_in(home: &Path) -> Result<Vec<PathBuf>> {
    let mut removed = Vec::new();
    for kind in [SkillTargetKind::Agents, SkillTargetKind::Claude] {
        let (skill_dir, skill_file) = target_paths(home, kind);
        if skill_file.exists() {
            fs::remove_file(&skill_file)
                .with_context(|| format!("Failed to remove {}", skill_file.display()))?;
            removed.push(skill_file);
        }
        // Only remove the leaf skill folder if empty; never remove ~/.agents/skills or ~/.claude/skills.
        if skill_dir.is_dir() {
            let _ = fs::remove_dir(&skill_dir);
        }
    }
    Ok(removed)
}

pub fn uninstall_agent_skills() -> Result<Vec<PathBuf>> {
    uninstall_agent_skills_in(&user_home_dir()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kt-agent-skill-{label}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn install_sync_and_uninstall_global_skills_in_both_folders() {
        let home = temp_home("lifecycle");

        // Fresh home: nothing installed, sync is a strict no-op.
        let initial = inspect_agent_skills_in(&home);
        assert!(!initial.any_installed());
        assert!(!initial.all_current());
        assert!(sync_installed_agent_skills_in(&home).unwrap().is_empty());
        assert!(!home.join(".agents").exists());
        assert!(!home.join(".claude").exists());

        // Install writes identical SKILL.md into both ~/.agents and ~/.claude.
        let written = install_agent_skills_in(&home).unwrap();
        assert_eq!(written.len(), 2);
        let agents_file = home.join(".agents/skills/kindle-thing-cli/SKILL.md");
        let claude_file = home.join(".claude/skills/kindle-thing-cli/SKILL.md");
        assert_eq!(fs::read_to_string(&agents_file).unwrap(), AGENT_SKILL_MD);
        assert_eq!(fs::read_to_string(&claude_file).unwrap(), AGENT_SKILL_MD);

        let installed = inspect_agent_skills_in(&home);
        assert!(installed.all_current());
        assert!(!installed.any_outdated());

        // Simulate older version of the skill installed -> auto-sync updates both cleanly.
        fs::write(&agents_file, "# old skill version\n").unwrap();
        fs::write(&claude_file, "# old skill version\n").unwrap();
        let outdated = inspect_agent_skills_in(&home);
        assert!(outdated.any_outdated());
        assert!(!outdated.all_current());

        let synced = sync_installed_agent_skills_in(&home).unwrap();
        assert_eq!(synced.len(), 2);
        assert!(inspect_agent_skills_in(&home).all_current());
        assert_eq!(fs::read_to_string(&agents_file).unwrap(), AGENT_SKILL_MD);
        assert_eq!(fs::read_to_string(&claude_file).unwrap(), AGENT_SKILL_MD);

        // If user deleted one folder and only the other is outdated, sync updates only the installed one.
        fs::remove_file(&claude_file).unwrap();
        fs::write(&agents_file, "# older version\n").unwrap();
        let synced_one = sync_installed_agent_skills_in(&home).unwrap();
        assert_eq!(synced_one, vec![agents_file.clone()]);
        assert!(!claude_file.exists());

        // Uninstall removes skill files & leaf dirs while preserving ~/.agents/skills & ~/.claude/skills.
        let removed = uninstall_agent_skills_in(&home).unwrap();
        assert_eq!(removed, vec![agents_file.clone()]);
        assert!(!agents_file.exists());
        assert!(home.join(".agents/skills").is_dir());
        assert!(home.join(".claude/skills").is_dir());
        assert!(!inspect_agent_skills_in(&home).any_installed());

        let _ = fs::remove_dir_all(&home);
    }
}
