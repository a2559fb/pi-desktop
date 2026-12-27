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
    if base == ".pi" || base == ".git" {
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

#[cfg(unix)]
fn create_file_link(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn create_file_link(target: &Path, link: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_file(target, link).or_else(|_| fs::copy(target, link).map(|_| ()))
}

#[cfg(not(any(unix, windows)))]
fn create_file_link(target: &Path, link: &Path) -> io::Result<()> {
    fs::copy(target, link).map(|_| ())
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

/// Synchronizes the aggregate workspace directory with `folders`.
///
/// The primary `root` folder supplies `.pi` (project-local settings/MCP) and,
/// when present, `.git`, so Pi and git commands behave as expected in the root
/// workspace while all folders are reachable through the generated links.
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

        let git_target = root_path.join(".git");
        let git_link = workspace.join(".git");
        if git_target.exists() {
            let _ = if git_target.is_dir() {
                ensure_dir_link(&git_target, &git_link)
            } else if !link_points_to(&git_link, &git_target) {
                if is_link_like(&git_link) {
                    remove_link(&git_link);
                }
                create_file_link(&git_target, &git_link)
            } else {
                Ok(())
            };
        } else if is_link_like(&git_link) {
            remove_link(&git_link);
        }

        for context_name in [
            "AGENTS.override.md",
            "AGENTS.md",
            "AGENTS.MD",
            "CLAUDE.md",
            "CLAUDE.MD",
        ] {
            let target = root_path.join(context_name);
            let link = workspace.join(context_name);
            if target.is_file() {
                if !link_points_to(&link, &target) {
                    if is_link_like(&link) || link.is_file() {
                        remove_link(&link);
                    }
                    let _ = create_file_link(&target, &link);
                }
            } else if is_link_like(&link) {
                remove_link(&link);
            }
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

    if let Ok(entries) = fs::read_dir(workspace) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name == ".pi"
                || name == ".git"
                || matches!(
                    name.as_str(),
                    "AGENTS.override.md" | "AGENTS.md" | "AGENTS.MD" | "CLAUDE.md" | "CLAUDE.MD"
                )
                || desired.iter().any(|(n, _)| n == &name)
            {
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
        assert!(Path::new(&effective).join(".git").is_dir());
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
        fs::create_dir_all(&extra).unwrap();
        let folders = vec![
            root.to_string_lossy().to_string(),
            extra.to_string_lossy().to_string(),
        ];
        sync_workspace(&workspace, &folders[0], &folders).unwrap();
        assert!(workspace.join("root").is_dir());
        assert!(workspace.join("extra").is_dir());
        assert!(workspace.join(".pi").is_dir());
        assert!(workspace.join(".git").is_dir());
        assert!(link_points_to(&workspace.join("extra"), &extra));
        let _ = fs::remove_dir_all(&temp);
    }
}
