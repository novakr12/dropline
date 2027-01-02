use crate::protocol::ClipboardKind;
use crate::{MAX_CLIPBOARD_BYTES, sha256_hex};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Cap automatically broadcast clipboard PNGs at 4 MiB (manual sends still allow 16 MiB).
pub const MAX_AUTO_SYNC_IMAGE_BYTES: usize = 4 * 1024 * 1024;

/// Returns true if the offered clipboard types (Wayland or X11) indicate concealed password-manager content.
pub fn is_sensitive_clipboard_types(types: &str) -> bool {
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
                let text = s.trim();
                let first_line = text.lines().next().unwrap_or("").trim_end();
                let mut out: String = first_line.chars().take(64).collect();
                if first_line.chars().count() > 64 || text.lines().count() > 1 {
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

/// Prevents clipboard echo loops and keeps slow remote writes from replacing newer local copies.
#[derive(Debug, Default)]
pub struct ClipboardGuard {
    last_hash: Option<String>,
    last_remote_write: Option<Instant>,
    last_local_change: Option<Instant>,
    pub(crate) received_image: bool,
    /// Devices that did not get the latest content, true once they answered again.
    unsent: HashMap<String, bool>,
}

impl ClipboardGuard {
    pub fn record_remote_write(&mut self, hash: String) {
        if !self.is_latest(&hash) {
            self.unsent.clear();
        }
        self.last_hash = Some(hash);
        self.last_remote_write = Some(Instant::now());
    }

    pub fn should_broadcast(&mut self, hash: &str) -> bool {
        if self.is_latest(hash) {
            return false;
        }
        if let Some(t) = self.last_remote_write
            && t.elapsed() < Duration::from_millis(250)
        {
            return false;
        }
        self.unsent.clear();
        self.last_hash = Some(hash.to_string());
        self.last_local_change = Some(Instant::now());
        true
    }

    pub fn is_latest(&self, hash: &str) -> bool {
        self.last_hash.as_deref() == Some(hash)
    }

    /// Lets the same content be sent when it is copied again after a send that failed.
    pub fn forget_failed(&mut self, hash: &str) {
        if self.is_latest(hash) {
            self.last_hash = None;
        }
    }

    /// Remember that `fingerprint` still lacks this content, unless something newer was copied.
    pub(crate) fn record_unsent(&mut self, hash: &str, fingerprint: String) {
        if self.is_latest(hash) {
            self.unsent.insert(fingerprint, false);
        }
    }

    pub(crate) fn peer_answered(&mut self, fingerprint: &str) {
        if let Some(answered) = self.unsent.get_mut(fingerprint) {
            *answered = true;
        }
    }

    /// Take the devices that can be given `hash` now, each once per failed send.
    pub(crate) fn take_resends(&mut self, hash: &str) -> Vec<String> {
        if !self.is_latest(hash) {
            return Vec::new();
        }
        let ready = self.unsent.extract_if(|_, answered| *answered);
        ready.map(|(fingerprint, _)| fingerprint).collect()
    }

    /// Returns true if a remote clipboard payload that began arriving at `arrived` should
    /// overwrite the local clipboard. Only our own clock is used; device clocks may disagree.
    pub fn should_accept_remote(&self, arrived: Instant) -> bool {
        self.last_local_change.is_none_or(|t| t <= arrived)
    }
}

pub fn read_clipboard() -> Option<ClipboardPayload> {
    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && let Ok(found) = read_wayland_clipboard()
    {
        return found;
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
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        match tokio::time::timeout(Duration::from_millis(1500), read_wayland_clipboard_async())
            .await
        {
            Ok(Ok(found)) => return found,
            Ok(Err(WlPasteMissing)) => {}
            Err(_) => return None,
        }
    }
    read_arboard_clipboard_async().await
}

pub async fn read_arboard_clipboard_async() -> Option<ClipboardPayload> {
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
struct WlPasteMissing;

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaylandClipboardTarget<'a> {
    Text(&'a str),
    ImagePng,
}

/// Pick offered Wayland MIME types in preference order: plain text before PNG,
/// matching `read_arboard_clipboard` so spreadsheet copies sync text instead of an image.
#[cfg(target_os = "linux")]
fn wayland_clipboard_targets(types: &str) -> [Option<WaylandClipboardTarget<'_>>; 2] {
    let mut plain_utf8 = None;
    let mut plain = None;
    let mut plain_other = None;
    let mut has_png = false;

    for line in types.lines().map(str::trim) {
        if line == "image/png" {
            has_png = true;
        } else if line.eq_ignore_ascii_case("text/plain;charset=utf-8") {
            plain_utf8 = Some(line);
        } else if line == "text/plain" {
            plain = Some(line);
        } else if plain_other.is_none() && line.starts_with("text/plain") {
            plain_other = Some(line);
        }
    }

    [
        plain_utf8
            .or(plain)
            .or(plain_other)
            .map(WaylandClipboardTarget::Text),
        has_png.then_some(WaylandClipboardTarget::ImagePng),
    ]
}

#[cfg(target_os = "linux")]
async fn read_wayland_clipboard_async() -> Result<Option<ClipboardPayload>, WlPasteMissing> {
    let types_out = tokio::process::Command::new("wl-paste")
        .arg("--list-types")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|_| WlPasteMissing)?;
    if !types_out.status.success() {
        return Ok(None);
    }
    let types = String::from_utf8_lossy(&types_out.stdout);
    if is_sensitive_clipboard_types(&types) {
        return Ok(None);
    }
    for target in wayland_clipboard_targets(&types).into_iter().flatten() {
        match target {
            WaylandClipboardTarget::Text(mime) => {
                let txt = tokio::process::Command::new("wl-paste")
                    .args(["--no-newline", "--type", mime])
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .kill_on_drop(true)
                    .output()
                    .await
                    .map_err(|_| WlPasteMissing)?;
                if txt.status.success()
                    && !txt.stdout.is_empty()
                    && txt.stdout.len() <= MAX_CLIPBOARD_BYTES
                {
                    return Ok(Some(ClipboardPayload::Text(
                        String::from_utf8_lossy(&txt.stdout).into_owned(),
                    )));
                }
            }
            WaylandClipboardTarget::ImagePng => {
                let img = tokio::process::Command::new("wl-paste")
                    .args(["--type", "image/png"])
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .kill_on_drop(true)
                    .output()
                    .await
                    .map_err(|_| WlPasteMissing)?;
                if img.status.success()
                    && !img.stdout.is_empty()
                    && img.stdout.len() <= MAX_CLIPBOARD_BYTES
                {
                    return Ok(Some(ClipboardPayload::ImagePng(img.stdout)));
                }
            }
        }
    }
    Ok(None)
}

#[cfg(target_os = "linux")]
fn read_wayland_clipboard() -> Result<Option<ClipboardPayload>, WlPasteMissing> {
    let types_out = std::process::Command::new("wl-paste")
        .arg("--list-types")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|_| WlPasteMissing)?;
    if !types_out.status.success() {
        return Ok(None);
    }
    let types = String::from_utf8_lossy(&types_out.stdout);
    if is_sensitive_clipboard_types(&types) {
        return Ok(None);
    }
    for target in wayland_clipboard_targets(&types).into_iter().flatten() {
        match target {
            WaylandClipboardTarget::Text(mime) => {
                let txt = std::process::Command::new("wl-paste")
                    .args(["--no-newline", "--type", mime])
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .output()
                    .map_err(|_| WlPasteMissing)?;
                if txt.status.success()
                    && !txt.stdout.is_empty()
                    && txt.stdout.len() <= MAX_CLIPBOARD_BYTES
                {
                    return Ok(Some(ClipboardPayload::Text(
                        String::from_utf8_lossy(&txt.stdout).into_owned(),
                    )));
                }
            }
            WaylandClipboardTarget::ImagePng => {
                let img = std::process::Command::new("wl-paste")
                    .args(["--type", "image/png"])
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .output()
                    .map_err(|_| WlPasteMissing)?;
                if img.status.success()
                    && !img.stdout.is_empty()
                    && img.stdout.len() <= MAX_CLIPBOARD_BYTES
                {
                    return Ok(Some(ClipboardPayload::ImagePng(img.stdout)));
                }
            }
        }
    }
    Ok(None)
}

#[cfg(target_os = "linux")]
fn write_wayland_clipboard(payload: &ClipboardPayload) -> Result<(), String> {
    use std::io::Write;
    let mut cmd = std::process::Command::new("wl-copy");
    // Without a type wl-copy guesses one, and text such as a PEM key is then not offered as text.
    cmd.args(match payload {
        ClipboardPayload::Text(_) => ["--type", "text/plain"],
        ClipboardPayload::ImagePng(_) => ["--type", "image/png"],
    });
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

#[cfg(target_os = "linux")]
fn x11_clipboard_types() -> Option<String> {
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, CreateWindowAux, WindowClass};

    let (conn, screen) = x11rb::connect(None).ok()?;
    let window = conn.generate_id().ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    conn.create_window(
        0,
        window,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new(),
    )
    .ok()?;
    let atom = |name: &[u8]| Some(conn.intern_atom(false, name).ok()?.reply().ok()?.atom);
    let targets = atom(b"TARGETS")?;
    conn.convert_selection(
        window,
        atom(b"CLIPBOARD")?,
        targets,
        targets,
        x11rb::CURRENT_TIME,
    )
    .ok()?;
    conn.flush().ok()?;

    let deadline = Instant::now() + Duration::from_millis(500);
    let property = loop {
        match conn.poll_for_event().ok()? {
            Some(Event::SelectionNotify(e)) => break e.property,
            Some(_) => {}
            None if Instant::now() >= deadline => return None,
            None => std::thread::sleep(Duration::from_millis(2)),
        }
    };
    if property == x11rb::NONE {
        return Some(String::new());
    }
    let reply = conn
        .get_property(true, window, property, AtomEnum::ANY, 0, 1024)
        .ok()?
        .reply()
        .ok()?;
    let mut types = String::new();
    for atom in reply.value32()? {
        let name = conn.get_atom_name(atom).ok()?.reply().ok()?.name;
        types.push_str(&String::from_utf8_lossy(&name));
        types.push('\n');
    }
    Some(types)
}

fn read_arboard_clipboard() -> Option<ClipboardPayload> {
    #[cfg(target_os = "linux")]
    if x11_clipboard_types().is_none_or(|types| is_sensitive_clipboard_types(&types)) {
        return None;
    }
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

/// On X11 the program that copied has to stay around to serve pastes.
#[cfg(target_os = "linux")]
static CLIPBOARD_OWNER: std::sync::Mutex<Option<arboard::Clipboard>> = std::sync::Mutex::new(None);

/// Let go of what we copied, which offers it to a clipboard manager if there is one.
pub(crate) fn release_clipboard() {
    #[cfg(target_os = "linux")]
    drop(
        CLIPBOARD_OWNER
            .lock()
            .ok()
            .and_then(|mut owner| owner.take()),
    );
}

fn set_arboard_payload(
    cb: &mut arboard::Clipboard,
    payload: &ClipboardPayload,
) -> Result<(), String> {
    match payload {
        ClipboardPayload::Text(text) => cb
            .set_text(text.as_str())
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

#[cfg(target_os = "linux")]
fn write_arboard_clipboard(payload: &ClipboardPayload) -> Result<(), String> {
    let mut owner = CLIPBOARD_OWNER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(cb) = owner.as_mut()
        && set_arboard_payload(cb, payload).is_ok()
    {
        return Ok(());
    }
    // Create (or recreate after a dropped X11 connection) a single process-wide owner.
    *owner = None;
    let mut cb = arboard::Clipboard::new().map_err(|e| format!("clipboard init: {e}"))?;
    set_arboard_payload(&mut cb, payload)?;
    *owner = Some(cb);
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn write_arboard_clipboard(payload: &ClipboardPayload) -> Result<(), String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| format!("clipboard init: {e}"))?;
    set_arboard_payload(&mut cb, payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_sensitive_wayland_clipboard_hints() {
        assert!(is_sensitive_clipboard_types(
            "text/plain;charset=utf-8\nx-kde-passwordManagerHint\n"
        ));
        assert!(is_sensitive_clipboard_types("application/x-password\n"));
        assert!(is_sensitive_clipboard_types(
            "UTF8_STRING\nX-KDE-PasswordManagerHint"
        ));
        assert!(!is_sensitive_clipboard_types(
            "text/plain;charset=utf-8\nimage/png\n"
        ));
    }

    #[test]
    fn previews_skip_blank_space_around_the_text() {
        assert_eq!(
            ClipboardPayload::Text("\n\n   \n  hello".to_string()).preview(),
            "hello"
        );
        assert_eq!(
            ClipboardPayload::Text("hello\n\n".to_string()).preview(),
            "hello"
        );
        assert_eq!(
            ClipboardPayload::Text("\n  one\n  two\n".to_string()).preview(),
            "one…"
        );
        assert_eq!(
            ClipboardPayload::Text("  \n ".to_string()).preview(),
            "(empty text)"
        );
        let long = "a".repeat(70);
        assert_eq!(
            ClipboardPayload::Text(long).preview(),
            format!("{}…", "a".repeat(64))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_targets_prefer_plain_text_over_png() {
        let calc_types = "image/png\ntext/html\ntext/plain\ntext/plain;charset=utf-8\n";
        assert_eq!(
            wayland_clipboard_targets(calc_types),
            [
                Some(WaylandClipboardTarget::Text("text/plain;charset=utf-8")),
                Some(WaylandClipboardTarget::ImagePng),
            ]
        );
        assert_eq!(
            wayland_clipboard_targets("image/png\ntext/plain\n"),
            [
                Some(WaylandClipboardTarget::Text("text/plain")),
                Some(WaylandClipboardTarget::ImagePng),
            ]
        );
        assert_eq!(
            wayland_clipboard_targets("image/png\n"),
            [None, Some(WaylandClipboardTarget::ImagePng)]
        );
        assert_eq!(wayland_clipboard_targets("text/html\n"), [None, None]);
    }

    #[test]
    fn guard_accepts_repeats_but_not_clips_older_than_a_local_copy() {
        let mut guard = ClipboardGuard::default();
        let before = Instant::now();
        std::thread::sleep(Duration::from_millis(2));
        assert!(guard.should_broadcast("local"));
        let after = Instant::now();

        assert!(!guard.should_accept_remote(before), "local copy is newer");
        assert!(guard.should_accept_remote(after));
        guard.record_remote_write("remote".to_string());
        assert!(guard.should_accept_remote(after), "repeated text");
        assert!(!guard.should_broadcast("remote"), "echo");
    }
}
