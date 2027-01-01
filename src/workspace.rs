//! Aggregate multi-folder projects into one workspace directory for Pi.
//!
//! Pi accepts a single working directory. For multi-folder projects we expose a
//! stable directory containing symlinks (or Windows junctions) to each project
//! folder, plus `.pi` pointing at the primary folder's project config directory.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const WORKSPACES_DIR: &str = "pi-desktop-workspaces";

fn hash_root(root: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in root.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn sanitize_name(input: &str) -> String {
    let mut out = String::new();
    for ch in input.chars() {
        if ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            out.push('_');
        } else {
            out.push(ch);
        }
        if out.chars().count() >= 40 {
            break;
        }
    }
    let trimmed = out.trim_matches([' ', '.']).to_string();
    if trimmed.is_empty() {
        "project".to_string()
    } else {
        trimmed
    }
}

pub fn workspace_path(base_dir: &Path, root: &str) -> PathBuf {
    let basename = Path::new(root)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("project");
    base_dir.join(format!(
        "{}-{:016x}",
        sanitize_name(basename),
        hash_root(root)
    ))
}

fn unique_link_name(folder: &str, used: &mut HashSet<String>) -> String {
    let raw = Path::new(folder)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("folder");
    let mut base = sanitize_name(raw);
    if matches!(
        base.as_str(),
        ".pi"
            | ".git"
            | "AGENTS.md"
            | "AGENTS.override.md"
            | "AGENTS.MD"
            | "CLAUDE.md"
            | "CLAUDE.MD"
    ) {
        base = format!("{base}-folder");
    }
    if used.insert(base.clone()) {
        return base;
    }
    let mut idx = 2;
    loop {
        let candidate = format!("{base}-{idx}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        idx += 1;
    }
}

fn link_points_to(link: &Path, target: &Path) -> bool {
    let Ok(existing) = fs::read_link(link) else {
        return false;
    };
    if existing == target {
        return true;
    }
    let existing_path = if existing.is_absolute() {
        existing
    } else {
        link.parent()
            .map(|parent| parent.join(&existing))
            .unwrap_or(existing)
    };
    match (fs::canonicalize(&existing_path), fs::canonicalize(target)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn is_link_like(path: &Path) -> bool {
    fs::read_link(path).is_ok()
}

fn remove_link(path: &Path) {
    #[cfg(windows)]
    {
        if fs::remove_dir(path).is_ok() {
            return;
        }
    }
    let _ = fs::remove_file(path);
    #[cfg(windows)]
    {
        let _ = fs::remove_dir(path);
    }
}

#[cfg(unix)]
fn create_dir_link(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn create_dir_link(target: &Path, link: &Path) -> io::Result<()> {
    match std::os::windows::fs::symlink_dir(target, link) {
        Ok(()) => Ok(()),
        Err(symlink_err) => {
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .status();
            match status {
                Ok(status) if status.success() => Ok(()),
                _ => Err(symlink_err),
            }
        }
    }
}

#[cfg(not(any(unix, windows)))]
fn create_dir_link(_target: &Path, _link: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "directory links are not supported on this platform",
    ))
}

fn ensure_dir_link(target: &Path, link: &Path) -> io::Result<()> {
    if link_points_to(link, target) {
        return Ok(());
    }
    if is_link_like(link) {
        remove_link(link);
    } else if link.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "workspace entry is not a link",
        ));
    }
    create_dir_link(target, link)
}

/// Detects the current git branch from a real directory by reading `.git/HEAD`.
pub fn detect_git_branch(start_dir: &str) -> Option<String> {
    let mut current = PathBuf::from(start_dir);
    for _ in 0..32 {
        let dot_git = current.join(".git");
        if dot_git.exists() {
            let git_dir = if dot_git.is_file() {
                let raw = fs::read_to_string(&dot_git).ok()?;
                let line = raw.lines().next()?.trim();
                let target = line.strip_prefix("gitdir:")?.trim();
                let target_path = PathBuf::from(target);
                if target_path.is_absolute() {
                    target_path
                } else {
                    current.join(target_path)
                }
            } else {
                dot_git
            };
            let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
            let trimmed = head.trim();
            if let Some(reference) = trimmed.strip_prefix("ref: ") {
                let reference = reference.trim();
                if let Some(branch) = reference.strip_prefix("refs/heads/") {
                    return Some(branch.to_string());
                }
                if let Some(tag) = reference.strip_prefix("refs/tags/") {
                    return Some(format!("tag:{tag}"));
                }
                return Some(reference.to_string());
            }
            if (7..=40).contains(&trimmed.len()) && trimmed.chars().all(|ch| ch.is_ascii_hexdigit())
            {
                return Some(trimmed.chars().take(7).collect());
            }
            return None;
        }
        let parent = current.parent()?;
        if parent == current {
            break;
        }
        current = parent.to_path_buf();
    }
    None
}

fn write_workspace_context(workspace: &Path, desired: &[(String, PathBuf)]) -> io::Result<()> {
    let mut content = String::from(
        "# Multi-folder workspace\n\n\
         This directory is a generated multi-folder workspace. It is not itself a git repository.\n\
         Each project folder is linked below; run repository and git commands inside the corresponding folder.\n\
         Read the target folder's own AGENTS.md or CLAUDE.md before editing files in that folder.\n\n",
    );
    for (name, target) in desired {
        content.push_str(&format!("- `{name}/` -> `{}`\n", target.display()));
    }
    let agents = workspace.join("AGENTS.md");
    if is_link_like(&agents) {
        remove_link(&agents);
    }
    fs::write(agents, content)
}

