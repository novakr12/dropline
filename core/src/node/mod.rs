mod background;
mod client;
mod progress;
mod server;
#[cfg(test)]
mod tests;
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
/// Cap on the untruncated text kept with an activity item, so one huge clipboard or note cannot
/// bloat the event channel and the activity list. Truncation happens on a char boundary.
const MAX_ACTIVITY_TEXT_BYTES: usize = 131_072;
/// Hard cap on approval prompts that may wait for the user at once, and the per-device cap on top
/// of it. Untrusted peers can open as many connections as they like, so without a cap a flood of
/// pairing or file offers would bury the real prompt.
const MAX_PENDING_APPROVALS: usize = 4;

/// Shorten `text` to at most [`MAX_ACTIVITY_TEXT_BYTES`] bytes without splitting a character,
/// marking the cut with an ellipsis.
pub(crate) fn cap_activity_text(text: &str) -> String {
    if text.len() <= MAX_ACTIVITY_TEXT_BYTES {
        return text.to_string();
    }
    let mut end = MAX_ACTIVITY_TEXT_BYTES - '…'.len_utf8();
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + '…'.len_utf8());
    out.push_str(&text[..end]);
    out.push('…');
    out
}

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

/// What became of a prompt asking the user to approve an incoming request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ApprovalOutcome {
    /// The user said yes, optionally to a folder they picked instead of the default one.
    Approved(Option<PathBuf>),
    /// The user said no, or the prompt timed out.
    Declined,
    /// The prompt was never shown: the queue is full or this device already has one open.
    Refused,
}

impl ApprovalOutcome {
    pub(crate) fn is_approved(&self) -> bool {
        matches!(self, Self::Approved(_))
    }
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

type PendingEntry = (String, oneshot::Sender<Option<Option<PathBuf>>>);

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
    /// Outstanding prompts, keyed by request id, each remembering the device that asked for it.
    /// The answer is `None` when declined, `Some(None)` when accepted into the default folder and
    /// `Some(Some(dir))` when accepted into a folder the user picked.
    pub pending: Mutex<HashMap<u64, PendingEntry>>,
    pub active_transfers: Mutex<HashMap<String, watch::Sender<bool>>>,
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

    pub(crate) async fn register_transfer(&self, id: &str) -> watch::Receiver<bool> {
        let (tx, rx) = watch::channel(false);
        self.active_transfers
            .lock()
            .await
            .insert(id.to_string(), tx);
        rx
    }

    pub(crate) async fn unregister_transfer(&self, id: &str) {
        self.active_transfers.lock().await.remove(id);
    }
}

