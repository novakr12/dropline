use std::ffi::OsStr;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
const NOTIFICATION_LIFETIME: std::time::Duration = std::time::Duration::from_secs(60 * 60);
#[cfg(target_os = "windows")]
const SCRIPT_TYPES: [&str; 8] = ["jar", "pl", "ps1", "py", "pyw", "pyz", "rb", "sh"];

pub fn validate_open_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("URL is empty".to_string());
    }
    if trimmed.len() > 4096 {
        return Err("URL exceeds maximum length".to_string());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_ascii_whitespace())
    {
        return Err("URL contains invalid whitespace or control characters".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return Err("only http:// and https:// URLs are allowed".to_string());
    }
    Ok(trimmed.to_string())
}

#[cfg(any(target_os = "linux", test))]
fn escape_notify_send_body(body: &str) -> std::borrow::Cow<'_, str> {
    // notify-send runs the body through g_strcompress, which interprets backslash escapes.
    if body.contains('\\') {
        std::borrow::Cow::Owned(body.replace('\\', "\\\\"))
    } else {
        std::borrow::Cow::Borrowed(body)
    }
}

pub fn send_notification(title: &str, body: &str) {
    #[cfg(target_os = "linux")]
    {
        let escaped = escape_notify_send_body(body);
        let args = [
            OsStr::new("-a"),
            OsStr::new("Dropline"),
            OsStr::new("--"),
            OsStr::new(title),
            OsStr::new(escaped.as_ref()),
        ];
        let _ = spawn_detached("notify-send", &args);
    }
    #[cfg(not(target_os = "linux"))]
    tell_tray(TrayNote::Message { title, body });
}

#[cfg(not(target_os = "linux"))]
pub enum TrayNote<'a> {
    Message { title: &'a str, body: &'a str },
    Progress(&'a str),
}

#[cfg(not(target_os = "linux"))]
static TRAY: std::sync::OnceLock<fn(TrayNote)> = std::sync::OnceLock::new();

#[cfg(not(target_os = "linux"))]
pub fn set_tray(show: fn(TrayNote)) {
    let _ = TRAY.set(show);
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn tell_tray(note: TrayNote) {
    if let Some(show) = TRAY.get() {
        show(note);
    }
}

#[cfg(not(target_os = "linux"))]
pub async fn send_file_notification(title: &str, body: &str, _paths: &[PathBuf]) {
    send_notification(title, body);
}

#[cfg(target_os = "linux")]
pub async fn send_file_notification(title: &str, body: &str, paths: &[PathBuf]) {
    let Some(first) = paths.first() else {
        return;
    };
    let mut command = tokio::process::Command::new("notify-send");
    command.args(["-a", "Dropline"]);
    if paths.len() == 1 {
        command.arg("--action=open=Open");
    }
    let escaped = escape_notify_send_body(body);
    command
        .args(["--action=folder=Open Folder", "--", title, escaped.as_ref()])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let Ok(shown) = tokio::time::timeout(NOTIFICATION_LIFETIME, command.output()).await else {
        return;
    };
    let choice = match shown {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).trim().to_string(),
        _ => return send_notification(title, body),
    };
    let opened = match choice.as_str() {
        "open" => open_file(first).map(drop),
        "folder" => open_folder_of(first),
        _ => Ok(()),
    };
    if let Err(reason) = opened {
        send_notification("Dropline", &reason);
    }
}

pub fn open_url_safely(raw: &str) -> Result<(), String> {
    launch(validate_open_url(raw)?.as_ref())
}

pub fn open_file(path: &Path) -> Result<&'static str, String> {
    if !path.is_file() {
        return Err("The file was moved or deleted".to_string());
    }
    if may_run_code(path) {
        open_folder_of(path)?;
        return Ok("This file could run a program, so its folder was opened instead");
    }
    launch(path.as_os_str())?;
    Ok("Opened file")
}

pub fn open_folder_of(path: &Path) -> Result<(), String> {
    match path.parent() {
        Some(folder) if folder.is_dir() => launch(folder.join("").as_os_str()),
        _ => Err("The folder was moved or deleted".to_string()),
    }
}

#[cfg(target_os = "windows")]
fn wide(text: &OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    text.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(target_os = "windows")]
fn may_run_code(path: &Path) -> bool {
    #[link(name = "shlwapi")]
    unsafe extern "system" {
        fn AssocIsDangerous(extension: *const u16) -> i32;
    }
    let Some(extension) = plain_extension(path) else {
        return true;
    };
    SCRIPT_TYPES.contains(&extension.as_str())
        || unsafe { AssocIsDangerous(wide(format!(".{extension}").as_ref()).as_ptr()) != 0 }
}

#[cfg(any(target_os = "windows", test))]
fn plain_extension(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let (_, extension) = name.trim_end_matches(['.', ' ']).rsplit_once('.')?;
    let plain = !extension.is_empty() && extension.chars().all(|c| c.is_ascii_alphanumeric());
    plain.then(|| extension.to_ascii_lowercase())
}

#[cfg(not(target_os = "windows"))]
fn may_run_code(_path: &Path) -> bool {
    false
}

#[cfg(target_os = "windows")]
fn launch(target: &OsStr) -> Result<(), String> {
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: *mut std::ffi::c_void,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show_cmd: i32,
        ) -> isize;
    }
    const SW_SHOWNORMAL: i32 = 1;
    let target = wide(target);
    let code = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            std::ptr::null(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if code <= 32 {
        return Err(format!("Windows could not open it (code {code})"));
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn spawn_detached(program: &str, args: &[&OsStr]) -> Result<(), String> {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let _enter = handle.enter();
        let mut child = tokio::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("{program}: {e}"))?;
        handle.spawn(async move {
            let _ = child.wait().await;
        });
        return Ok(());
    }
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;
    let _ = std::thread::Builder::new()
        .name("dropline-reap".to_string())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn launch(target: &OsStr) -> Result<(), String> {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    spawn_detached(program, &[target])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_program_names_are_not_mistaken_for_plain_files() {
        let extension = |name: &str| plain_extension(&Path::new("/in").join(name));
        assert_eq!(extension("photo.JPG").as_deref(), Some("jpg"));
        assert_eq!(extension("a.pdf.exe. ").as_deref(), Some("exe"));
        assert_eq!(extension(".bat").as_deref(), Some("bat"));
        assert_eq!(extension("report"), None);
        assert_eq!(extension("report.foo bar"), None);
    }

    #[test]
    fn notify_send_body_doubles_backslashes_without_allocating_for_plain_text() {
        let plain = escape_notify_send_body("hello world");
        assert!(matches!(plain, std::borrow::Cow::Borrowed("hello world")));
        assert_eq!(
            escape_notify_send_body(r"C:\new\test\303").as_ref(),
            r"C:\\new\\test\\303"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_detached_runs_and_reaps_children() {
        spawn_detached("true", &[]).unwrap();
        std::thread::spawn(|| {
            spawn_detached("true", &[]).unwrap();
        })
        .join()
        .unwrap();
        assert!(spawn_detached("dropline-no-such-binary-xyz", &[]).is_err());
    }
}
