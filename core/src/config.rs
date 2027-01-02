use crate::{
    DEFAULT_PORT, LinkKind, OsKind, PeerEndpoint, atomic_write, default_hostname, unix_now_ms,
};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub device_name: String,
    pub port: u16,
    pub download_dir: PathBuf,
    pub photo_dir: Option<PathBuf>,
    pub auto_accept_paired: bool,
    pub sync_clipboard: bool,
    pub sync_clipboard_images_over_tailscale: bool,
    pub notifications: bool,
    pub check_for_updates: bool,
    pub theme: ThemeMode,
    pub accent_hex: String,
    #[serde(default)]
    pub recent_save_dirs: Vec<PathBuf>,
}

impl Config {
    pub fn record_recent_save_dir(&mut self, dir: PathBuf) {
        self.recent_save_dirs.retain(|p| p != &dir);
        self.recent_save_dirs.insert(0, dir);
        self.recent_save_dirs.truncate(5);
    }
}

impl Default for Config {
    fn default() -> Self {
        let download_dir = dirs::download_dir()
            .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Dropline");
        Self {
            device_name: default_hostname(),
            port: DEFAULT_PORT,
            download_dir,
            photo_dir: None,
            auto_accept_paired: true,
            sync_clipboard: true,
            sync_clipboard_images_over_tailscale: false,
            notifications: true,
            check_for_updates: true,
            theme: ThemeMode::Dark,
            accent_hex: "#E4E4E7".to_string(),
            recent_save_dirs: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedPeer {
    pub device_id: String,
    pub name: String,
    pub os: OsKind,
    pub fingerprint: String,
    pub lan_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_ip: Option<String>,
    pub tailscale_ip: Option<String>,
    pub magic_dns: Option<String>,
    pub port: u16,
    pub paired_at_ms: u64,
}

impl TrustedPeer {
    pub fn remember_address(&mut self, ip: IpAddr) -> bool {
        let ip = Some(ip.to_string());
        if [&self.lan_ip, &self.direct_ip, &self.tailscale_ip].contains(&&ip) {
            return false;
        }
        self.direct_ip = ip;
        true
    }

    /// True when the two peers advertise at least one identical address. Used to recognise a
    /// device that was reinstalled (and so has a brand new fingerprint) at an address we already
    /// know it by.
    pub fn shares_address_with(&self, other: &TrustedPeer) -> bool {
        fn addrs(peer: &TrustedPeer) -> impl Iterator<Item = &str> {
            [
                &peer.lan_ip,
                &peer.direct_ip,
                &peer.tailscale_ip,
                &peer.magic_dns,
            ]
            .into_iter()
            .filter_map(|a| a.as_deref())
            .map(str::trim)
            .filter(|a| !a.is_empty())
        }
        addrs(self).any(|mine| addrs(other).any(|theirs| mine.eq_ignore_ascii_case(theirs)))
    }

    pub fn endpoints(&self) -> Vec<PeerEndpoint> {
        let mut out = Vec::new();
        if let Some(ip) = self.lan_ip.as_deref().filter(|s| !s.is_empty()) {
            out.push(PeerEndpoint {
                host: ip.to_string(),
                port: self.port,
                kind: LinkKind::Lan,
            });
        }
        if let Some(ip) = self.direct_ip.as_deref() {
            out.push(PeerEndpoint {
                host: ip.to_string(),
                port: self.port,
                kind: LinkKind::Direct,
            });
        }
        if let Some(ip) = self.tailscale_ip.as_deref().filter(|s| !s.is_empty()) {
            out.push(PeerEndpoint {
                host: ip.to_string(),
                port: self.port,
                kind: LinkKind::Tailscale,
            });
        }
        if let Some(dns) = self.magic_dns.as_deref().filter(|s| !s.is_empty())
            && !out.iter().any(|e| e.host == dns)
        {
            out.push(PeerEndpoint {
                host: dns.to_string(),
                port: self.port,
                kind: LinkKind::Tailscale,
            });
        }
        out
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PeerStore {
    pub peers: Vec<TrustedPeer>,
}

impl PeerStore {
    pub fn find_by_fp(&self, fp: &str) -> Option<&TrustedPeer> {
        self.peers
            .iter()
            .find(|p| p.fingerprint.eq_ignore_ascii_case(fp))
    }

    pub fn find_by_fp_mut(&mut self, fp: &str) -> Option<&mut TrustedPeer> {
        self.peers
            .iter_mut()
            .find(|p| p.fingerprint.eq_ignore_ascii_case(fp))
    }

    pub fn upsert(&mut self, peer: TrustedPeer) {
        if let Some(existing) = self.find_by_fp_mut(&peer.fingerprint) {
            if peer.lan_ip.is_some() {
                existing.lan_ip = peer.lan_ip;
            }
            if peer.direct_ip.is_some() {
                existing.direct_ip = peer.direct_ip;
            }
            if peer.tailscale_ip.is_some() {
                existing.tailscale_ip = peer.tailscale_ip;
            }
            if peer.magic_dns.is_some() {
                existing.magic_dns = peer.magic_dns;
            }
            existing.name = peer.name;
            existing.os = peer.os;
            existing.port = peer.port;
            existing.device_id = peer.device_id;
        } else {
            self.peers.push(peer);
        }
    }

    /// Store a freshly paired peer, first dropping any entry that is clearly the same physical
    /// device paired before a reinstall (new fingerprint, same name + OS, shared address) so the
    /// peer list does not grow a duplicate every time a device is set up again. Returns the
    /// fingerprints that were evicted.
    pub fn upsert_paired(&mut self, peer: TrustedPeer) -> Vec<String> {
        let stale: Vec<String> = self
            .peers
            .iter()
            .filter(|existing| {
                !existing.fingerprint.eq_ignore_ascii_case(&peer.fingerprint)
                    && existing.os == peer.os
                    && existing.port == peer.port
                    && existing.name.trim().eq_ignore_ascii_case(peer.name.trim())
                    && existing.shares_address_with(&peer)
            })
            .map(|existing| existing.fingerprint.clone())
            .collect();
        if !stale.is_empty() {
            self.peers.retain(|p| {
                !stale
                    .iter()
                    .any(|fp| fp.eq_ignore_ascii_case(&p.fingerprint))
            });
        }
        self.upsert(peer);
        stale
    }

    pub fn remove_by_fp(&mut self, fp: &str) -> bool {
        let before = self.peers.len();
        self.peers
            .retain(|p| !p.fingerprint.eq_ignore_ascii_case(fp));
        self.peers.len() != before
    }

    pub fn endpoints_for(&self, peer: &TrustedPeer) -> Vec<PeerEndpoint> {
        peer.endpoints()
    }
}

pub fn default_config_dir() -> PathBuf {
    dirs::config_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("dropline")
}

/// Expand a leading `~` or `~/` to the user's home directory and require an absolute path.
pub fn resolve_user_dir(raw: &str) -> Result<PathBuf, String> {
    resolve_user_dir_with_home(raw, dirs::home_dir().as_deref())
}

fn resolve_user_dir_with_home(raw: &str, home: Option<&Path>) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    let expanded = if trimmed == "~" {
        home.map(Path::to_path_buf)
            .ok_or_else(|| "Could not determine home directory".to_string())?
    } else if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| cfg!(windows).then(|| trimmed.strip_prefix("~\\")).flatten())
    {
        let base = home.ok_or_else(|| "Could not determine home directory".to_string())?;
        if rest.is_empty() {
            base.to_path_buf()
        } else {
            base.join(rest)
        }
    } else {
        PathBuf::from(trimmed)
    };
    if !expanded.is_absolute() {
        return Err("Enter a full folder path (or start with ~/)".to_string());
    }
    Ok(expanded)
}

pub fn load_config_from(dir: &Path) -> Config {
    let mut cfg: Config = load_or_back_up(&dir.join("config.json")).unwrap_or_default();
    if cfg.device_name.trim().is_empty() {
        cfg.device_name = default_hostname();
    }
    // Older versions saved a typed "~/..." as it was.
    for dir in std::iter::once(&mut cfg.download_dir).chain(&mut cfg.photo_dir) {
        if dir.starts_with("~")
            && let Ok(full) = resolve_user_dir(&dir.to_string_lossy())
        {
            *dir = full;
        }
    }
    cfg
}

fn load_or_back_up<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let bytes = std::fs::read(path).ok()?;
    let parsed = serde_json::from_slice(&bytes);
    if parsed.is_err() {
        let backup = format!("{}.corrupt.{}", path.display(), unix_now_ms());
        let _ = std::fs::rename(path, backup);
    }
    parsed.ok()
}

pub fn save_config_to(dir: &Path, cfg: &Config) -> Result<(), String> {
    let path = dir.join("config.json");
    let bytes = serde_json::to_vec_pretty(cfg).map_err(|e| e.to_string())?;
    atomic_write(&path, &bytes).map_err(|e| e.to_string())
}

pub fn load_peers_from(dir: &Path) -> Option<PeerStore> {
    load_or_back_up(&dir.join("peers.json"))
}

pub fn save_peers_to(dir: &Path, store: &PeerStore) -> Result<(), String> {
    let path = dir.join("peers.json");
    let bytes = serde_json::to_vec_pretty(store).map_err(|e| e.to_string())?;
    atomic_write(&path, &bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_from_another_version_are_kept() {
        let dir = std::env::temp_dir().join(format!("dropline-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.json"),
            r#"{"device_name":"Office PC","port":5000,"theme":"light","auto_accept_paired":false,"removed_setting":true}"#,
        )
        .unwrap();

        let cfg = load_config_from(&dir);
        assert_eq!(
            cfg,
            Config {
                device_name: "Office PC".to_string(),
                port: 5000,
                theme: ThemeMode::Light,
                auto_accept_paired: false,
                ..Config::default()
            }
        );

        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec!["config.json".to_string()]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn peer(fp: &str, name: &str, os: OsKind, lan: Option<&str>) -> TrustedPeer {
        TrustedPeer {
            device_id: fp[..16].to_string(),
            name: name.to_string(),
            os,
            fingerprint: fp.to_string(),
            lan_ip: lan.map(str::to_string),
            direct_ip: None,
            tailscale_ip: None,
            magic_dns: None,
            port: 5000,
            paired_at_ms: 1,
        }
    }

    #[test]
    fn reinstalled_device_replaces_its_stale_entry() {
        let old_fp = "aaaaaaaaaaaaaaaa1111111111111111";
        let new_fp = "bbbbbbbbbbbbbbbb2222222222222222";
        let mut store = PeerStore::default();
        store.upsert(peer(
            old_fp,
            "Pixel 9",
            OsKind::Android,
            Some("192.168.1.42"),
        ));
        // A second device on the same LAN must survive the re-pair.
        store.upsert(peer(
            "cccccccccccccccc3333333333333333",
            "Office PC",
            OsKind::Windows,
            Some("192.168.1.7"),
        ));

        let removed = store.upsert_paired(peer(
            new_fp,
            "Pixel 9",
            OsKind::Android,
            Some("192.168.1.42"),
        ));

        assert_eq!(removed, vec![old_fp.to_string()]);
        assert_eq!(store.peers.len(), 2);
        assert!(store.find_by_fp(old_fp).is_none());
        assert!(store.find_by_fp(new_fp).is_some());
        assert!(
            store
                .find_by_fp("cccccccccccccccc3333333333333333")
                .is_some()
        );
    }

    #[test]
    fn reinstalled_device_is_recognised_by_its_tailscale_address() {
        let old_fp = "dddddddddddddddd4444444444444444";
        let new_fp = "eeeeeeeeeeeeeeee5555555555555555";
        let mut store = PeerStore::default();
        let mut old = peer(old_fp, "Laptop", OsKind::Linux, None);
        old.tailscale_ip = Some("100.64.0.9".to_string());
        store.upsert(old);

        let mut fresh = peer(new_fp, "Laptop", OsKind::Linux, None);
        fresh.tailscale_ip = Some("100.64.0.9".to_string());
        let removed = store.upsert_paired(fresh);

        assert_eq!(removed, vec![old_fp.to_string()]);
        assert_eq!(store.peers.len(), 1);
        assert!(store.find_by_fp(new_fp).is_some());
    }

    #[test]
    fn same_name_and_os_on_different_addresses_are_kept() {
        let mut store = PeerStore::default();
        store.upsert(peer(
            "1111111111111111aaaaaaaaaaaaaaaa",
            "Pixel 9",
            OsKind::Android,
            Some("192.168.1.42"),
        ));

        let removed = store.upsert_paired(peer(
            "2222222222222222bbbbbbbbbbbbbbbb",
            "Pixel 9",
            OsKind::Android,
            Some("192.168.4.77"),
        ));

        assert!(removed.is_empty());
        assert_eq!(store.peers.len(), 2);
    }

    #[test]
    fn same_address_with_different_os_or_name_is_not_replaced() {
        let mut store = PeerStore::default();
        store.upsert(peer(
            "3333333333333333cccccccccccccccc",
            "Pixel 9",
            OsKind::Android,
            Some("192.168.1.42"),
        ));

        // Different OS at the same address.
        let removed = store.upsert_paired(peer(
            "4444444444444444dddddddddddddddd",
            "Pixel 9",
            OsKind::Linux,
            Some("192.168.1.42"),
        ));
        assert!(removed.is_empty());
        assert_eq!(store.peers.len(), 2);

        // Different name at the same address.
        let removed = store.upsert_paired(peer(
            "5555555555555555eeeeeeeeeeeeeeee",
            "Chromebook",
            OsKind::Android,
            Some("192.168.1.42"),
        ));
        assert!(removed.is_empty());
        assert_eq!(store.peers.len(), 3);
    }

    #[test]
    fn repairing_same_fingerprint_keeps_one_entry() {
        let fp = "6666666666666666ffffffffffffffff";
        let mut store = PeerStore::default();
        store.upsert(peer(fp, "Pixel 9", OsKind::Android, Some("192.168.1.42")));

        let removed =
            store.upsert_paired(peer(fp, "Pixel 9", OsKind::Android, Some("192.168.1.43")));

        assert!(removed.is_empty());
        assert_eq!(store.peers.len(), 1);
        assert_eq!(
            store.find_by_fp(fp).and_then(|p| p.lan_ip.as_deref()),
            Some("192.168.1.43")
        );
    }

    fn save_dir(name: &str) -> PathBuf {
        PathBuf::from("/saves").join(name)
    }

    #[test]
    fn recent_save_dirs_are_deduplicated_and_newest_first() {
        let mut cfg = Config::default();
        for name in ["a", "b", "c"] {
            cfg.record_recent_save_dir(save_dir(name));
        }
        assert_eq!(
            cfg.recent_save_dirs,
            [save_dir("c"), save_dir("b"), save_dir("a")]
        );

        // Picking an older folder again moves it to the front instead of adding a copy.
        cfg.record_recent_save_dir(save_dir("a"));
        cfg.record_recent_save_dir(save_dir("a"));
        assert_eq!(
            cfg.recent_save_dirs,
            [save_dir("a"), save_dir("c"), save_dir("b")]
        );

        // The newest pick is still the first thing the save dialog offers.
        cfg.record_recent_save_dir(save_dir("b"));
        assert_eq!(
            cfg.recent_save_dirs,
            [save_dir("b"), save_dir("a"), save_dir("c")]
        );
    }

    #[test]
    fn recent_save_dirs_are_capped_at_five_entries() {
        let mut cfg = Config::default();
        for name in ["1", "2", "3", "4", "5", "6", "7"] {
            cfg.record_recent_save_dir(save_dir(name));
        }

        assert_eq!(cfg.recent_save_dirs.len(), 5);
        assert_eq!(
            cfg.recent_save_dirs,
            [
                save_dir("7"),
                save_dir("6"),
                save_dir("5"),
                save_dir("4"),
                save_dir("3"),
            ]
        );
        // Re-picking a folder that is still in the list moves it up without growing past the cap.
        cfg.record_recent_save_dir(save_dir("4"));
        assert_eq!(
            cfg.recent_save_dirs,
            [
                save_dir("4"),
                save_dir("7"),
                save_dir("6"),
                save_dir("5"),
                save_dir("3"),
            ]
        );
    }

    #[test]
    fn resolve_user_dir_expands_tilde_and_rejects_relative_paths() {
        let home = Path::new("/home/alice");
        assert_eq!(
            resolve_user_dir_with_home("~", Some(home)),
            Ok(PathBuf::from("/home/alice"))
        );
        assert_eq!(
            resolve_user_dir_with_home(" ~/Downloads/Inbox ", Some(home)),
            Ok(PathBuf::from("/home/alice/Downloads/Inbox"))
        );
        assert_eq!(
            resolve_user_dir_with_home("/var/data/dropline", Some(home)),
            Ok(PathBuf::from("/var/data/dropline"))
        );
        for bad in ["Downloads/Inbox", "./inbox", "~bob/Downloads"] {
            assert!(
                resolve_user_dir_with_home(bad, Some(home)).is_err(),
                "{bad} should be rejected"
            );
        }
        assert!(resolve_user_dir_with_home("~/Downloads", None).is_err());
    }

    #[test]
    fn empty_device_name_in_config_falls_back_to_hostname() {
        let dir = std::env::temp_dir().join(format!(
            "dropline-empty-name-{}-{}",
            std::process::id(),
            unix_now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), r#"{"device_name":"   "}"#).unwrap();
        let cfg = load_config_from(&dir);
        assert!(!cfg.device_name.trim().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tilde_folders_saved_by_an_older_version_are_expanded() {
        let home = dirs::home_dir().unwrap();
        let dir = std::env::temp_dir().join(format!("dropline-tilde-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.json"),
            r#"{"download_dir":"~/Downloads/Inbox","photo_dir":"~/Pictures/x"}"#,
        )
        .unwrap();
        let cfg = load_config_from(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(cfg.download_dir, home.join("Downloads/Inbox"));
        assert_eq!(cfg.photo_dir, Some(home.join("Pictures/x")));
    }
}
