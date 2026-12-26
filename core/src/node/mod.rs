mod background;
mod client;
mod progress;
mod server;
#[cfg(test)]
mod transfer_tests;

use crate::clipboard::ClipboardGuard;
use crate::config::{
    Config, PeerStore, load_config_from, load_peers_from, save_config_to, save_peers_to,
};
use crate::discovery::{TailscaleSelf, connect_to_endpoints};
use crate::identity::{DeviceIdentity, PairingInfo, load_or_create_identity};
use crate::protocol::{Envelope, FileMeta, read_envelope, write_envelope};
use crate::tls::{build_client_config, build_server_config};
use crate::{
    ActivityItem, ActivityKind, DiscoveredPeer, LinkKind, OsKind, PROTOCOL_VERSION, PeerEndpoint,
    TransferProgress, detect_local_ipv4, unix_now_ms,
};
use rustls::{ClientConfig, ServerConfig};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, RwLock, Semaphore, broadcast, oneshot, watch};
use tokio_rustls::client::TlsStream;

const STOP_TIMEOUT: Duration = Duration::from_millis(500);
const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_INBOUND_CONNECTIONS: usize = 32;

#[derive(Debug, Clone)]
pub enum PendingKind {
    Pair,
    ConfirmPair,
    FileOffer {
        transfer_id: String,
        files: Vec<FileMeta>,
        total_bytes: u64,
    },
}

