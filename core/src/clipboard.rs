use crate::protocol::ClipboardKind;
use crate::{MAX_CLIPBOARD_BYTES, sha256_hex, unix_now_ms};
use std::time::{Duration, Instant};

/// Ignore remotely pushed clipboard payloads older than 2 minutes.
pub const CLIPBOARD_STALE_MS: u64 = 120_000;
/// Cap automatically broadcast clipboard PNGs at 4 MiB (manual sends still allow 16 MiB).
pub const MAX_AUTO_SYNC_IMAGE_BYTES: usize = 4 * 1024 * 1024;

/// Returns true if Wayland clipboard MIME types indicate concealed password-manager content.
pub fn is_sensitive_wayland_types(types: &str) -> bool {
    types.lines().any(|raw| {
        let lower = raw.trim().to_ascii_lowercase();
        lower == "x-kde-passwordmanagerhint"
            || lower == "application/x-password"
            || lower.contains("passwordmanager")
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardPayload {
    Text(String),
    ImagePng(Vec<u8>),
}

impl ClipboardPayload {
    pub fn kind(&self) -> ClipboardKind {
        match self {
            Self::Text(_) => ClipboardKind::Text,
            Self::ImagePng(_) => ClipboardKind::ImagePng,
        }
    }

    pub fn raw_bytes(&self) -> &[u8] {
        match self {
            Self::Text(s) => s.as_bytes(),
            Self::ImagePng(b) => b,
        }
    }

    pub fn sha256_hex(&self) -> String {
        sha256_hex(self.raw_bytes())
    }

    pub fn preview(&self) -> String {
        match self {
            Self::Text(s) => {
                let first_line = s.lines().next().unwrap_or("").trim();
                let mut out: String = first_line.chars().take(64).collect();
                if first_line.chars().count() > 64 || s.lines().count() > 1 {
                    out.push('…');
                }
                if out.is_empty() {
                    "(empty text)".to_string()
                } else {
                    out
                }
            }
            Self::ImagePng(b) => format!("Image ({})", crate::format_bytes(b.len() as u64)),
        }
    }
}

/// Prevents clipboard echo loops and rejects stale/older remote writes.
#[derive(Debug, Default)]
pub struct ClipboardGuard {
    last_hash: Option<String>,
    last_remote_write: Option<Instant>,
    last_local_change_ms: u64,
}

impl ClipboardGuard {
    pub fn record_remote_write(&mut self, hash: String) {
        self.last_hash = Some(hash);
        self.last_remote_write = Some(Instant::now());
    }

    pub fn should_broadcast(&mut self, hash: &str) -> bool {
        if self.last_hash.as_deref() == Some(hash) {
            return false;
        }
        if let Some(t) = self.last_remote_write
            && t.elapsed() < Duration::from_millis(250)
        {
            return false;
        }
        self.last_hash = Some(hash.to_string());
        self.last_local_change_ms = unix_now_ms();
        true
    }

    /// Returns true if an incoming remote clipboard payload should overwrite the local clipboard.
    pub fn should_accept_remote(&self, hash: &str, copied_at_ms: Option<u64>, now_ms: u64) -> bool {
        if self.last_hash.as_deref() == Some(hash) {
            return false;
        }
        if let Some(ts) = copied_at_ms {
            if now_ms.saturating_sub(ts) > CLIPBOARD_STALE_MS {
                return false;
            }
            if self.last_local_change_ms > 0 && ts.saturating_add(2_000) < self.last_local_change_ms
            {
                return false;
            }
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn set_last_local_change_ms(&mut self, ms: u64) {
        self.last_local_change_ms = ms;
    }
}

pub fn read_clipboard() -> Option<ClipboardPayload> {
    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && let Some(payload) = read_wayland_clipboard()
    {
        return Some(payload);
    }
    read_arboard_clipboard()
}

pub fn write_clipboard(payload: &ClipboardPayload) -> Result<(), String> {
    if payload.raw_bytes().len() > MAX_CLIPBOARD_BYTES {
        return Err("clipboard payload exceeds 16 MB limit".to_string());
    }
    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_DISPLAY").is_some() && write_wayland_clipboard(payload).is_ok() {
        return Ok(());
    }
    write_arboard_clipboard(payload)
}

/// Async clipboard read with a timeout so a hung clipboard owner cannot stall a worker.
pub async fn read_clipboard_async() -> Option<ClipboardPayload> {
    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && let Ok(Some(payload)) =
            tokio::time::timeout(Duration::from_millis(1500), read_wayland_clipboard_async()).await
    {
        return Some(payload);
    }
    tokio::time::timeout(
        Duration::from_millis(1500),
        tokio::task::spawn_blocking(read_arboard_clipboard),
    )
    .await
    .ok()?
    .ok()?
}

/// Async clipboard write running on the blocking pool with a timeout.
pub async fn write_clipboard_async(payload: ClipboardPayload) -> Result<(), String> {
    tokio::time::timeout(
        Duration::from_secs(2),
        tokio::task::spawn_blocking(move || write_clipboard(&payload)),
    )
    .await
    .map_err(|_| "clipboard write timed out".to_string())?
    .map_err(|e| format!("clipboard worker: {e}"))?
}

#[cfg(target_os = "linux")]
async fn read_wayland_clipboard_async() -> Option<ClipboardPayload> {
    let types_out = tokio::process::Command::new("wl-paste")
        .arg("--list-types")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    if !types_out.status.success() {
        return None;
    }
    let types = String::from_utf8_lossy(&types_out.stdout);
    if is_sensitive_wayland_types(&types) {
        return None;
    }
    if types.lines().any(|t| t.trim() == "image/png") {
        let img = tokio::process::Command::new("wl-paste")
            .args(["--type", "image/png"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .ok()?;
        if img.status.success() && !img.stdout.is_empty() && img.stdout.len() <= MAX_CLIPBOARD_BYTES
        {
            return Some(ClipboardPayload::ImagePng(img.stdout));
        }
    }
    if types.lines().any(|t| t.trim().starts_with("text/plain")) {
        let txt = tokio::process::Command::new("wl-paste")
            .arg("--no-newline")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .ok()?;
        if txt.status.success() && !txt.stdout.is_empty() && txt.stdout.len() <= MAX_CLIPBOARD_BYTES
        {
            return Some(ClipboardPayload::Text(
                String::from_utf8_lossy(&txt.stdout).into_owned(),
            ));
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn read_wayland_clipboard() -> Option<ClipboardPayload> {
    let types_out = std::process::Command::new("wl-paste")
        .arg("--list-types")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !types_out.status.success() {
        return None;
    }
    let types = String::from_utf8_lossy(&types_out.stdout);
    if is_sensitive_wayland_types(&types) {
        return None;
    }
    if types.lines().any(|t| t.trim() == "image/png") {
        let img = std::process::Command::new("wl-paste")
            .args(["--type", "image/png"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if img.status.success() && !img.stdout.is_empty() && img.stdout.len() <= MAX_CLIPBOARD_BYTES
        {
            return Some(ClipboardPayload::ImagePng(img.stdout));
        }
    }
    if types.lines().any(|t| t.trim().starts_with("text/plain")) {
        let txt = std::process::Command::new("wl-paste")
            .arg("--no-newline")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if txt.status.success() && !txt.stdout.is_empty() && txt.stdout.len() <= MAX_CLIPBOARD_BYTES
        {
            let text = String::from_utf8_lossy(&txt.stdout).into_owned();
            return Some(ClipboardPayload::Text(text));
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn write_wayland_clipboard(payload: &ClipboardPayload) -> Result<(), String> {
    use std::io::Write;
    let mut cmd = std::process::Command::new("wl-copy");
    match payload {
        ClipboardPayload::Text(_) => {}
        ClipboardPayload::ImagePng(_) => {
            cmd.args(["--type", "image/png"]);
        }
    }
    let mut child = cmd
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("wl-copy: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(payload.raw_bytes())
            .map_err(|e| format!("wl-copy write: {e}"))?;
    }
    let status = child.wait().map_err(|e| format!("wl-copy wait: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err("wl-copy exited non-zero".to_string())
    }
}

#[cfg(target_os = "windows")]
fn is_windows_clipboard_sensitive() -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClipboardFormatW(lpsz_format: *const u16) -> u32;
        fn IsClipboardFormatAvailable(format: u32) -> i32;
    }
    const EXCLUDE: &str = "ExcludeClipboardContentFromMonitorProcessing\0";
    let wide: Vec<u16> = EXCLUDE.encode_utf16().collect();
    // SAFETY: `wide` is NUL-terminated UTF-16 valid for the call; IsClipboardFormatAvailable takes a u32 format id.
    unsafe {
        let fmt = RegisterClipboardFormatW(wide.as_ptr());
        fmt != 0 && IsClipboardFormatAvailable(fmt) != 0
    }
}

fn read_arboard_clipboard() -> Option<ClipboardPayload> {
    #[cfg(target_os = "windows")]
    if is_windows_clipboard_sensitive() {
        return None;
    }
    let mut cb = arboard::Clipboard::new().ok()?;
    if let Ok(text) = cb.get_text()
        && !text.is_empty()
        && text.len() <= MAX_CLIPBOARD_BYTES
    {
        return Some(ClipboardPayload::Text(text));
    }
    if let Ok(img) = cb.get_image()
        && let Some(buf) =
            image::RgbaImage::from_raw(img.width as u32, img.height as u32, img.bytes.into_owned())
    {
        let mut png = Vec::new();
        let mut cursor = std::io::Cursor::new(&mut png);
        if image::DynamicImage::ImageRgba8(buf)
            .write_to(&mut cursor, image::ImageFormat::Png)
            .is_ok()
            && png.len() <= MAX_CLIPBOARD_BYTES
        {
            return Some(ClipboardPayload::ImagePng(png));
        }
    }
    None
}

fn write_arboard_clipboard(payload: &ClipboardPayload) -> Result<(), String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| format!("clipboard init: {e}"))?;
    match payload {
        ClipboardPayload::Text(text) => cb
            .set_text(text.clone())
            .map_err(|e| format!("clipboard set text: {e}")),
        ClipboardPayload::ImagePng(bytes) => {
            let decoded = image::load_from_memory(bytes).map_err(|e| format!("decode png: {e}"))?;
            let rgba = decoded.to_rgba8();
            let (width, height) = rgba.dimensions();
            cb.set_image(arboard::ImageData {
                width: width as usize,
                height: height as usize,
                bytes: std::borrow::Cow::Owned(rgba.into_raw()),
            })
            .map_err(|e| format!("clipboard set image: {e}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_sensitive_wayland_clipboard_hints() {
        assert!(is_sensitive_wayland_types(
            "text/plain;charset=utf-8\nx-kde-passwordManagerHint\n"
        ));
        assert!(is_sensitive_wayland_types("application/x-password\n"));
        assert!(is_sensitive_wayland_types(
            "UTF8_STRING\nX-KDE-PasswordManagerHint"
        ));
        assert!(!is_sensitive_wayland_types(
            "text/plain;charset=utf-8\nimage/png\n"
        ));
    }

    #[test]
    fn guard_rejects_duplicate_stale_and_older_remote_clips() {
        let mut guard = ClipboardGuard::default();
        let now = 500_000u64;
        guard.record_remote_write("hash-a".to_string());
        guard.set_last_local_change_ms(now - 10_000);

        // Duplicate rejected
        assert!(!guard.should_accept_remote("hash-a", Some(now), now));
        // Stale (> 2 min) rejected
        assert!(!guard.should_accept_remote("hash-b", Some(now - CLIPBOARD_STALE_MS - 1), now));
        // Older than local copy (beyond 2s skew margin) rejected
        assert!(!guard.should_accept_remote("hash-b", Some(now - 15_000), now));
        // Fresh copy accepted
        assert!(guard.should_accept_remote("hash-b", Some(now - 1_000), now));
        // Legacy peer without timestamp accepted if not duplicate
        assert!(guard.should_accept_remote("hash-c", None, now));
    }
}
