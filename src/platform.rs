use std::path::{Path, PathBuf};
use std::process::Stdio;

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
        let mut candidates = vec![dir.join(&rel)];
        // Installed Linux layout: /usr/bin/<exe> + /usr/share/<app>/extensions/...
        if let Some(prefix) = dir.parent() {
            candidates.push(
                prefix
                    .join("share")
                    .join("pi-coding-agent-desktop")
                    .join(&rel),
            );
        }
        // macOS app bundle layout: Contents/MacOS/<exe> + Contents/Resources/extensions/...
        candidates.push(
            dir.parent()
                .map(|contents| contents.join("Resources").join(&rel))
                .unwrap_or_else(|| dir.join("Resources").join(&rel)),
        );
        if let Some(p2) = dir.parent().and_then(|p| p.parent()) {
            candidates.push(p2.join(&rel));
        }
        for candidate in candidates {
            if candidate.exists() {
                return Some(candidate);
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
    open_system_target(url);
}

pub fn open_system_target(target: &str) {
    let target = target.trim().to_string();
    if target.is_empty() {
        return;
    }
    tokio::spawn(async move {
        #[cfg(target_os = "linux")]
        let _ = Command::new("xdg-open").arg(&target).spawn();
        #[cfg(target_os = "macos")]
        let _ = Command::new("open").arg(&target).spawn();
        #[cfg(target_os = "windows")]
        let _ = Command::new("cmd")
            .args(["/C", "start", "", &target])
            .spawn();
    });
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderPickResult {
    Selected(Vec<PathBuf>),
    Cancelled,
    Unavailable,
}

/// Pick one or more project folders. The first selected folder becomes the project root.
pub async fn pick_folders_dialog() -> FolderPickResult {
    pick_folders_dialog_localized("Open Project Folder").await
}

pub async fn pick_folders_dialog_localized(title: &str) -> FolderPickResult {
    #[cfg(target_os = "linux")]
    {
        // Zenity supports selecting multiple directories in one dialog.
        let title_arg = format!("--title={title}");
        if let Ok(out) = Command::new("zenity")
            .args([
                "--file-selection",
                "--directory",
                "--multiple",
                "--separator=\n",
                &title_arg,
            ])
            .output()
            .await
        {
            if out.status.success() {
                let paths: Vec<PathBuf> = String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(|l| l.trim())
                    .filter(|l| !l.is_empty())
                    .map(PathBuf::from)
                    .collect();
                if paths.is_empty() {
                    return FolderPickResult::Cancelled;
                }
                return FolderPickResult::Selected(paths);
            }
            return FolderPickResult::Cancelled;
        }
        // KDialog only exposes a single-directory picker.
        if let Ok(out) = Command::new("kdialog")
            .args(["--getexistingdirectory", ".", "--title", title])
            .output()
            .await
        {
            if out.status.success() {
                let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !p.is_empty() {
                    return FolderPickResult::Selected(vec![PathBuf::from(p)]);
                }
            }
            return FolderPickResult::Cancelled;
        }
        FolderPickResult::Unavailable
    }
    #[cfg(target_os = "macos")]
    {
        let escaped = title.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!("POSIX path of (choose folder with prompt \"{escaped}\")");
        if let Ok(out) = Command::new("osascript")
            .args(["-e", &script])
            .output()
            .await
        {
            if out.status.success() {
                let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !p.is_empty() {
                    return FolderPickResult::Selected(vec![PathBuf::from(p)]);
                }
            }
            return FolderPickResult::Cancelled;
        }
        FolderPickResult::Unavailable
    }
    #[cfg(target_os = "windows")]
    {
        let _ = title;
        let script = r#"Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.FolderBrowserDialog; if ($d.ShowDialog() -eq 'OK') { Write-Output $d.SelectedPath }"#;
        if let Ok(out) = Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .output()
            .await
        {
            if out.status.success() {
                let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !p.is_empty() {
                    return FolderPickResult::Selected(vec![PathBuf::from(p)]);
                }
            }
            return FolderPickResult::Cancelled;
        }
        FolderPickResult::Unavailable
    }
}

/// Send a desktop notification without blocking the caller.
pub fn send_system_notification(title: &str, body: &str) {
    let title: String = title.trim().chars().take(120).collect();
    let body: String = body.trim().chars().take(320).collect();
    if title.is_empty() && body.is_empty() {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("notify-send")
            .args(["-a", "Pi Desktop", "--", &title, &body])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("osascript")
            .args([
                "-e",
                "on run argv",
                "-e",
                "display notification (item 2 of argv) with title (item 1 of argv)",
                "-e",
                "end run",
                "--",
                &title,
                &body,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let script = r#"Add-Type -AssemblyName System.Windows.Forms; $n = New-Object System.Windows.Forms.NotifyIcon; $n.Icon = [System.Drawing.SystemIcons]::Information; $n.Visible = $true; $n.ShowBalloonTip(5000, $env:PI_DESKTOP_NOTIFY_TITLE, $env:PI_DESKTOP_NOTIFY_BODY, 'Info'); Start-Sleep -Milliseconds 6000; $n.Dispose()"#;
        let _ = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .env("PI_DESKTOP_NOTIFY_TITLE", &title)
            .env("PI_DESKTOP_NOTIFY_BODY", &body)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (title, body);
    }
}

pub async fn pick_session_file_dialog() -> Option<PathBuf> {
    pick_session_file_dialog_localized("Import Pi Session", "Pi Session (*.jsonl)", "All files")
        .await
}

#[cfg(any(target_os = "linux", test))]
fn should_fallback_after_zenity(code: Option<i32>) -> bool {
    matches!(code, Some(c) if c != 0 && c != 1 && c != 5)
}

pub async fn pick_session_file_dialog_localized(
    title: &str,
    session_filter: &str,
    all_filter: &str,
) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let title_arg = format!("--title={title}");
        let session_arg = format!("--file-filter={session_filter} | *.jsonl");
        let all_arg = format!("--file-filter={all_filter} | *");
        if let Ok(out) = Command::new("zenity")
            .args(["--file-selection", &title_arg, &session_arg, &all_arg])
            .output()
            .await
        {
            if out.status.success() {
                let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return (!path.is_empty()).then(|| PathBuf::from(path));
            }
            if !should_fallback_after_zenity(out.status.code()) {
                return None;
            }
        }
        let kfilter = format!("*.jsonl|{session_filter}");
        if let Ok(out) = Command::new("kdialog")
            .args(["--getopenfilename", ".", &kfilter, "--title", title])
            .output()
            .await
            && out.status.success()
        {
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return (!path.is_empty()).then(|| PathBuf::from(path));
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (session_filter, all_filter);
        let escaped = title.replace('\\', "\\\\").replace('"', "\\\"");
        let prompt = format!("set f to choose file with prompt \"{escaped}\"");
        if let Ok(out) = Command::new("osascript")
            .args(["-e", &prompt, "-e", "POSIX path of f"])
            .output()
            .await
            && out.status.success()
        {
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return (!path.is_empty()).then(|| PathBuf::from(path));
        }
        None
    }
    #[cfg(target_os = "windows")]
    {
        let _ = (title, session_filter, all_filter);
        let script = r#"Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Filter = 'Pi Session (*.jsonl)|*.jsonl|All files|*.*'; if ($d.ShowDialog() -eq 'OK') { $d.FileName }"#;
        if let Ok(out) = Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .output()
            .await
            && out.status.success()
        {
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return (!path.is_empty()).then(|| PathBuf::from(path));
        }
        None
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (title, session_filter, all_filter);
        None
    }
}

pub async fn pick_image_files_dialog() -> Vec<PathBuf> {
    pick_image_files_dialog_localized("Attach Images", "Images").await
}

pub async fn pick_image_files_dialog_localized(title: &str, images_filter: &str) -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let title_arg = format!("--title={title}");
        let filter_arg = format!("--file-filter={images_filter} | *.png *.jpg *.jpeg *.webp *.gif");
        if let Ok(out) = Command::new("zenity")
            .args([
                "--file-selection",
                "--multiple",
                "--separator=\n",
                &title_arg,
                &filter_arg,
            ])
            .output()
            .await
        {
            if out.status.success() {
                return String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(|l| l.trim())
                    .filter(|l| !l.is_empty())
                    .map(PathBuf::from)
                    .collect();
            }
            if !should_fallback_after_zenity(out.status.code()) {
                return Vec::new();
            }
        }
        let kfilter = format!("*.png *.jpg *.jpeg *.webp *.gif|{images_filter}");
        if let Ok(out) = Command::new("kdialog")
            .args([
                "--getopenfilename",
                ".",
                &kfilter,
                "--multiple",
                "--separate-output",
                "--title",
                title,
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
        let _ = images_filter;
        let escaped = title.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!(
            "set fs to choose file of type {{\"public.image\"}} with prompt \"{escaped}\" with multiple selections allowed"
        );
        if let Ok(out) = Command::new("osascript")
            .args([
                "-e",
                &script,
                "-e",
                "set out to \"\"",
                "-e",
                "repeat with f in fs",
                "-e",
                "set out to out & (POSIX path of f) & linefeed",
                "-e",
                "end repeat",
                "-e",
                "return out",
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
    #[cfg(target_os = "windows")]
    {
        let _ = (title, images_filter);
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

const MAX_IMAGE_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;
const MAX_INLINE_TEXT_ATTACHMENT_BYTES: u64 = 32 * 1024;

#[derive(Debug, Clone)]
pub enum LoadedAttachment {
    Image {
        name: String,
        attachment: ImageAttachment,
    },
    File {
        name: String,
        path: PathBuf,
        size: u64,
        text_content: Option<String>,
    },
}

pub fn is_sensitive_attachment_path(path: &Path) -> bool {
    for comp in path.components() {
        let s = comp.as_os_str().to_string_lossy().to_ascii_lowercase();
        if s == ".ssh" || s == ".gnupg" {
            return true;
        }
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    if lower == ".env"
        || lower.starts_with(".env.")
        || matches!(
            lower.as_str(),
            "auth.json" | "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa"
        )
    {
        return true;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    matches!(ext.as_deref(), Some("pem" | "key" | "p12" | "pfx"))
}

pub async fn pick_attachment_files_dialog_localized(
    title: &str,
    all_filter: &str,
    images_filter: &str,
) -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let title_arg = format!("--title={title}");
        let all_arg = format!("--file-filter={all_filter} | *");
        let img_arg = format!("--file-filter={images_filter} | *.png *.jpg *.jpeg *.webp *.gif");
        if let Ok(out) = Command::new("zenity")
            .args([
                "--file-selection",
                "--multiple",
                "--separator=\n",
                &title_arg,
                &all_arg,
                &img_arg,
            ])
            .output()
            .await
        {
            if out.status.success() {
                return String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(|l| l.trim())
                    .filter(|l| !l.is_empty())
                    .map(PathBuf::from)
                    .collect();
            }
            if !should_fallback_after_zenity(out.status.code()) {
                return Vec::new();
            }
        }
        let kfilter = format!("*.*|{all_filter}\n*.png *.jpg *.jpeg *.webp *.gif|{images_filter}");
        if let Ok(out) = Command::new("kdialog")
            .args([
                "--getopenfilename",
                ".",
                &kfilter,
                "--multiple",
                "--separate-output",
                "--title",
                title,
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
        let _ = (all_filter, images_filter);
        let escaped = title.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!(
            "set fs to choose file with prompt \"{escaped}\" with multiple selections allowed"
        );
        if let Ok(out) = Command::new("osascript")
            .args([
                "-e",
                &script,
                "-e",
                "set out to \"\"",
                "-e",
                "repeat with f in fs",
                "-e",
                "set out to out & (POSIX path of f) & linefeed",
                "-e",
                "end repeat",
                "-e",
                "return out",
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
    #[cfg(target_os = "windows")]
    {
        let _ = (title, all_filter, images_filter);
        let script = r#"Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Filter = 'All files|*.*|Images|*.png;*.jpg;*.jpeg;*.webp;*.gif'; $d.Multiselect = $true; if ($d.ShowDialog() -eq 'OK') { $d.FileNames }"#;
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
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (title, all_filter, images_filter);
        Vec::new()
    }
}

pub fn load_file_attachment(path: &Path) -> anyhow::Result<LoadedAttachment> {
    if is_sensitive_attachment_path(path) {
        anyhow::bail!("Refusing to attach sensitive credential file");
    }
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        anyhow::bail!("Only regular files can be attached");
    }
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if is_sensitive_attachment_path(&canonical) {
        anyhow::bail!("Refusing to attach sensitive credential file");
    }
    let size = meta.len();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif") {
        if size > MAX_IMAGE_ATTACHMENT_BYTES {
            anyhow::bail!("Image file exceeds 20 MiB limit");
        }
        let (name, attachment) = load_image_attachment(&canonical)?;
        return Ok(LoadedAttachment::Image { name, attachment });
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file")
        .to_string();
    let text_content = if size <= MAX_INLINE_TEXT_ATTACHMENT_BYTES {
        let bytes = std::fs::read(&canonical)?;
        if !bytes.contains(&0) {
            String::from_utf8(bytes).ok()
        } else {
            None
        }
    } else {
        None
    };
    Ok(LoadedAttachment::File {
        name,
        path: canonical,
        size,
        text_content,
    })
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

#[cfg(test)]
mod tests {
    use super::should_fallback_after_zenity;

    #[test]
    fn zenity_cancel_and_timeout_do_not_fallback_to_kdialog() {
        assert!(!should_fallback_after_zenity(Some(0)));
        assert!(!should_fallback_after_zenity(Some(1)));
        assert!(!should_fallback_after_zenity(Some(5)));
        assert!(!should_fallback_after_zenity(None));
        assert!(should_fallback_after_zenity(Some(255)));
        assert!(should_fallback_after_zenity(Some(127)));
    }
}
