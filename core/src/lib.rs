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
use std::net::{IpAddr, Ipv4Addr};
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
    /// Best link the device was last reached over; the known addresses may no longer work.
    #[serde(default)]
    pub link: Option<LinkKind>,
}

impl DiscoveredPeer {
    pub fn primary_link(&self) -> Option<LinkKind> {
        self.link.or_else(|| {
            self.endpoints
                .iter()
                .map(|e| e.kind)
                .min_by_key(|kind| kind.priority())
        })
    }

    pub fn primary_host(&self) -> Option<String> {
        let link = self.primary_link();
        self.endpoints
            .iter()
            .min_by_key(|e| (Some(e.kind) != link, e.kind.priority()))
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

/// True for the addresses Tailscale hands out (100.64.0.0/10 and fd7a:115c:a1e0::/48).
pub(crate) fn is_tailscale_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.octets()[0] == 100 && v4.octets()[1] & 0xc0 == 64,
        IpAddr::V6(v6) => v6.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

/// Hyper-V names its adapters "vEthernet (<switch name>)".
fn is_hyper_v_iface(lower_name: &str) -> bool {
    lower_name.starts_with("vethernet")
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
        "virtual",
        "hyper-v",
        "wsl",
        "vmware",
        "vbox",
        "zerotier",
        "loopback",
    ];
    if is_hyper_v_iface(&lower) {
        // An external switch takes over the network card's address; these are never external.
        return ["default switch", "wsl", "docker", "(nat)"]
            .iter()
            .any(|s| lower.contains(s));
    }
    lower == "lo"
        || PREFIXES.iter().any(|p| lower.starts_with(p))
        || SUBSTRINGS.iter().any(|s| lower.contains(s))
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
        let iface_score = if is_physical_lan_iface(name) {
            100
        } else if is_hyper_v_iface(&name.trim().to_ascii_lowercase()) {
            0
        } else {
            40
        };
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

/// Longest single path component: 255 UTF-16 units on Windows, 255 bytes elsewhere.
const MAX_NAME_LEN: usize = 255;

fn char_len(c: char) -> usize {
    if cfg!(windows) {
        c.len_utf16()
    } else {
        c.len_utf8()
    }
}

/// Length of a file name in the units [`MAX_NAME_LEN`] is counted in.
fn name_len(s: &str) -> usize {
    s.chars().map(char_len).sum()
}

/// Cut `s` to a [`name_len`] of at most `max_len` without splitting a character.
fn truncate_name(s: &str, max_len: usize) -> &str {
    let mut len = 0;
    let cut = s.char_indices().find(|(_, c)| {
        len += char_len(*c);
        len > max_len
    });
    &s[..cut.map_or(s.len(), |(at, _)| at)]
}

/// Build a file name from `stem`, `suffix` (such as `" (2)"`), and optional `ext` that fits in
/// `max_len` while keeping the extension and suffix intact when possible.
fn fit_filename(stem: &str, suffix: &str, ext: Option<&str>, max_len: usize) -> String {
    let ext = ext.filter(|e| !e.is_empty());
    let ext_part = match ext {
        Some(e) => {
            // Reserve room for at least a one-letter stem, the suffix, and the leading dot.
            let max_ext = max_len.saturating_sub(suffix.len() + 2);
            let trimmed_ext = truncate_name(e, max_ext).trim_end_matches([' ', '.']);
            if trimmed_ext.is_empty() {
                None
            } else {
                Some(trimmed_ext)
            }
        }
        None => None,
    };
    let reserved = suffix.len() + ext_part.map_or(0, |e| name_len(e) + 1);
    let stem_budget = max_len.saturating_sub(reserved);
    let mut trimmed_stem = truncate_name(stem, stem_budget).trim_end_matches([' ', '.']);
    if trimmed_stem.is_empty() {
        trimmed_stem = truncate_name("file", stem_budget);
    }
    let mut out = String::new();
    out.push_str(trimmed_stem);
    out.push_str(suffix);
    if let Some(e) = ext_part {
        out.push('.');
        out.push_str(e);
    }
    out
}

/// Shorten a single path segment to fit within `max_len`.
fn fit_segment(segment: &str, is_last: bool, max_len: usize) -> String {
    if name_len(segment) <= max_len {
        return segment.to_string();
    }
    if is_last
        && let Some((stem, ext)) = segment.rsplit_once('.')
        && !stem.is_empty()
        && !ext.is_empty()
    {
        return fit_filename(stem, "", Some(ext), max_len);
    }
    truncate_name(segment, max_len)
        .trim_end_matches([' ', '.'])
        .to_string()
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
    let mut segments = normalized.split('/').filter(|s| !s.is_empty()).peekable();
    while let Some(part) = segments.next() {
        let is_last = segments.peek().is_none();
        // Windows drops trailing dots and spaces from a name, so `..`, `...` and `"   "` would all
        // collapse into something else after the transfer. Trim them on both ends of the wire and
        // refuse a segment that leaves nothing behind.
        let part = part.trim_end_matches([' ', '.']);
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        let mut part = part.replace(
            |c: char| c == ':' || (cfg!(windows) && "<>\"|?*".contains(c)),
            "_",
        );
        if is_reserved_windows_name(&part) {
            return None;
        }
        if name_len(&part) > MAX_NAME_LEN {
            part = fit_segment(&part, is_last, MAX_NAME_LEN);
            let trimmed = part.trim_end_matches([' ', '.']);
            if trimmed.is_empty()
                || trimmed == "."
                || trimmed == ".."
                || is_reserved_windows_name(trimmed)
            {
                return None;
            }
            if trimmed.len() != part.len() {
                part.truncate(trimmed.len());
            }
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
    let raw_candidate = base_dir.join(rel);
    let parent = raw_candidate.parent().unwrap_or(base_dir).to_path_buf();
    let stem = raw_candidate
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .to_string();
    let ext = raw_candidate
        .extension()
        .and_then(|e| e.to_str())
        .map(ToString::to_string);
    let candidate = if raw_candidate
        .file_name()
        .is_some_and(|n| name_len(&n.to_string_lossy()) > MAX_NAME_LEN)
    {
        parent.join(fit_filename(&stem, "", ext.as_deref(), MAX_NAME_LEN))
    } else {
        raw_candidate
    };
    let ts_suffix = format!("-{}", unix_now_ms());
    let last_resort = parent.join(fit_filename(
        &stem,
        &ts_suffix,
        ext.as_deref(),
        MAX_NAME_LEN,
    ));
    let numbered = (2..10_000u32).map(move |n| {
        let suffix = format!(" ({n})");
        parent.join(fit_filename(&stem, &suffix, ext.as_deref(), MAX_NAME_LEN))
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

    #[test]
    fn windows_adapters_that_carry_the_lan_address_are_used() {
        let lan = Ipv4Addr::new(192, 168, 1, 5);
        let internal = ("vEthernet (Internal)", Ipv4Addr::new(192, 168, 50, 1));
        for name in ["Local Area Connection", "vEthernet (New Virtual Switch)"] {
            assert_eq!(
                select_best_lan_ipv4([(name, lan)]).as_deref(),
                Some("192.168.1.5"),
                "{name}"
            );
        }
        for name in [
            "vEthernet (Default Switch)",
            "vEthernet (WSL (Hyper-V firewall))",
        ] {
            assert_eq!(select_best_lan_ipv4([(name, lan)]), None, "{name}");
        }
        let office = ("Local Area Connection", Ipv4Addr::new(10, 0, 0, 5));
        assert_eq!(
            select_best_lan_ipv4([internal, office]).as_deref(),
            Some("10.0.0.5")
        );
    }

    #[test]
    fn long_utf8_names_and_numbered_collisions_stay_within_the_limit() {
        let cyrillic = "я".repeat(140);
        let raw = format!("{cyrillic}/{cyrillic}.txt");
        let sanitized = sanitize_rel_path(&raw).expect("long path should be shortened");
        let parts: Vec<&str> = sanitized
            .components()
            .map(|c| c.as_os_str().to_str().unwrap())
            .collect();
        assert_eq!(parts.len(), 2);
        assert!(
            name_len(parts[0]) <= MAX_NAME_LEN,
            "dir: {}",
            name_len(parts[0])
        );
        assert!(
            name_len(parts[1]) <= MAX_NAME_LEN,
            "file: {}",
            name_len(parts[1])
        );
        assert!(parts[1].ends_with(".txt"), "{}", parts[1]);

        let dir = std::env::temp_dir().join(format!(
            "dropline-long-name-{}-{}",
            std::process::id(),
            unix_now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let long_name = format!("{}.txt", "a".repeat(250));
        let rel = Path::new(&long_name);
        let first = unique_dest_path(&dir, rel);
        assert!(name_len(first.file_name().unwrap().to_str().unwrap()) <= MAX_NAME_LEN);
        std::fs::File::create_new(&first).unwrap();

        let second = unique_dest_path(&dir, rel);
        let second_name = second.file_name().unwrap().to_str().unwrap();
        assert!(name_len(second_name) <= MAX_NAME_LEN, "{second_name}");
        assert!(second_name.ends_with(" (2).txt"), "{second_name}");
        std::fs::File::create_new(&second).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn windows_keeps_names_of_up_to_255_utf16_units() {
        let name = format!("{}.docx", "я".repeat(200));
        assert_eq!(sanitize_rel_path(&name), Some(PathBuf::from(&name)));
        let next = dest_candidates(Path::new("C:\\"), Path::new(&name)).nth(1);
        let numbered = format!("{} (2).docx", "я".repeat(200));
        assert_eq!(next, Some(Path::new("C:\\").join(numbered)));
        let long = sanitize_rel_path(&"😀".repeat(200)).unwrap();
        assert_eq!(name_len(long.to_str().unwrap()), 254);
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
