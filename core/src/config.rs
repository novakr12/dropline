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

pub fn load_config_from(dir: &Path) -> Config {
    load_or_back_up(&dir.join("config.json")).unwrap_or_default()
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
}
