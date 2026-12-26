use std::path::{Path, PathBuf};

use base64::Engine;
use tokio::process::Command;

use crate::protocol::ImageAttachment;

pub fn resolve_pi_binary(configured: Option<&str>) -> PathBuf {
    if let Ok(env_bin) = std::env::var("PI_BIN")
        && !env_bin.trim().is_empty()
    {
        return PathBuf::from(env_bin.trim());
    }
    if let Some(cfg) = configured
        && !cfg.trim().is_empty()
    {
        return PathBuf::from(cfg.trim());
    }
    #[cfg(windows)]
    {
        PathBuf::from("pi.cmd")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("pi")
    }
}

pub fn resolve_bridge_extension() -> Option<PathBuf> {
    if let Ok(env_path) = std::env::var("PI_DESKTOP_BRIDGE_PATH") {
        let p = PathBuf::from(env_path.trim());
        if p.exists() {
            return Some(p);
        }
    }

    let rel = Path::new("extensions")
        .join("pi-desktop-bridge")
        .join("src")
        .join("index.ts");

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let c1 = dir.join(&rel);
        if c1.exists() {
            return Some(c1);
        }
        if let Some(p2) = dir.parent().and_then(|p| p.parent()) {
            let c2 = p2.join(&rel);
            if c2.exists() {
                return Some(c2);
            }
        }
    }

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(&rel);
    if manifest.exists() {
        return Some(manifest);
    }

    None
}

pub fn copy_to_clipboard(text: &str) -> anyhow::Result<()> {
    let mut clipboard = arboard::Clipboard::new()?;
    clipboard.set_text(text.to_string())?;
    Ok(())
}

pub fn open_external_url(url: &str) {
    let url = url.trim().to_string();
    if url.is_empty() {
        return;
    }
    tokio::spawn(async move {
        #[cfg(target_os = "linux")]
        let _ = Command::new("xdg-open").arg(&url).spawn();
        #[cfg(target_os = "macos")]
        let _ = Command::new("open").arg(&url).spawn();
        #[cfg(target_os = "windows")]
        let _ = Command::new("cmd").args(["/C", "start", "", &url]).spawn();
    });
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderPickResult {
    Selected(PathBuf),
    Cancelled,
    Unavailable,
}

pub async fn pick_folder_dialog() -> FolderPickResult {
    #[cfg(target_os = "linux")]
    {
        let is_kde = std::env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .to_ascii_uppercase()
            .contains("KDE");
        let candidates: [(&str, &[&str]); 2] = if is_kde {
            [
                ("kdialog", &["--getexistingdirectory", "."]),
                (
                    "zenity",
                    &[
                        "--file-selection",
                        "--directory",
                        "--title=Open Project Folder",
                    ],
                ),
            ]
        } else {
            [
                (
                    "zenity",
                    &[
                        "--file-selection",
                        "--directory",
                        "--title=Open Project Folder",
                    ],
                ),
                ("kdialog", &["--getexistingdirectory", "."]),
            ]
        };

        for (bin, args) in candidates {
            if let Ok(out) = Command::new(bin).args(args).output().await {
                if out.status.success() {
                    let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if !p.is_empty() {
                        return FolderPickResult::Selected(PathBuf::from(p));
                    }
                }
                // User cancelled or closed the dialog — do NOT fall through to another dialog.
                return FolderPickResult::Cancelled;
            }
        }
        FolderPickResult::Unavailable
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("osascript")
            .args([
                "-e",
                "POSIX path of (choose folder with prompt \"Open Project Folder\")",
            ])
            .output()
            .await
        {
            if out.status.success() {
                let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !p.is_empty() {
                    return FolderPickResult::Selected(PathBuf::from(p));
                }
            }
            return FolderPickResult::Cancelled;
        }
        FolderPickResult::Unavailable
    }
    #[cfg(target_os = "windows")]
    {
        let script = r#"Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.FolderBrowserDialog; if ($d.ShowDialog() -eq 'OK') { Write-Output $d.SelectedPath }"#;
        if let Ok(out) = Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .output()
            .await
        {
            if out.status.success() {
                let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !p.is_empty() {
                    return FolderPickResult::Selected(PathBuf::from(p));
                }
            }
            return FolderPickResult::Cancelled;
        }
        FolderPickResult::Unavailable
    }
}

pub async fn pick_image_files_dialog() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = Command::new("zenity")
            .args([
                "--file-selection",
                "--multiple",
                "--separator=\n",
                "--title=Attach Images",
                "--file-filter=Images | *.png *.jpg *.jpeg *.webp *.gif",
            ])
            .output()
            .await
            && out.status.success()
        {
            return String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty())
                .map(PathBuf::from)
                .collect();
        }
        Vec::new()
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("osascript")
            .args([
                "-e",
                "set f to choose file of type {\"public.image\"} with prompt \"Attach Image\"",
                "-e",
                "POSIX path of f",
            ])
            .output()
            .await
            && out.status.success()
        {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return vec![PathBuf::from(p)];
            }
        }
        Vec::new()
    }
    #[cfg(target_os = "windows")]
    {
        let script = r#"Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Filter = 'Images|*.png;*.jpg;*.jpeg;*.webp;*.gif'; $d.Multiselect = $true; if ($d.ShowDialog() -eq 'OK') { $d.FileNames }"#;
        if let Ok(out) = Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .output()
            .await
            && out.status.success()
        {
            return String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty())
                .map(PathBuf::from)
                .collect();
        }
        Vec::new()
    }
}

pub fn load_image_attachment(path: &Path) -> anyhow::Result<(String, ImageAttachment)> {
    let bytes = std::fs::read(path)?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("png")
        .to_ascii_lowercase();
    let mime = match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => "image/png",
    };
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("image")
        .to_string();
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok((name, ImageAttachment::new(mime.to_string(), b64)))
}