pub(crate) async fn wait_cancelled(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

impl SharedState {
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
        self.emit_activity_with_text(peer_name, kind, summary, detail, paths, None);
    }

    /// Same as [`Self::emit_activity`], but also keeps the untruncated text the summary was cut
    /// from, so the UI can show it in full and copy all of it.
    pub(crate) fn emit_activity_with_text(
        &self,
        peer_name: &str,
        kind: ActivityKind,
        summary: String,
        detail: String,
        paths: Vec<PathBuf>,
        full_text: Option<&str>,
    ) {
        let item = ActivityItem {
            id: self.next_uid(),
            timestamp_ms: unix_now_ms(),
            peer_name: peer_name.to_string(),
            kind,
            summary,
            detail,
            paths,
            full_text: full_text.map(cap_activity_text),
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
        let mut next = load_peers_from(&self.config_dir).unwrap_or_else(|| store.clone());
        change(&mut next);
        save_peers_to(&self.config_dir, &next)?;
        *store = next;
        Ok(())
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
                    link: None,
                },
            );
        }

        for (key, d) in live.iter() {
            if let Some(existing) = by_fp.get_mut(key) {
                existing.online = d.online;
                existing.last_seen_ms = existing.last_seen_ms.max(d.last_seen_ms);
                existing.name = d.name.clone();
                existing.os = d.os;
                existing.link = d.link;
                for ep in &d.endpoints {
                    if !existing
                        .endpoints
                        .iter()
                        .any(|e| e.host == ep.host && e.port == ep.port)
                    {
                        existing.endpoints.push(ep.clone());
                    }
                }
                existing.endpoints.sort_by_key(|e| e.kind.priority());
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
                if entry
                    .link
                    .is_none_or(|link| endpoint.kind.priority() < link.priority())
                {
                    entry.link = Some(endpoint.kind);
                }
                // Keep the newest two addresses per link: a device that moves around leaves dead
                // ones behind, and each of them delays every send.
                let kind = endpoint.kind;
                entry
                    .endpoints
                    .retain(|e| e.host != endpoint.host || e.port != endpoint.port);
                entry.endpoints.insert(0, endpoint);
                let mut same_kind = 0;
                entry.endpoints.retain(|e| {
                    same_kind += usize::from(e.kind == kind);
                    e.kind != kind || same_kind <= 2
                });
            } else {
                live.insert(
                    key,
                    DiscoveredPeer {
                        device_id,
                        name,
                        os,
                        fingerprint,
                        link: Some(endpoint.kind),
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

    pub(crate) async fn set_peer_link(&self, fingerprint: &str, link: LinkKind) {
        let key = fingerprint.to_ascii_lowercase();
        let changed = self
            .discovered
            .write()
            .await
            .get_mut(&key)
            .is_some_and(|entry| entry.link.replace(link) != Some(link));
        if changed {
            self.emit(NodeEvent::PeersUpdated(self.merged_peers().await));
        }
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

    /// Show `req` to the user and wait for an answer. Overlapping prompts from the same device are
    /// merged into the one that is already on screen, and the total number of prompts is capped, so
    /// a peer that keeps asking can never bury the request the user is actually looking at.
    pub(crate) async fn request_user_approval(&self, req: PendingRequest) -> ApprovalOutcome {
        let id = req.id;
        let peer_fp = req.peer_fp.to_ascii_lowercase();
        // A file offer gets longer, because answering it may mean browsing folders in the OS
        // picker first.
        let wait = match req.kind {
            PendingKind::FileOffer { .. } => Duration::from_secs(120),
            PendingKind::Pair | PendingKind::ConfirmPair => Duration::from_secs(60),
        };
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().await;
            if pending.len() >= MAX_PENDING_APPROVALS
                || pending.values().any(|(fp, _)| *fp == peer_fp)
            {
                return ApprovalOutcome::Refused;
            }
            pending.insert(id, (peer_fp, tx));
        }
        self.emit(NodeEvent::IncomingRequest(req));
        let chosen = tokio::time::timeout(wait, rx)
            .await
            .ok()
            .and_then(Result::ok)
            .flatten();
        self.pending.lock().await.remove(&id);
        self.emit(NodeEvent::RequestResolved(id));
        match chosen {
            Some(custom_dir) => ApprovalOutcome::Approved(custom_dir),
            None => ApprovalOutcome::Declined,
        }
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

        let mut cleanup_dirs = Vec::with_capacity(2 + config.recent_save_dirs.len());
        cleanup_dirs.push(config.download_dir.clone());
        if let Some(photo_dir) = &config.photo_dir
            && !cleanup_dirs.contains(photo_dir)
        {
            cleanup_dirs.push(photo_dir.clone());
        }
        for dir in &config.recent_save_dirs {
            if !cleanup_dirs.contains(dir) {
                cleanup_dirs.push(dir.clone());
            }
        }
        tokio::spawn(async move {
            for dir in cleanup_dirs {
                crate::protocol::remove_abandoned_parts(&dir).await;
            }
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
            active_transfers: Mutex::new(HashMap::new()),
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
        self.pairing_uri_and_lan().await.0
    }

    /// Return the current pairing URI together with the freshly detected LAN IPv4 address
    /// without blocking the async runtime or UI thread.
    pub async fn pairing_uri_and_lan(&self) -> (String, Option<String>) {
        let cfg = self.inner.config.read().await.clone();
        let ts = self.inner.tailscale_self.read().await.clone();
        let local_ip = self.inner.local_addr.ip();
        let lan_ip = if local_ip.is_loopback() {
            Some(local_ip.to_string())
        } else {
            tokio::task::spawn_blocking(detect_local_ipv4)
                .await
                .ok()
                .flatten()
        };
        let uri = PairingInfo {
            name: cfg.device_name,
            fingerprint: self.inner.identity.fingerprint.clone(),
            port: self.inner.advertised_port,
            lan_ip: lan_ip.clone(),
            tailscale_ip: ts.as_ref().and_then(|t| t.ip.clone()),
            magic_dns: ts.and_then(|t| t.magic_dns),
        }
        .to_uri();
        (uri, lan_ip)
    }

    pub async fn list_peers(&self) -> Vec<DiscoveredPeer> {
        self.inner.merged_peers().await
    }

    pub fn subscribe(&self) -> broadcast::Receiver<NodeEvent> {
        self.inner.events.subscribe()
    }

    pub async fn respond_request(&self, id: u64, accept: bool) {
        if let Some((_, tx)) = self.inner.pending.lock().await.remove(&id) {
            let _ = tx.send(accept.then_some(None));
        }
    }

    /// Accept the incoming transfer behind `id` and put it in `dest_dir` instead of the folder
    /// Dropline would have picked on its own.
    pub async fn respond_request_to(&self, id: u64, dest_dir: PathBuf) {
        if let Some((_, tx)) = self.inner.pending.lock().await.remove(&id) {
            let _ = tx.send(Some(Some(dest_dir)));
        }
    }

    /// Cancel an active inbound or outbound transfer by `transfer_id`.
    pub async fn cancel_transfer(&self, transfer_id: &str) -> bool {
        if let Some(tx) = self.inner.active_transfers.lock().await.get(transfer_id) {
            let _ = tx.send(true);
            true
        } else {
            false
        }
    }

    pub fn refresh_discovery(&self) {
        let cur = *self.inner.refresh_tx.borrow();
        let _ = self.inner.refresh_tx.send(cur.wrapping_add(1));
    }

    pub fn has_discovery(&self) -> bool {
        self.inner.refresh_tx.receiver_count() > 0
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
        let _ = tokio::task::spawn_blocking(crate::clipboard::release_clipboard).await;
    }
}

const INSTANCE_LOCK_FILE: &str = "instance.lock";
const INSTANCE_PORT_FILE: &str = "instance.port";

/// Exclusive per-config-dir lock that prevents a second GUI or daemon from starting even
/// after the configured port has been changed on disk.
pub struct InstanceLock {
    _file: std::fs::File,
    port_path: PathBuf,
    recorded: bool,
}

impl InstanceLock {
    /// Acquire the instance lock. Returns `Ok(None)` when another instance already holds it.
    pub fn try_acquire(config_dir: &Path) -> Result<Option<Self>, String> {
        std::fs::create_dir_all(config_dir).map_err(|e| format!("create config dir: {e}"))?;
        let lock_path = config_dir.join(INSTANCE_LOCK_FILE);
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options
            .open(&lock_path)
            .map_err(|e| format!("open instance lock: {e}"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self {
                _file: file,
                port_path: config_dir.join(INSTANCE_PORT_FILE),
                recorded: false,
            })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(format!("lock instance file: {e}")),
        }
    }

    /// Record the port this running instance actually bound, in a separate file so Windows
    /// mandatory locking on `instance.lock` does not prevent a second launch from reading it.
    pub fn record_port(&mut self, port: u16) -> Result<(), String> {
        crate::atomic_write(&self.port_path, port.to_string().as_bytes())
            .map_err(|e| format!("write instance port: {e}"))?;
        self.recorded = true;
        Ok(())
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        if self.recorded {
            let _ = std::fs::remove_file(&self.port_path);
        }
    }
}

pub fn read_running_port(config_dir: &Path) -> Option<u16> {
    let raw = std::fs::read_to_string(config_dir.join(INSTANCE_PORT_FILE)).ok()?;
    raw.trim().parse::<u16>().ok().filter(|&p| p > 0)
}

pub async fn show_running_window(config_dir: &Path) -> Result<(), String> {
    let identity = load_or_create_identity(config_dir)?;
    let port = read_running_port(config_dir).unwrap_or_else(|| load_config_from(config_dir).port);
    let endpoint = PeerEndpoint {
        host: "127.0.0.1".to_string(),
        port,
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
