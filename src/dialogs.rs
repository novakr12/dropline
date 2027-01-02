use std::path::PathBuf;

#[cfg(any(target_os = "windows", test))]
const WINDOWS_PICK_FILES_SCRIPT: &str = "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Multiselect = $true; if ($d.ShowDialog() -eq 'OK') { $d.FileNames }";

#[cfg(any(target_os = "windows", test))]
const WINDOWS_PICK_FOLDER_SCRIPT: &str = "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.FolderBrowserDialog; if ($d.ShowDialog() -eq 'OK') { $d.SelectedPath }";

fn parse_dialog_paths(stdout: &[u8]) -> Vec<PathBuf> {
    let text = String::from_utf8_lossy(stdout);
    text.strip_prefix('\u{feff}')
        .unwrap_or(&text)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect()
}

pub async fn pick_files_dialog() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        if let Some(paths) = portal_pick_files().await {
            return paths;
        }
        tokio::task::spawn_blocking(fallback_pick_files_linux)
            .await
            .unwrap_or_default()
    }
    #[cfg(target_os = "windows")]
    {
        tokio::task::spawn_blocking(|| {
            use std::os::windows::process::CommandExt;
            if let Ok(program) = dropline_core::own_folder::installed_program("powershell")
                && let Ok(out) = std::process::Command::new(program)
                    .args(["-NoProfile", "-Command", WINDOWS_PICK_FILES_SCRIPT])
                    .creation_flags(dropline_core::CREATE_NO_WINDOW)
                    .output()
                && out.status.success()
            {
                return parse_dialog_paths(&out.stdout);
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
                return parse_dialog_paths(&out.stdout);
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
        if let Some(folder) = portal_pick_folder(initial.clone()).await {
            return folder.into_iter().next();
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
            use std::os::windows::process::CommandExt;
            let program = dropline_core::own_folder::installed_program("powershell").ok()?;
            let out = std::process::Command::new(program)
                .args(["-NoProfile", "-Command", WINDOWS_PICK_FOLDER_SCRIPT])
                .creation_flags(dropline_core::CREATE_NO_WINDOW)
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            parse_dialog_paths(&out.stdout).into_iter().next()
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
            parse_dialog_paths(&out.stdout).into_iter().next()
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
async fn portal_pick(
    request: ashpd::desktop::file_chooser::OpenFileRequest,
) -> Option<Vec<PathBuf>> {
    match request.send().await.and_then(|request| request.response()) {
        Ok(picked) => Some(
            picked
                .uris()
                .iter()
                .filter_map(|uri| file_uri_to_path(uri.as_str()))
                .collect(),
        ),
        Err(ashpd::Error::Response(_)) => Some(Vec::new()),
        Err(_) => None,
    }
}

#[cfg(target_os = "linux")]
async fn portal_pick_files() -> Option<Vec<PathBuf>> {
    use ashpd::desktop::file_chooser::OpenFileRequest;
    portal_pick(
        OpenFileRequest::default()
            .title("Send Files")
            .multiple(true),
    )
    .await
}

#[cfg(target_os = "linux")]
async fn portal_pick_folder(initial: PathBuf) -> Option<Vec<PathBuf>> {
    use ashpd::desktop::file_chooser::OpenFileRequest;
    let mut request = OpenFileRequest::default()
        .title("Choose Download Folder")
        .directory(true);
    if initial.exists() {
        request = request.current_folder(&initial).ok()?;
    }
    portal_pick(request).await
}

#[cfg(target_os = "linux")]
fn command_pick(program: &str, args: &[&str]) -> Option<Vec<PathBuf>> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    match out.status.code() {
        Some(0) => Some(parse_dialog_paths(&out.stdout)),
        Some(1) => Some(Vec::new()),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn fallback_pick_files_linux() -> Vec<PathBuf> {
    command_pick(
        "kdialog",
        &["--getopenfilename", "--multiple", "--separate-output"],
    )
    .or_else(|| {
        command_pick(
            "zenity",
            &["--file-selection", "--multiple", "--separator=\n"],
        )
    })
    .unwrap_or_default()
}

#[cfg(target_os = "linux")]
fn fallback_pick_folder_linux(initial: &std::path::Path) -> Option<PathBuf> {
    let mut kdialog = vec!["--getexistingdirectory".to_string()];
    let mut zenity = vec!["--file-selection".to_string(), "--directory".to_string()];
    if initial.exists() {
        let start = initial.to_string_lossy();
        kdialog.push(start.to_string());
        zenity.push(format!("--filename={start}/"));
    }
    let pick = |program, args: &[String]| {
        command_pick(
            program,
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
        )
    };
    pick("kdialog", &kdialog)
        .or_else(|| pick("zenity", &zenity))?
        .into_iter()
        .next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powershell_scripts_force_utf8_stdout() {
        let prefix = "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8;";
        assert!(WINDOWS_PICK_FILES_SCRIPT.starts_with(prefix));
        assert!(WINDOWS_PICK_FOLDER_SCRIPT.starts_with(prefix));
    }

    #[test]
    fn parse_dialog_paths_strips_utf8_bom_and_preserves_unicode() {
        let out = "\u{feff}C:\\Users\\José\\a.pdf\r\nD:\\Фото\\img.png\r\n\r\n";
        assert_eq!(
            parse_dialog_paths(out.as_bytes()),
            vec![
                PathBuf::from(r"C:\Users\José\a.pdf"),
                PathBuf::from(r"D:\Фото\img.png"),
            ]
        );
        assert_eq!(
            parse_dialog_paths("\u{feff}\r\n".as_bytes()),
            Vec::<PathBuf>::new()
        );
    }

    #[cfg(target_os = "linux")]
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

    #[cfg(target_os = "linux")]
    #[test]
    fn closing_a_picker_counts_as_an_answer() {
        let pick = |script| command_pick("sh", &["-c", script]);
        assert_eq!(pick("exit 1"), Some(Vec::new()));
        assert_eq!(pick("exit 255"), None);
        assert_eq!(command_pick("dropline-no-such-picker", &[]), None);
        assert_eq!(
            pick("printf '/a b\\n/c\\n'"),
            Some(vec![PathBuf::from("/a b"), PathBuf::from("/c")])
        );
    }
}
