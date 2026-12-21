use crate::protocol::ClipboardKind;
use crate::{MAX_CLIPBOARD_BYTES, sha256_hex};
use std::time::{Duration, Instant};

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

/// Prevents clipboard echo loops when writing a remotely received payload.
#[derive(Debug, Default)]
pub struct ClipboardGuard {
    last_hash: Option<String>,
    last_remote_write: Option<Instant>,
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
        true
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

fn read_arboard_clipboard() -> Option<ClipboardPayload> {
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
