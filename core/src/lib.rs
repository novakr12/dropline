pub mod clipboard;
pub mod config;
pub mod discovery;
#[cfg(test)]
mod fuzz_tests;
pub mod identity;
pub mod node;
pub mod notify;
pub mod own_folder;
mod progress_note;
pub mod protocol;
#[cfg(test)]
mod protocol_vectors_tests;
pub mod tls;
pub mod updates;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, Write};
use std::net::Ipv4Addr;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_PORT: u16 = 42420;
pub const MDNS_SERVICE_TYPE: &str = "_dropline._tcp.local.";
pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_ENVELOPE_BYTES: usize = 64 * 1024;
pub const MAX_TRUSTED_ENVELOPE_BYTES: usize = 4 * 1024 * 1024;
pub const CHUNK_SIZE: usize = 256 * 1024;
pub const MAX_CLIPBOARD_BYTES: usize = 16 * 1024 * 1024;
#[cfg(target_os = "windows")]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OsKind {
    Linux,
    Windows,
    #[serde(rename = "macos", alias = "mac_os")]
    MacOs,
    Android,
    #[default]
    Unknown,
}

impl OsKind {
    pub fn detect() -> Self {
        if cfg!(target_os = "linux") {
            Self::Linux
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "android") {
            Self::Android
        } else {
            Self::Unknown
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Linux => "Linux",
            Self::Windows => "Windows",
            Self::MacOs => "macOS",
            Self::Android => "Android",
            Self::Unknown => "Device",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "linux" => Self::Linux,
            "windows" => Self::Windows,
            "macos" | "darwin" => Self::MacOs,
            "android" => Self::Android,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Windows => "windows",
            Self::MacOs => "macos",
            Self::Android => "android",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    Lan,
    Tailscale,
    #[default]
    Direct,
}

impl LinkKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Lan => "LAN",
            Self::Tailscale => "Tailscale",
            Self::Direct => "Direct",
        }
    }

    pub fn priority(self) -> u8 {
        match self {
            Self::Lan => 0,
            Self::Direct => 1,
            Self::Tailscale => 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerEndpoint {
    pub host: String,
    pub port: u16,
    pub kind: LinkKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredPeer {
    pub device_id: String,
    pub name: String,
    pub os: OsKind,
    pub fingerprint: String,
    pub endpoints: Vec<PeerEndpoint>,
    pub paired: bool,
    pub online: bool,
    pub last_seen_ms: u64,
}

impl DiscoveredPeer {
    pub fn primary_link(&self) -> Option<LinkKind> {
        self.endpoints
            .iter()
            .min_by_key(|e| e.kind.priority())
            .map(|e| e.kind)
    }

    pub fn primary_host(&self) -> Option<String> {
        self.endpoints
            .iter()
            .min_by_key(|e| e.kind.priority())
            .map(|e| format!("{}:{}", e.host, e.port))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferDirection {
    Send,
    Receive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferProgress {
    pub transfer_id: String,
    pub peer_name: String,
    pub direction: TransferDirection,
    pub current_file: String,
    pub files_done: usize,
    pub files_total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub file_bytes_done: u64,
    pub file_bytes_total: u64,
    pub finished: bool,
    pub error: Option<String>,
    pub saved: Vec<PathBuf>,
    pub backup: bool,
}

impl TransferProgress {
    pub fn is_over(&self) -> bool {
        self.finished
            && (self.error.is_some() || !self.backup || self.files_done >= self.files_total)
    }

    pub fn fraction(&self) -> f32 {
        if self.is_over() && self.error.is_none() {
            1.0
        } else if self.backup {
            let current = if self.finished {
                0.0
            } else {
                self.file_fraction()
            };
            (self.files_done as f32 + current) / self.files_total.max(1) as f32
        } else {
            share(self.bytes_done, self.bytes_total)
        }
    }

    pub fn file_label(&self) -> String {
        let name = self.current_file.rsplit('/').next().unwrap_or_default();
        if self.files_total > 1 {
            format!("({}/{}) {name}", self.files_done + 1, self.files_total)
        } else {
            name.to_string()
        }
    }

    pub fn file_fraction(&self) -> f32 {
        share(self.file_bytes_done, self.file_bytes_total)
    }
}

fn share(done: u64, total: u64) -> f32 {
    if total == 0 {
        0.0
    } else {
        (done as f32 / total as f32).min(1.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    FileSent,
    FileReceived,
    ClipboardSent,
    ClipboardReceived,
    UrlSent,
    UrlReceived,
    NoteSent,
    NoteReceived,
    Paired,
}

impl ActivityKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::FileSent => "Sent",
            Self::FileReceived => "Received",
            Self::ClipboardSent => "Clip Out",
            Self::ClipboardReceived => "Clip In",
            Self::UrlSent => "Link Out",
            Self::UrlReceived => "Link In",
            Self::NoteSent => "Note Out",
            Self::NoteReceived => "Note In",
            Self::Paired => "Paired",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityItem {
    pub id: u64,
    pub timestamp_ms: u64,
    pub peer_name: String,
    pub kind: ActivityKind,
    pub summary: String,
    pub detail: String,
    pub paths: Vec<PathBuf>,
    /// Untruncated text behind `summary` (clipboard text, note, or link), when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_text: Option<String>,
}

pub fn default_hostname() -> String {
    #[cfg(target_os = "linux")]
    if let Ok(raw) = std::fs::read_to_string("/etc/hostname") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    for key in ["HOSTNAME", "COMPUTERNAME"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "Dropline Device".to_string()
}

fn is_rfc1918_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168)
}

fn is_ignored_lan_iface(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    const PREFIXES: &[&str] = &[
        "tun",
        "tap",
        "wg",
        "utun",
        "tailscale",
        "mullvad",
        "proton",
        "nordlynx",
        "docker",
        "br-",
        "veth",
        "virbr",
        "podman",
        "cni",
        "flannel",
        "zt",
        "ham",
        "vboxnet",
        "vmnet",
        "lo",
        "dummy",
        "rmnet",
        "ccmni",
        "pdp_ip",
    ];
    const SUBSTRINGS: &[&str] = &[
        "vpn",
        "wireguard",
        "tailscale",
        "mullvad",
        "proton",
        "docker",
        "vethernet",
        "virtual",
        "hyper-v",
        "wsl",
        "vmware",
        "vbox",
        "zerotier",
        "loopback",
    ];
    PREFIXES.iter().any(|p| lower.starts_with(p)) || SUBSTRINGS.iter().any(|s| lower.contains(s))
}

fn is_physical_lan_iface(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    const PREFIXES: &[&str] = &[
        "en", "eth", "eno", "enp", "ens", "enx", "wlan", "wlp", "wlo", "wlx", "wi-fi", "wifi",
        "ethernet",
    ];
    PREFIXES.iter().any(|p| lower.starts_with(p))
}

/// Choose the best physical RFC1918 LAN IPv4 address, skipping VPN, virtual, and container links.
pub fn select_best_lan_ipv4<'a>(
    candidates: impl IntoIterator<Item = (&'a str, Ipv4Addr)>,
) -> Option<String> {
    let mut best: Option<(u32, Ipv4Addr)> = None;
    for (name, ip) in candidates {
        if !is_rfc1918_ipv4(ip) || is_ignored_lan_iface(name) {
            continue;
        }
        let iface_score = if is_physical_lan_iface(name) { 100 } else { 20 };
        let [a, b, _, _] = ip.octets();
        let subnet_score = if a == 192 && b == 168 {
            30
        } else if a == 172 && (16..=31).contains(&b) {
            20
        } else {
            10
        };
        let score = iface_score + subnet_score;
        if best.is_none_or(|(best_score, _)| score > best_score) {
            best = Some((score, ip));
        }
    }
    best.map(|(_, ip)| ip.to_string())
}

pub fn detect_local_ipv4() -> Option<String> {
    let ifaces = if_addrs::get_if_addrs().ok()?;
    let candidates = ifaces.iter().filter_map(|iface| {
        if iface.is_loopback() {
            return None;
        }
        match iface.addr {
            if_addrs::IfAddr::V4(ref v4) => Some((iface.name.as_str(), v4.ip)),
            if_addrs::IfAddr::V6(_) => None,
        }
    });
    select_best_lan_ipv4(candidates)
}

/// Windows device names (`CON`, `NUL`, `COM1`, ...) that silently redirect a file to a device.
/// Checked everywhere, not just on Windows, so a path accepted by a Linux sender can never turn
/// into a device write once it lands on a Windows receiver.
fn is_reserved_windows_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or_default().trim_end();
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let Some(rest) = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
    else {
        return false;
    };
    matches!(rest, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
}

/// Sanitize a relative file path received from a peer to prevent path traversal.
pub fn sanitize_rel_path(raw: &str) -> Option<PathBuf> {
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') {
        return None;
    }
    let mut clean = PathBuf::new();
    for part in normalized.split('/') {
        if part.is_empty() {
            continue;
        }
        // Windows drops trailing dots and spaces from a name, so `..`, `...` and `"   "` would all
        // collapse into something else after the transfer. Trim them on both ends of the wire and
        // refuse a segment that leaves nothing behind.
        let part = part.trim_end_matches([' ', '.']);
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        let part = part.replace(
            |c: char| c == ':' || (cfg!(windows) && "<>\"|?*".contains(c)),
            "_",
        );
        if is_reserved_windows_name(&part) {
            return None;
        }
        let path = Path::new(&part);
        let mut comps = path.components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(seg)), None) => clean.push(seg),
            _ => return None,
        }
    }
    if clean.as_os_str().is_empty() {
        None
    } else {
        Some(clean)
    }
}

/// Choose a non-colliding destination path inside `base_dir` for `rel`.
pub fn unique_dest_path(base_dir: &Path, rel: &Path) -> PathBuf {
    dest_candidates(base_dir, rel)
        .find(|path| path.symlink_metadata().is_err())
        .unwrap_or_else(|| base_dir.join(format!("file-{}", unix_now_ms())))
}

pub(crate) fn dest_candidates(base_dir: &Path, rel: &Path) -> impl Iterator<Item = PathBuf> {
    let candidate = base_dir.join(rel);
    let parent = candidate.parent().unwrap_or(base_dir).to_path_buf();
    let stem = candidate
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .to_string();
    let ext = candidate
        .extension()
        .and_then(|e| e.to_str())
        .map(ToString::to_string);
    let last_resort = parent.join(format!("{stem}-{}", unix_now_ms()));
    let numbered = (2..10_000u32).map(move |n| {
        parent.join(match ext.as_deref() {
            Some(ext) if !ext.is_empty() => format!("{stem} ({n}).{ext}"),
            _ => format!("{stem} ({n})"),
        })
    });
    std::iter::once(candidate)
        .chain(numbered)
        .chain(std::iter::once(last_resort))
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("dropline");
    let tmp = path.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options
        .open(&tmp)
        .and_then(|mut file| file.write_all(bytes))
        .and_then(|()| std::fs::rename(&tmp, path));
    if let Err(err) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    bytes_to_hex(&digest)
}

pub fn bytes_to_hex(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn short_fingerprint(fp: &str) -> String {
    let clean: String = fp
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(8)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if clean.len() == 8 {
        format!("{}-{}", &clean[0..4], &clean[4..8])
    } else if clean.is_empty() {
        "UNKNOWN".to_string()
    } else {
        clean
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut idx = 0;
    while value >= 1024.0 && idx < UNITS.len() - 1 {
        value /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{bytes} B")
    } else if value >= 100.0 {
        format!("{value:.0} {}", UNITS[idx])
    } else {
        format!("{value:.1} {}", UNITS[idx])
    }
}

pub fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_best_lan_ipv4_skips_vpn_virtual_and_prefers_wifi_lan() {
        let mixed = [
            ("wg0", Ipv4Addr::new(10, 64, 0, 2)),
            ("tun0", Ipv4Addr::new(10, 8, 0, 6)),
            ("mullvad0", Ipv4Addr::new(10, 65, 1, 2)),
            ("tailscale0", Ipv4Addr::new(100, 107, 170, 65)),
            ("docker0", Ipv4Addr::new(172, 17, 0, 1)),
            ("veth123", Ipv4Addr::new(172, 18, 0, 5)),
            ("vEthernet (WSL)", Ipv4Addr::new(172, 24, 16, 1)),
            ("wlp3s0", Ipv4Addr::new(192, 168, 1, 42)),
        ];
        assert_eq!(select_best_lan_ipv4(mixed).as_deref(), Some("192.168.1.42"));

        let only_vpn = [
            ("lo", Ipv4Addr::new(127, 0, 0, 1)),
            ("tun0", Ipv4Addr::new(10, 8, 0, 6)),
            ("tailscale0", Ipv4Addr::new(100, 107, 170, 65)),
            ("enp2s0", Ipv4Addr::new(169, 254, 1, 9)),
        ];
        assert_eq!(select_best_lan_ipv4(only_vpn), None);
    }

    #[cfg(unix)]
    #[test]
    fn saved_files_are_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("dropline-private-{}", std::process::id()));
        atomic_write(&path, b"secret").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(mode & 0o077, 0);
    }
}