#[derive(Debug, Clone)]
pub struct PendingRequest {
    pub id: u64,
    pub peer_name: String,
    pub peer_os: OsKind,
    pub peer_fp: String,
    pub sas_code: String,
    pub kind: PendingKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairStage {
    Connecting,
    WaitingForApproval,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairProgress {
    pub target: String,
    pub peer_fp: Option<String>,
    pub stage: PairStage,
    pub sas_code: Option<String>,
}

#[derive(Debug, Clone)]
pub enum NodeEvent {
    PeersUpdated(Vec<DiscoveredPeer>),
    IncomingRequest(PendingRequest),
    RequestResolved(u64),
    PairProgress(Option<PairProgress>),
    TransferUpdated(TransferProgress),
    ActivityAdded(ActivityItem),
    TailscaleUpdated(Option<TailscaleSelf>),
    ShowWindow,
}

pub(crate) struct SharedState {
    pub config_dir: PathBuf,
    pub identity: DeviceIdentity,
    pub client_cfg: Arc<ClientConfig>,
    pub server_cfg: Arc<ServerConfig>,
    pub local_addr: SocketAddr,
    pub advertised_port: u16,
    pub config: RwLock<Config>,
    pub peers: RwLock<PeerStore>,
    pub discovered: RwLock<HashMap<String, DiscoveredPeer>>,
    pub tailscale_self: RwLock<Option<TailscaleSelf>>,
    pub pending: Mutex<HashMap<u64, oneshot::Sender<bool>>>,
    pub clipboard_guard: Mutex<ClipboardGuard>,
    pub conn_semaphore: Arc<Semaphore>,
    has_window: AtomicBool,
    next_id: AtomicU64,
    events: broadcast::Sender<NodeEvent>,
    refresh_tx: watch::Sender<u64>,
    mdns_reload_tx: watch::Sender<u64>,
    shutdown_tx: watch::Sender<bool>,
}

impl SharedState {
    pub(crate) fn next_uid(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn emit(&self, ev: NodeEvent) {
        let _ = self.events.send(ev);
    }

    pub(crate) fn emit_activity(
        &self,
        peer_name: &str,
        kind: ActivityKind,
        summary: String,
        detail: String,
        paths: Vec<PathBuf>,
    ) {
        let item = ActivityItem {
            id: self.next_uid(),
            timestamp_ms: unix_now_ms(),
            peer_name: peer_name.to_string(),
            kind,
            summary,
            detail,
            paths,
        };
        self.emit(NodeEvent::ActivityAdded(item));
    }

    pub(crate) fn advertised_lan_ip(&self) -> Option<String> {
        let ip = self.local_addr.ip();
        if ip.is_loopback() {
            Some(ip.to_string())
        } else {
            detect_local_ipv4()
        }
    }

    pub(crate) async fn reload_peers(&self) {
        let mut store = self.peers.write().await;
        if let Some(disk) = load_peers_from(&self.config_dir) {
            *store = disk;
        }
    }

    pub(crate) async fn update_peers(
        &self,
        change: impl FnOnce(&mut PeerStore),
    ) -> Result<(), String> {
        let mut store = self.peers.write().await;
        if let Some(disk) = load_peers_from(&self.config_dir) {
            *store = disk;
        }
        change(&mut store);
        save_peers_to(&self.config_dir, &store)
    }

    pub(crate) async fn our_hello(&self) -> Envelope {
        let cfg = self.config.read().await.clone();
        let ts = self.tailscale_self.read().await.clone();
        Envelope::Hello {
            version: PROTOCOL_VERSION,
            device_id: self.identity.device_id.clone(),
            name: cfg.device_name,
            os: OsKind::detect(),
            port: self.advertised_port,
            lan_ip: self.advertised_lan_ip(),
            tailscale_ip: ts.as_ref().and_then(|t| t.ip.clone()),
            magic_dns: ts.and_then(|t| t.magic_dns),
        }
    }

    pub(crate) async fn merged_peers(&self) -> Vec<DiscoveredPeer> {
        let store = self.peers.read().await;
        let live = self.discovered.read().await;
        let mut by_fp: HashMap<String, DiscoveredPeer> = HashMap::new();

        for tp in &store.peers {
            by_fp.insert(
                tp.fingerprint.to_ascii_lowercase(),
                DiscoveredPeer {
                    device_id: tp.device_id.clone(),
                    name: tp.name.clone(),
                    os: tp.os,
                    fingerprint: tp.fingerprint.clone(),
                    endpoints: tp.endpoints(),
                    paired: true,
                    online: false,
                    last_seen_ms: tp.paired_at_ms,
                },
            );
        }

        for (key, d) in live.iter() {
            if let Some(existing) = by_fp.get_mut(key) {
                existing.online = d.online;
                existing.last_seen_ms = existing.last_seen_ms.max(d.last_seen_ms);
                existing.name = d.name.clone();
                existing.os = d.os;
                for ep in &d.endpoints {
                    if !existing
                        .endpoints
                        .iter()
                        .any(|e| e.host == ep.host && e.port == ep.port)
                    {
                        existing.endpoints.push(ep.clone());
                    }
                }
            } else {
                by_fp.insert(key.clone(), d.clone());
            }
        }

        let mut list: Vec<DiscoveredPeer> = by_fp.into_values().collect();
        list.sort_by(|a, b| {
            b.online
                .cmp(&a.online)
                .then_with(|| b.paired.cmp(&a.paired))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        list
    }

    pub(crate) async fn record_live_peer(
        &self,
        device_id: String,
        name: String,
        os: OsKind,
        fingerprint: String,
        endpoint: PeerEndpoint,
    ) {
        let key = fingerprint.to_ascii_lowercase();
        if key == self.identity.fingerprint.to_ascii_lowercase() {
            return;
        }
        let paired = self.peers.read().await.find_by_fp(&key).is_some();
        {
            let mut live = self.discovered.write().await;
            let now = unix_now_ms();
            if let Some(entry) = live.get_mut(&key) {
                entry.name = name;
                entry.os = os;
                entry.online = true;
                entry.last_seen_ms = now;
                if !entry
                    .endpoints
                    .iter()
                    .any(|e| e.host == endpoint.host && e.port == endpoint.port)
                {
                    entry.endpoints.push(endpoint);
                }
            } else {
                live.insert(
                    key,
                    DiscoveredPeer {
                        device_id,
                        name,
                        os,
                        fingerprint,
                        endpoints: vec![endpoint],
                        paired,
                        online: true,
                        last_seen_ms: now,
                    },
                );
            }
        }
        self.emit(NodeEvent::PeersUpdated(self.merged_peers().await));
    }

    pub(crate) async fn mark_peer_offline_if_stale(&self, fingerprint: &str, max_age_ms: u64) {
        let key = fingerprint.to_ascii_lowercase();
        let now = unix_now_ms();
        let changed = {
            let mut live = self.discovered.write().await;
            if let Some(entry) = live.get_mut(&key)
                && entry.online
                && now.saturating_sub(entry.last_seen_ms) >= max_age_ms
            {
                entry.online = false;
                true
            } else {
                false
            }
        };
        if changed {
            self.emit(NodeEvent::PeersUpdated(self.merged_peers().await));
        }
    }

    pub(crate) async fn request_user_approval(&self, req: PendingRequest) -> bool {
        let id = req.id;
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        self.emit(NodeEvent::IncomingRequest(req));
        let approved = tokio::time::timeout(Duration::from_secs(60), rx)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(false);
        self.pending.lock().await.remove(&id);
        self.emit(NodeEvent::RequestResolved(id));
        approved
    }
}

#[derive(Clone)]
pub struct DroplineNode {
    pub(crate) inner: Arc<SharedState>,
}

impl DroplineNode {
    pub async fn start(
        config_dir: PathBuf,
        bind_override: Option<SocketAddr>,
        enable_discovery: bool,
        run_in_background: bool,
    ) -> Result<Self, String> {
        std::fs::create_dir_all(&config_dir).map_err(|e| format!("create config dir: {e}"))?;
        let identity = load_or_create_identity(&config_dir)?;
        let config = load_config_from(&config_dir);
        let peers = load_peers_from(&config_dir).unwrap_or_default();
        let server_cfg = build_server_config(&identity)?;
        let client_cfg = build_client_config(&identity)?;

        let bind_addr =
            bind_override.unwrap_or_else(|| SocketAddr::from(([0, 0, 0, 0], config.port)));
        let listener = TcpListener::bind(bind_addr)
            .await
            .map_err(|e| format!("bind {bind_addr}: {e}"))?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| format!("local_addr: {e}"))?;
        let advertised_port = if bind_addr.port() == 0 && !bind_addr.ip().is_loopback() {
            config.port
        } else {
            local_addr.port()
        };

        let download_dir = config.download_dir.clone();
        tokio::spawn(async move {
            crate::protocol::remove_abandoned_parts(&download_dir).await;
        });

        let (events, _) = broadcast::channel(128);
        let (refresh_tx, refresh_rx) = watch::channel(0u64);
        let (mdns_reload_tx, mdns_reload_rx) = watch::channel(0u64);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let inner = Arc::new(SharedState {
            config_dir,
            identity,
            client_cfg,
            server_cfg,
            local_addr,
            advertised_port,
            config: RwLock::new(config),
            peers: RwLock::new(peers),
            discovered: RwLock::new(HashMap::new()),
            tailscale_self: RwLock::new(None),
            pending: Mutex::new(HashMap::new()),
            clipboard_guard: Mutex::new(ClipboardGuard::default()),
            conn_semaphore: Arc::new(Semaphore::new(MAX_INBOUND_CONNECTIONS)),
            has_window: AtomicBool::new(false),
            next_id: AtomicU64::new(1),
            events,
            refresh_tx,
            mdns_reload_tx,
            shutdown_tx,
        });

        let accept_state = inner.clone();
        let accept_stop = shutdown_rx.clone();
        tokio::spawn(async move {
            server::run_accept_loop(accept_state, listener, accept_stop).await;
        });

        if enable_discovery {
            let state = inner.clone();
            let stop = shutdown_rx.clone();
            tokio::spawn(async move {
                background::run_discovery_loop(state, stop, refresh_rx, mdns_reload_rx).await;
            });
        }

        if run_in_background {
            let state = inner.clone();
            let stop = shutdown_rx.clone();
            tokio::spawn(async move {
                background::run_clipboard_watcher(state, stop).await;
            });
        }

        if run_in_background {
            let state = inner.clone();
            tokio::spawn(progress::run_progress_notes(state, shutdown_rx));
        }

        Ok(Self { inner })
    }

    pub fn allow_showing_window(&self) {
        self.inner.has_window.store(true, Ordering::Relaxed);
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.inner.local_addr
    }

    pub fn identity(&self) -> &DeviceIdentity {
        &self.inner.identity
    }

    pub fn config_dir(&self) -> &Path {
        &self.inner.config_dir
    }

    pub async fn config(&self) -> Config {
        self.inner.config.read().await.clone()
    }

    pub async fn update_config(&self, cfg: Config) -> Result<bool, String> {
        let mut current = self.inner.config.write().await;
        let name_changed = current.device_name != cfg.device_name;
        let restart_needed = cfg.port != self.inner.advertised_port;
        save_config_to(&self.inner.config_dir, &cfg)?;
        *current = cfg;
        drop(current);
        if name_changed {
            let cur = *self.inner.mdns_reload_tx.borrow();
            let _ = self.inner.mdns_reload_tx.send(cur.wrapping_add(1));
        }
        Ok(restart_needed)
    }

    pub async fn tailscale_self(&self) -> Option<TailscaleSelf> {
        self.inner.tailscale_self.read().await.clone()
    }

    pub async fn pairing_uri(&self) -> String {
        let cfg = self.inner.config.read().await.clone();
        let ts = self.inner.tailscale_self.read().await.clone();
        PairingInfo {
            name: cfg.device_name,
            fingerprint: self.inner.identity.fingerprint.clone(),
            port: self.inner.advertised_port,
            lan_ip: self.inner.advertised_lan_ip(),
            tailscale_ip: ts.as_ref().and_then(|t| t.ip.clone()),
            magic_dns: ts.and_then(|t| t.magic_dns),
        }
        .to_uri()
    }

    pub async fn list_peers(&self) -> Vec<DiscoveredPeer> {
        self.inner.merged_peers().await
    }

    pub fn subscribe(&self) -> broadcast::Receiver<NodeEvent> {
        self.inner.events.subscribe()
    }

    pub async fn respond_request(&self, id: u64, accept: bool) {
        if let Some(tx) = self.inner.pending.lock().await.remove(&id) {
            let _ = tx.send(accept);
        }
    }

    pub fn refresh_discovery(&self) {
        let cur = *self.inner.refresh_tx.borrow();
        let _ = self.inner.refresh_tx.send(cur.wrapping_add(1));
    }

    pub async fn unpair(&self, fingerprint: &str) -> Result<(), String> {
        self.inner
            .update_peers(|store| {
                store.remove_by_fp(fingerprint);
            })
            .await?;
        {
            let mut live = self.inner.discovered.write().await;
            if let Some(p) = live.get_mut(&fingerprint.to_ascii_lowercase()) {
                p.paired = false;
            }
        }
        self.inner
            .emit(NodeEvent::PeersUpdated(self.inner.merged_peers().await));
        Ok(())
    }

    pub async fn find_peer(&self, query: &str) -> Option<DiscoveredPeer> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return None;
        }
        let peers = self.inner.merged_peers().await;
        peers
            .into_iter()
            .filter(|p| {
                p.fingerprint.to_ascii_lowercase().starts_with(&q)
                    || p.device_id.to_ascii_lowercase() == q
                    || p.name.to_ascii_lowercase().contains(&q)
            })
            .min_by_key(|p| (!p.paired, p.name.to_ascii_lowercase() != q))
    }

    pub(crate) async fn resolve_peer_endpoints(
        &self,
        peer_fp: &str,
    ) -> Result<(String, Vec<PeerEndpoint>), String> {
        let peers = self.inner.merged_peers().await;
        if let Some(p) = peers
            .into_iter()
            .find(|p| p.fingerprint.eq_ignore_ascii_case(peer_fp))
        {
            if p.endpoints.is_empty() {
                return Err(format!("no known address for {}", p.name));
            }
            return Ok((p.name, p.endpoints));
        }
        Err("peer not found".to_string())
    }

    pub(crate) async fn connect_verified(
        &self,
        peer_fp: &str,
    ) -> Result<(String, TlsStream<TcpStream>, LinkKind), String> {
        let (peer_name, endpoints) = self.resolve_peer_endpoints(peer_fp).await?;
        let (tls, link, _) =
            connect_to_endpoints(&endpoints, self.inner.client_cfg.clone(), Some(peer_fp)).await?;
        Ok((peer_name, tls, link))
    }

    pub(crate) async fn connect_paired(
        &self,
        peer_fp: &str,
    ) -> Result<(String, TlsStream<TcpStream>, LinkKind), String> {
        if self.inner.peers.read().await.find_by_fp(peer_fp).is_none() {
            return Err("pair with this device first".to_string());
        }
        self.connect_verified(peer_fp).await
    }

    pub(crate) async fn expect_ack(
        tls: &mut TlsStream<TcpStream>,
        op_name: &str,
    ) -> Result<(), String> {
        let reply = tokio::time::timeout(Duration::from_secs(15), read_envelope(tls))
            .await
            .map_err(|_| format!("{op_name}: no reply from peer"))??;
        match reply {
            Envelope::Ack { ok: true, .. } => Ok(()),
            Envelope::Ack {
                ok: false, reason, ..
            } => Err(reason.unwrap_or_else(|| format!("{op_name} rejected"))),
            _ => Err(format!("unexpected ack for {op_name}")),
        }
    }

    pub fn shutdown(&self) {
        let _ = self.inner.shutdown_tx.send(true);
    }

    pub async fn stop(&self) {
        self.shutdown();
        let _ = tokio::time::timeout(STOP_TIMEOUT, self.inner.shutdown_tx.closed()).await;
    }
}

pub async fn show_running_window(config_dir: &Path) -> Result<(), String> {
    let identity = load_or_create_identity(config_dir)?;
    let endpoint = PeerEndpoint {
        host: "127.0.0.1".to_string(),
        port: load_config_from(config_dir).port,
        kind: LinkKind::Direct,
    };
    let (mut tls, _, _) = connect_to_endpoints(
        &[endpoint],
        build_client_config(&identity)?,
        Some(&identity.fingerprint),
    )
    .await?;
    write_envelope(&mut tls, &Envelope::ShowWindow).await?;
    DroplineNode::expect_ack(&mut tls, "show window").await
}

pub fn parse_host_port(raw: &str, default_port: u16) -> Result<(String, u16), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("host is empty".to_string());
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (host, after) = rest
            .split_once(']')
            .ok_or_else(|| "unclosed IPv6 bracket".to_string())?;
        let port = if let Some(p) = after.strip_prefix(':') {
            p.parse::<u16>().map_err(|_| "invalid port".to_string())?
        } else {
            default_port
        };
        return Ok((host.to_string(), port));
    }
    if let Some((host, port_str)) = trimmed.rsplit_once(':')
        && !host.contains(':')
        && let Ok(port) = port_str.parse::<u16>()
    {
        return Ok((host.to_string(), port));
    }
    Ok((trimmed.to_string(), default_port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{pair_commitment, sas_code};
    use crate::notify::validate_open_url;
    use crate::protocol::{ClipboardKind, write_envelope};
    use crate::{sanitize_rel_path, sha256_hex, unique_dest_path};
    use std::path::Path;

    #[test]
    fn sanitize_rel_path_blocks_traversal() {
        assert_eq!(sanitize_rel_path("../etc/passwd"), None);
        assert_eq!(sanitize_rel_path("a/../../b"), None);
        assert_eq!(sanitize_rel_path("/abs/path.txt"), None);
        assert_eq!(
            sanitize_rel_path("C:\\Windows\\system32"),
            Some(PathBuf::from("C_/Windows/system32"))
        );
        assert_eq!(
            sanitize_rel_path("Re: Invoice.pdf"),
            Some(PathBuf::from("Re_ Invoice.pdf"))
        );
        let marks = if cfg!(windows) { "a_b.txt" } else { "a?b.txt" };
        assert_eq!(sanitize_rel_path("a?b.txt"), Some(PathBuf::from(marks)));
        assert_eq!(sanitize_rel_path("foo\0bar"), None);
        assert_eq!(sanitize_rel_path(""), None);
        assert_eq!(
            sanitize_rel_path("docs/report.pdf"),
            Some(PathBuf::from("docs/report.pdf"))
        );
        assert_eq!(
            sanitize_rel_path("notes\\todo.txt"),
            Some(PathBuf::from("notes/todo.txt"))
        );
    }

    #[test]
    fn sas_and_commitment_match_android() {
        let (a, b, na, nb) = (
            "a".repeat(64),
            "b".repeat(64),
            "1".repeat(64),
            "2".repeat(64),
        );
        assert_eq!(sas_code(&a, &b, &na, &nb), "334 547");
        assert_eq!(
            pair_commitment(&a, &b, &na),
            "2e386a4fd99039961e24df2dd4bf98bea01efcc121adc156b2294ce31088d074"
        );
    }

    #[test]
    fn pairing_uri_round_trips() {
        let info = PairingInfo {
            name: "Fedora Desktop".to_string(),
            fingerprint: "a".repeat(64),
            port: 42420,
            lan_ip: Some("192.168.1.42".to_string()),
            tailscale_ip: Some("100.107.170.65".to_string()),
            magic_dns: Some("desktop.tail1234.ts.net".to_string()),
        };
        let uri = info.to_uri();
        assert!(uri.starts_with("dropline://pair?"));
        let decoded = PairingInfo::from_uri(&uri).expect("decode uri");
        assert_eq!(decoded, info);
    }

    #[test]
    fn url_validation_enforces_http_schemes() {
        assert!(validate_open_url("https://example.com/a?b=1").is_ok());
        assert!(validate_open_url("http://localhost:3000").is_ok());
        assert!(validate_open_url("javascript:alert(1)").is_err());
        assert!(validate_open_url("file:///etc/passwd").is_err());
        assert!(validate_open_url("https://example.com\nfoo").is_err());
    }

    #[test]
    fn clipboard_guard_suppresses_echo_and_allows_new() {
        let mut guard = ClipboardGuard::default();
        guard.record_remote_write("abc".to_string());
        assert!(!guard.should_broadcast("abc"));
        std::thread::sleep(Duration::from_millis(260));
        assert!(!guard.should_broadcast("abc"));
        assert!(guard.should_broadcast("def"));
        assert!(!guard.should_broadcast("def"));
    }

    #[test]
    fn parse_host_port_handles_ipv4_ipv6_and_defaults() {
        assert_eq!(
            parse_host_port("192.168.1.5:5000", 42420).unwrap(),
            ("192.168.1.5".to_string(), 5000)
        );
        assert_eq!(
            parse_host_port("mybox.local", 42420).unwrap(),
            ("mybox.local".to_string(), 42420)
        );
        assert_eq!(
            parse_host_port("[::1]:5555", 42420).unwrap(),
            ("::1".to_string(), 5555)
        );
        assert_eq!(
            parse_host_port("[fe80::1]", 42420).unwrap(),
            ("fe80::1".to_string(), 42420)
        );
        assert!(parse_host_port("", 42420).is_err());
        assert!(parse_host_port("[::1", 42420).is_err());
    }

    #[test]
    fn unique_dest_path_appends_incrementing_suffix() {
        let dir = temp_dir("unique-dest");
        let rel = Path::new("report.txt");
        let first = unique_dest_path(&dir, rel);
        assert_eq!(first, dir.join("report.txt"));
        std::fs::write(&first, b"1").unwrap();

        let second = unique_dest_path(&dir, rel);
        assert_eq!(second, dir.join("report (2).txt"));
        std::fs::write(&second, b"2").unwrap();

        let third = unique_dest_path(&dir, rel);
        assert_eq!(third, dir.join("report (3).txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dropline-test-{label}-{}-{}",
            std::process::id(),
            unix_now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn end_to_end_mutual_tls_pair_transfer_note_and_reject_untrusted() {
        let dir_a = temp_dir("node-a");
        let dir_b = temp_dir("node-b");
        let dir_c = temp_dir("node-c");
        let dl_b = dir_b.join("downloads");

        let node_a = DroplineNode::start(
            dir_a.clone(),
            Some(SocketAddr::from(([127, 0, 0, 1], 0))),
            false,
            false,
        )
        .await
        .expect("start A");
        let node_b = DroplineNode::start(
            dir_b.clone(),
            Some(SocketAddr::from(([127, 0, 0, 1], 0))),
            false,
            false,
        )
        .await
        .expect("start B");
        let node_c = DroplineNode::start(
            dir_c.clone(),
            Some(SocketAddr::from(([127, 0, 0, 1], 0))),
            false,
            false,
        )
        .await
        .expect("start C");

        let mut cfg_b = node_b.config().await;
        cfg_b.download_dir = dl_b.clone();
        cfg_b.notifications = false;
        node_b.update_config(cfg_b).await.unwrap();

        let mut rx_b = node_b.subscribe();
        let node_b_accept = node_b.clone();
        let accept_task = tokio::spawn(async move {
            while let Ok(ev) = rx_b.recv().await {
                if let NodeEvent::IncomingRequest(req) = ev
                    && matches!(req.kind, PendingKind::Pair)
                {
                    node_b_accept.respond_request(req.id, true).await;
                    return req.sas_code;
                }
            }
            String::new()
        });

        let mut rx_a_progress = node_a.subscribe();
        let progress_task = tokio::spawn(async move {
            let mut events = Vec::new();
            while let Ok(ev) = rx_a_progress.recv().await {
                if let NodeEvent::PairProgress(p) = ev {
                    let is_done = p.is_none();
                    events.push(p);
                    if is_done {
                        break;
                    }
                }
            }
            events
        });

        let mut rx_a = node_a.subscribe();
        let node_a_confirm = node_a.clone();
        let confirm_task = tokio::spawn(async move {
            while let Ok(ev) = rx_a.recv().await {
                if let NodeEvent::IncomingRequest(req) = ev
                    && matches!(req.kind, PendingKind::ConfirmPair)
                {
                    node_a_confirm.respond_request(req.id, true).await;
                    return req.sas_code;
                }
            }
            String::new()
        });

        let target_b = format!("127.0.0.1:{}", node_b.local_addr().port());
        let (paired_b, sas_a) = node_a.pair_target(&target_b).await.expect("pair A -> B");
        let sas_b = accept_task.await.unwrap();
        let pair_events = tokio::time::timeout(Duration::from_secs(3), progress_task)
            .await
            .expect("pair progress events")
            .unwrap();
        assert_eq!(sas_a, sas_b);
        assert_eq!(sas_a, confirm_task.await.unwrap());
        assert_eq!(paired_b.fingerprint, node_b.identity().fingerprint);
        assert!(pair_events.iter().any(|e| matches!(
            e,
            Some(p) if p.stage == PairStage::Connecting
        )));
        assert!(pair_events.iter().any(|e| matches!(
            e,
            Some(p) if p.stage == PairStage::WaitingForApproval && p.sas_code.as_deref() == Some(sas_a.as_str())
        )));
        assert_eq!(pair_events.last(), Some(&None));

        let mut cfg_a = node_a.config().await;
        cfg_a.device_name = "renamed-a".to_string();
        node_a.update_config(cfg_a).await.unwrap();
        let hello = node_a.inner.our_hello().await;
        crate::discovery::probe_endpoint(
            "127.0.0.1",
            node_b.local_addr().port(),
            LinkKind::Lan,
            node_a.inner.client_cfg.clone(),
            &hello,
        )
        .await
        .expect("hello A -> B");
        tokio::time::timeout(Duration::from_secs(3), async {
            while !node_b
                .list_peers()
                .await
                .iter()
                .any(|p| p.name == "renamed-a")
                || load_peers_from(&dir_b).unwrap().peers[0].name != "renamed-a"
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("peers lock deadlocked after rename");

        let mut rx_fail = node_a.subscribe();
        let missing = dir_a.join("does-not-exist");
        let fp_b = node_b.identity().fingerprint.clone();
        assert!(node_a.send_files(&fp_b, vec![missing]).await.is_err());
        let mut last = None;
        while let Ok(NodeEvent::TransferUpdated(p)) = rx_fail.try_recv() {
            last = Some(p);
        }
        assert!(last.is_some_and(|p| p.finished && p.error.is_some()));

        // Prepare two files: small text + 400 KiB binary spanning multiple 256 KiB chunks
        let f1 = dir_a.join("hello.txt");
        let f2 = dir_a.join("blob.bin");
        let f1_bytes = b"dropline test payload".to_vec();
        let f2_bytes: Vec<u8> = (0..(400 * 1024)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&f1, &f1_bytes).unwrap();
        std::fs::write(&f2, &f2_bytes).unwrap();

        let saved = node_a
            .send_files(&node_b.identity().fingerprint, vec![f1, f2])
            .await
            .expect("send files A -> B");
        assert_eq!(saved.len(), 2);
        assert_eq!(std::fs::read(&saved[0]).unwrap(), f1_bytes);
        assert_eq!(std::fs::read(&saved[1]).unwrap(), f2_bytes);

        let many: Vec<_> = (0..1000)
            .map(|i| {
                let path = dir_a.join(format!("many-{i:04}.txt"));
                std::fs::write(&path, i.to_string()).unwrap();
                path
            })
            .collect();
        let saved = node_a
            .send_files(&node_b.identity().fingerprint, many)
            .await
            .expect("send 1000 files");
        assert_eq!(saved.len(), 1000);
        assert_eq!(std::fs::read(&saved[999]).unwrap(), b"999");

        // Send a note A -> B and verify ActivityAdded
        let mut rx_b_note = node_b.subscribe();
        node_a
            .send_note(&node_b.identity().fingerprint, "hello from node A")
            .await
            .expect("send note A -> B");
        let got_note = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(NodeEvent::ActivityAdded(item)) = rx_b_note.recv().await
                    && item.kind == ActivityKind::NoteReceived
                {
                    return item.summary;
                }
            }
        })
        .await
        .expect("note event");
        assert_eq!(got_note, "hello from node A");

        // Untrusted node C tries ClipboardPush & OpenUrl to B -> rejected
        let (mut tls_c, _, _) = connect_to_endpoints(
            &[PeerEndpoint {
                host: "127.0.0.1".to_string(),
                port: node_b.local_addr().port(),
                kind: LinkKind::Direct,
            }],
            node_c.inner.client_cfg.clone(),
            None,
        )
        .await
        .unwrap();
        let payload = b"evil clip";
        write_envelope(
            &mut tls_c,
            &Envelope::ClipboardPush {
                kind: ClipboardKind::Text,
                size: payload.len() as u64,
                sha256: sha256_hex(payload),
            },
        )
        .await
        .unwrap();
        match read_envelope(&mut tls_c).await.unwrap() {
            Envelope::Ack { ok: false, .. } => {}
            other => panic!("expected untrusted clipboard rejection, got {other:?}"),
        }

        let (mut tls_c2, _, _) = connect_to_endpoints(
            &[PeerEndpoint {
                host: "127.0.0.1".to_string(),
                port: node_b.local_addr().port(),
                kind: LinkKind::Direct,
            }],
            node_c.inner.client_cfg.clone(),
            None,
        )
        .await
        .unwrap();
        write_envelope(
            &mut tls_c2,
            &Envelope::OpenUrl {
                url: "https://example.com".to_string(),
            },
        )
        .await
        .unwrap();
        match read_envelope(&mut tls_c2).await.unwrap() {
            Envelope::Ack { ok: false, .. } => {}
            other => panic!("expected untrusted URL rejection, got {other:?}"),
        }

        node_a.shutdown();
        node_b.shutdown();
        node_c.shutdown();
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
        let _ = std::fs::remove_dir_all(&dir_c);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn finding_peers_while_the_list_reloads_does_not_freeze() {
        let dir = temp_dir("peer-locks");
        let lo = Some(SocketAddr::from(([127, 0, 0, 1], 0)));
        let node = DroplineNode::start(dir.clone(), lo, false, false)
            .await
            .unwrap();
        let mut tasks = Vec::new();
        for worker in 0..12u32 {
            let state = node.inner.clone();
            tasks.push(tokio::spawn(async move {
                for round in 0..300u32 {
                    match worker % 3 {
                        0 => drop(state.merged_peers().await),
                        1 => state.reload_peers().await,
                        _ => {
                            let fp = format!("{:064x}", worker * 1000 + round);
                            let endpoint = PeerEndpoint {
                                host: "10.0.0.2".into(),
                                port: 1,
                                kind: LinkKind::Lan,
                            };
                            state
                                .record_live_peer(
                                    "id".into(),
                                    "n".into(),
                                    OsKind::Linux,
                                    fp,
                                    endpoint,
                                )
                                .await;
                        }
                    }
                }
            }));
        }
        let all = async {
            for task in tasks {
                task.await.unwrap();
            }
        };
        assert!(
            tokio::time::timeout(Duration::from_secs(20), all)
                .await
                .is_ok()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn initiator_rejecting_the_code_does_not_trust_the_peer() {
        let (dir_a, dir_b) = (temp_dir("reject-a"), temp_dir("reject-b"));
        let lo = Some(SocketAddr::from(([127, 0, 0, 1], 0)));
        let a = DroplineNode::start(dir_a.clone(), lo, false, false)
            .await
            .unwrap();
        let b = DroplineNode::start(dir_b.clone(), lo, false, false)
            .await
            .unwrap();
        let mut cfg = b.config().await;
        cfg.notifications = false;
        b.update_config(cfg).await.unwrap();
        for (node, answer) in [(a.clone(), false), (b.clone(), true)] {
            let mut rx = node.subscribe();
            tokio::spawn(async move {
                while let Ok(ev) = rx.recv().await {
                    if let NodeEvent::IncomingRequest(req) = ev {
                        node.respond_request(req.id, answer).await;
                    }
                }
            });
        }
        let target = format!("127.0.0.1:{}", b.local_addr().port());
        assert!(a.pair_target(&target).await.is_err());
        assert!(a.inner.peers.read().await.peers.is_empty());
        a.shutdown();
        b.shutdown();
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[tokio::test]
    async fn processes_sharing_a_config_dir_keep_each_others_peers() {
        let dir = temp_dir("shared");
        let lo = Some(SocketAddr::from(([127, 0, 0, 1], 0)));
        let daemon = DroplineNode::start(dir.clone(), lo, false, false)
            .await
            .unwrap();
        let cli = DroplineNode::start(dir.clone(), lo, false, false)
            .await
            .unwrap();
        let peer = |c: &str| crate::config::TrustedPeer {
            device_id: c.repeat(16),
            name: c.to_string(),
            os: OsKind::Linux,
            fingerprint: c.repeat(64),
            lan_ip: None,
            direct_ip: None,
            tailscale_ip: None,
            magic_dns: None,
            port: 1,
            paired_at_ms: 0,
        };
        cli.inner
            .update_peers(|s| s.upsert(peer("a")))
            .await
            .unwrap();
        daemon
            .inner
            .update_peers(|s| s.upsert(peer("b")))
            .await
            .unwrap();
        assert_eq!(load_peers_from(&dir).unwrap().peers.len(), 2);
        assert_eq!(daemon.list_peers().await.len(), 2);
        cli.inner.reload_peers().await;
        assert_eq!(cli.list_peers().await.len(), 2);
        daemon.shutdown();
        cli.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
