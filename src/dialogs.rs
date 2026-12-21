use std::path::PathBuf;

pub async fn pick_files_dialog() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(paths) = portal_pick_files().await {
            return paths;
        }
        tokio::task::spawn_blocking(fallback_pick_files_linux)
            .await
            .unwrap_or_default()
    }
    #[cfg(target_os = "windows")]
    {
        tokio::task::spawn_blocking(|| {
            let script = "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Multiselect = $true; if ($d.ShowDialog() -eq 'OK') { $d.FileNames }";
            if let Ok(out) = std::process::Command::new("powershell")
                .args(["-NoProfile", "-Command", script])
                .output()
                && out.status.success()
            {
                return String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| PathBuf::from(l.trim()))
                    .collect();
            }
            Vec::new()
        })
        .await
        .unwrap_or_default()
    }
    #[cfg(target_os = "macos")]
    {
        tokio::task::spawn_blocking(|| {
            let script = "POSIX path of (choose file with multiple selections allowed)";
            if let Ok(out) = std::process::Command::new("osascript")
                .args(["-e", script])
                .output()
                && out.status.success()
            {
                return String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| PathBuf::from(l.trim()))
                    .collect();
            }
            Vec::new()
        })
        .await
        .unwrap_or_default()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        Vec::new()
    }
}

pub async fn pick_folder_dialog(initial: PathBuf) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(folder) = portal_pick_folder(initial.clone()).await {
            return folder;
        }
        tokio::task::spawn_blocking(move || fallback_pick_folder_linux(&initial))
            .await
            .ok()
            .flatten()
    }
    #[cfg(target_os = "windows")]
    {
        let _ = initial;
        tokio::task::spawn_blocking(|| {
            let script = "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.FolderBrowserDialog; if ($d.ShowDialog() -eq 'OK') { $d.SelectedPath }";
            let out = std::process::Command::new("powershell")
                .args(["-NoProfile", "-Command", script])
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if path.is_empty() {
                None
            } else {
                Some(PathBuf::from(path))
            }
        })
        .await
        .ok()
        .flatten()
    }
    #[cfg(target_os = "macos")]
    {
        let _ = initial;
        tokio::task::spawn_blocking(|| {
            let out = std::process::Command::new("osascript")
                .args(["-e", "POSIX path of (choose folder)"])
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if path.is_empty() {
                None
            } else {
                Some(PathBuf::from(path))
            }
        })
        .await
        .ok()
        .flatten()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        let _ = initial;
        None
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let raw = uri.strip_prefix("file://")?;
    let path_part = raw.strip_prefix("localhost").unwrap_or(raw);
    if !path_part.starts_with('/') {
        return None;
    }
    let bytes = path_part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    Some(PathBuf::from(decoded))
}

#[cfg(target_os = "linux")]
async fn portal_pick_files() -> Result<Vec<PathBuf>, ashpd::Error> {
    use ashpd::desktop::file_chooser::OpenFileRequest;
    let resp = OpenFileRequest::default()
        .title("Send Files")
        .multiple(true)
        .send()
        .await?
        .response()?;
    Ok(resp
        .uris()
        .iter()
        .filter_map(|u| file_uri_to_path(u.as_str()))
        .collect())
}

#[cfg(target_os = "linux")]
async fn portal_pick_folder(initial: PathBuf) -> Result<Option<PathBuf>, ashpd::Error> {
    use ashpd::desktop::file_chooser::OpenFileRequest;
    let mut req = OpenFileRequest::default()
        .title("Choose Download Folder")
        .directory(true);
    if initial.exists() {
        req = req.current_folder(&initial)?;
    }
    let resp = req.send().await?.response()?;
    Ok(resp
        .uris()
        .iter()
        .find_map(|u| file_uri_to_path(u.as_str())))
}

#[cfg(target_os = "linux")]
fn fallback_pick_files_linux() -> Vec<PathBuf> {
    if let Ok(out) = std::process::Command::new("kdialog")
        .args(["--getopenfilename", "--multiple", "--separate-output"])
        .output()
        && out.status.success()
    {
        return String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| PathBuf::from(l.trim()))
            .collect();
    }
    if let Ok(out) = std::process::Command::new("zenity")
        .args(["--file-selection", "--multiple", "--separator=\n"])
        .output()
        && out.status.success()
    {
        return String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| PathBuf::from(l.trim()))
            .collect();
    }
    Vec::new()
}

#[cfg(target_os = "linux")]
fn fallback_pick_folder_linux(initial: &std::path::Path) -> Option<PathBuf> {
    let start = if initial.exists() {
        initial.to_string_lossy().into_owned()
    } else {
        String::new()
    };
    let mut kd = std::process::Command::new("kdialog");
    kd.arg("--getexistingdirectory");
    if !start.is_empty() {
        kd.arg(&start);
    }
    if let Ok(out) = kd.output()
        && out.status.success()
    {
        let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !p.is_empty() {
            return Some(PathBuf::from(p));
        }
    }
    let mut zn = std::process::Command::new("zenity");
    zn.args(["--file-selection", "--directory"]);
    if !start.is_empty() {
        zn.arg(format!("--filename={start}/"));
    }
    if let Ok(out) = zn.output()
        && out.status.success()
    {
        let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !p.is_empty() {
            return Some(PathBuf::from(p));
        }
    }
    None
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn file_uri_to_path_decodes_spaces_and_rejects_non_file() {
        assert_eq!(
            file_uri_to_path("file:///home/user/My%20Downloads/Dropline"),
            Some(PathBuf::from("/home/user/My Downloads/Dropline"))
        );
        assert_eq!(
            file_uri_to_path("file://localhost/tmp/a%20b.txt"),
            Some(PathBuf::from("/tmp/a b.txt"))
        );
        assert_eq!(file_uri_to_path("https://example.com/a"), None);
        assert_eq!(file_uri_to_path("file://relative"), None);
    }
}