/// Synchronizes the aggregate workspace directory with `folders`.
///
/// The primary `root` folder supplies `.pi` (project-local settings/MCP).
/// Each real folder is exposed through a directory link. `.git` is deliberately
/// not linked at the workspace root: git would otherwise compare its index
/// against the wrong working tree, so repository commands run in the linked folders.
pub fn sync_workspace(workspace: &Path, root: &str, folders: &[String]) -> io::Result<()> {
    if folders.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(workspace)?;

    let root_path = Path::new(root);
    if root_path.is_dir() {
        let pi_target = root_path.join(".pi");
        let _ = fs::create_dir_all(&pi_target);
        let pi_link = workspace.join(".pi");
        if !link_points_to(&pi_link, &pi_target)
            && !is_link_like(&pi_link)
            && !pi_link.exists()
            && create_dir_link(&pi_target, &pi_link).is_err()
        {
            let _ = fs::create_dir_all(&pi_link);
        }
    }

    // Remove the old .git symlink and root context-file links from previous layouts.
    let git_link = workspace.join(".git");
    if is_link_like(&git_link) {
        remove_link(&git_link);
    }
    for context_name in ["AGENTS.override.md", "AGENTS.MD", "CLAUDE.md", "CLAUDE.MD"] {
        let path = workspace.join(context_name);
        if is_link_like(&path) {
            remove_link(&path);
        } else if path.is_file() {
            let _ = fs::remove_file(path);
        }
    }

    let mut used = HashSet::new();
    let mut desired: Vec<(String, PathBuf)> = Vec::new();
    for folder in folders {
        let target = PathBuf::from(folder);
        if !target.is_dir() {
            continue;
        }
        let name = unique_link_name(folder, &mut used);
        desired.push((name, target));
    }
    write_workspace_context(workspace, &desired)?;

    if let Ok(entries) = fs::read_dir(workspace) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name == ".pi" || name == "AGENTS.md" || desired.iter().any(|(n, _)| n == &name) {
                continue;
            }
            let path = entry.path();
            if is_link_like(&path) {
                remove_link(&path);
            }
        }
    }

    for (name, target) in desired {
        let link = workspace.join(name);
        let _ = ensure_dir_link(&target, &link);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_path_is_stable_and_unique() {
        let base = Path::new("/tmp/workspaces");
        let a = workspace_path(base, "/home/a/alpha");
        let b = workspace_path(base, "/home/b/alpha");
        assert_eq!(a, workspace_path(base, "/home/a/alpha"));
        assert_ne!(a, b);
    }

    #[cfg(unix)]
    #[test]
    fn app_state_uses_aggregate_cwd_for_multi_folder_projects() {
        use crate::state::AppState;

        let temp = std::env::temp_dir().join(format!("pi-ws-state-{}", uuid::Uuid::new_v4()));
        let root = temp.join("root");
        let extra = temp.join("extra");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(&extra).unwrap();
        let mut state = AppState::default();
        state.config.agent_dir = temp.join("agent").to_string_lossy().into_owned();
        let root_str = root.to_string_lossy().into_owned();
        let extra_str = extra.to_string_lossy().into_owned();
        assert!(state.projects.attach(&root_str, &extra_str));
        state.refresh_project_workspaces();
        let effective = state.effective_project_cwd(&root_str);
        assert_ne!(effective, root_str);
        assert_eq!(state.projects.root(&effective), root_str.as_str());
        assert!(Path::new(&effective).join("root").is_dir());
        assert!(Path::new(&effective).join("extra").is_dir());
        assert!(!Path::new(&effective).join(".git").exists());

        state.projects.0.get_mut(&extra_str).unwrap().parent = None;
        state.refresh_project_workspaces();
        assert_eq!(state.effective_project_cwd(&root_str), root_str);
        assert_eq!(state.effective_project_cwd(&effective), root_str);
        assert_eq!(state.projects.root(&effective), root_str.as_str());
        assert!(state.projects.is_alias(&effective));
        let _ = fs::remove_dir_all(&temp);
    }

    #[cfg(unix)]
    #[test]
    fn sync_workspace_links_all_folders_and_primary_config() {
        let temp = std::env::temp_dir().join(format!("pi-ws-test-{}", uuid::Uuid::new_v4()));
        let root = temp.join("root");
        let extra = temp.join("extra");
        let workspace = temp.join("workspace");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::create_dir_all(&extra).unwrap();
        let folders = vec![
            root.to_string_lossy().to_string(),
            extra.to_string_lossy().to_string(),
        ];
        sync_workspace(&workspace, &folders[0], &folders).unwrap();
        assert!(workspace.join("root").is_dir());
        assert!(workspace.join("extra").is_dir());
        assert!(workspace.join(".pi").is_dir());
        assert!(!workspace.join(".git").exists());
        assert_eq!(detect_git_branch(&folders[0]).as_deref(), Some("main"));
        assert!(link_points_to(&workspace.join("extra"), &extra));
        let agents = fs::read_to_string(workspace.join("AGENTS.md")).unwrap();
        assert!(agents.contains(&extra.to_string_lossy().to_string()));
        let _ = fs::remove_dir_all(&temp);
    }
}
