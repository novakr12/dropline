use super::{CLIPBOARD_TIMEOUT, DroplineNode, NodeEvent, SharedState};
#[cfg(target_os = "linux")]
use crate::clipboard::read_clipboard_async;
use crate::clipboard::{ClipboardPayload, MAX_AUTO_SYNC_IMAGE_BYTES, read_arboard_clipboard_async};
use crate::config::Config;
use crate::discovery::{
    MdnsService, TailscalePeer, TailscaleSelf, probe_endpoint, query_tailscale_status,
};
use crate::protocol::Envelope;
use crate::{DEFAULT_PORT, DiscoveredPeer, LinkKind, OsKind, PeerEndpoint, detect_local_ipv4};
use mdns_sd::ServiceEvent;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinSet;

const PEER_STALE_MS: u64 = 90_000;
const CLIPBOARD_RETRY_PAUSE: Duration = Duration::from_secs(2);
#[cfg(target_os = "linux")]
const WATCH_RESTART_PAUSE: Duration = Duration::from_secs(5);

async fn start_mdns_for(
    state: &SharedState,
) -> Option<(MdnsService, mdns_sd::Receiver<ServiceEvent>)> {
    let cfg = state.config.read().await.clone();
    let lan_ip = detect_local_ipv4();
    MdnsService::start(
        &state.identity.device_id,
        &cfg.device_name,
        OsKind::detect(),
        &state.identity.fingerprint,
        state.advertised_port,
        lan_ip.as_deref(),
    )
    .ok()
}

pub(crate) async fn run_discovery_loop(
    state: Arc<SharedState>,
    mut stop: watch::Receiver<bool>,
    mut refresh: watch::Receiver<u64>,
    mut mdns_reload: watch::Receiver<u64>,
) {
    let mut mdns = start_mdns_for(&state).await;
    let mut by_fullname: HashMap<String, String> = HashMap::new();
    let own_id = state.identity.device_id.clone();
    let mut tailscale_missed = false;

    let mut interval = tokio::time::interval(Duration::from_secs(60));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        if let Some((_, ref rx)) = mdns {
            tokio::select! {
                changed = stop.changed() => {
                    if changed.is_ok() && *stop.borrow() {
                        break;
                    }
                }
                _ = mdns_reload.changed() => {
                    if let Some((svc, _)) = mdns.take() {
                        svc.shutdown();
                    }
                    by_fullname.clear();
                    mdns = start_mdns_for(&state).await;
                }
                ev = rx.recv_async() => {
                    match ev {
                        Ok(ServiceEvent::ServiceResolved(resolved)) => {
                            if let Some(rec) = MdnsService::parse_resolved(&resolved, &own_id) {
                                by_fullname.insert(rec.fullname.clone(), rec.fingerprint.clone());
                                state
                                    .record_live_peer(
                                        rec.device_id,
                                        rec.name,
                                        rec.os,
                                        rec.fingerprint,
                                        PeerEndpoint {
                                            host: rec.ip,
                                            port: rec.port,
                                            kind: LinkKind::Lan,
                                        },
                                    )
                                    .await;
                            }
                        }
                        Ok(ServiceEvent::ServiceRemoved(_, fullname)) => {
                            if let Some(fp) = by_fullname.remove(&fullname) {
                                let key = fp.to_ascii_lowercase();
                                if let Some(p) = state.discovered.write().await.get_mut(&key) {
                                    p.online = false;
                                }
                                state.emit(NodeEvent::PeersUpdated(state.merged_peers().await));
                            }
                        }
                        Ok(_) => {}
                        Err(_) => {
                            if let Some((svc, _)) = mdns.take() {
                                svc.shutdown();
                            }
                            by_fullname.clear();
                        }
                    }
                }
                _ = refresh.changed() => {
                    refresh_tailscale_and_trusted(&state, &by_fullname, &mut tailscale_missed)
                        .await;
                }
                _ = interval.tick() => {
                    refresh_tailscale_and_trusted(&state, &by_fullname, &mut tailscale_missed)
                        .await;
                }
            }
        } else {
            tokio::select! {
                changed = stop.changed() => {
                    if changed.is_ok() && *stop.borrow() {
                        break;
                    }
                }
                _ = mdns_reload.changed() => {
                    mdns = start_mdns_for(&state).await;
                }
                _ = refresh.changed() => {
                    refresh_tailscale_and_trusted(&state, &by_fullname, &mut tailscale_missed)
                        .await;
                }
                _ = interval.tick() => {
                    refresh_tailscale_and_trusted(&state, &by_fullname, &mut tailscale_missed)
                        .await;
                }
            }
        }
    }

    if let Some((svc, _)) = mdns.take() {
        svc.shutdown();
    }
}

async fn refresh_tailscale_and_trusted(
    state: &Arc<SharedState>,
    advertised: &HashMap<String, String>,
    tailscale_missed: &mut bool,
) {
    state.reload_peers().await;
    let status = query_tailscale_status().await;
    let ts_peers = remember_tailscale(state, status, tailscale_missed).await;
    let our_hello = state.our_hello().await;

    let mut set = JoinSet::new();
    let mut ports = vec![DEFAULT_PORT];
    if state.advertised_port != DEFAULT_PORT {
        ports.push(state.advertised_port);
    }
    for (peer, port) in ts_peers
        .iter()
        .flat_map(|peer| ports.iter().map(move |port| (peer, *port)))
    {
        let st = state.clone();
        let hello = our_hello.clone();
        let host = peer.ip.clone();
        set.spawn(async move {
            if let Ok((
                Envelope::Hello {
                    device_id,
                    name,
                    os,
                    port: remote_port,
                    ..
                },
                fp,
            )) = probe_endpoint(
                &host,
                port,
                LinkKind::Tailscale,
                st.client_cfg.clone(),
                &hello,
            )
            .await
            {
                st.record_live_peer(
                    device_id,
                    name,
                    os,
                    fp,
                    PeerEndpoint {
                        host,
                        port: remote_port,
                        kind: LinkKind::Tailscale,
                    },
                )
                .await;
            }
        });
    }
    while set.join_next().await.is_some() {}

    probe_trusted(state, &our_hello).await;
    mark_silent_peers_offline(state, advertised).await;
}

/// Store our own Tailscale address, or clear it after two refreshes in a row without an answer.
pub(super) async fn remember_tailscale(
    state: &SharedState,
    status: Option<(TailscaleSelf, Vec<TailscalePeer>)>,
    missed: &mut bool,
) -> Vec<TailscalePeer> {
    let missed_before = std::mem::replace(missed, status.is_none());
    if let Some((ts_self, peers)) = status {
        *state.tailscale_self.write().await = Some(ts_self.clone());
        state.emit(NodeEvent::TailscaleUpdated(Some(ts_self)));
        return peers;
    }
    if missed_before && state.tailscale_self.write().await.take().is_some() {
        state.emit(NodeEvent::TailscaleUpdated(None));
    }
    Vec::new()
}

/// Probe saved trusted peers concurrently and mark unreachable ones offline if stale.
pub(super) async fn probe_trusted(state: &Arc<SharedState>, our_hello: &Envelope) {
    let trusted = state.merged_peers().await.into_iter().filter(|p| p.paired);
    let mut set = JoinSet::new();
    for tp in trusted {
        let st = state.clone();
        let hello = our_hello.clone();
        set.spawn(async move {
            let mut reached = false;
            for ep in tp.endpoints {
                if let Ok((
                    Envelope::Hello {
                        device_id,
                        name,
                        os,
                        port: remote_port,
                        ..
                    },
                    fp,
                )) =
                    probe_endpoint(&ep.host, ep.port, ep.kind, st.client_cfg.clone(), &hello).await
                    && fp.eq_ignore_ascii_case(&tp.fingerprint)
                {
                    st.record_live_peer(
                        device_id,
                        name,
                        os,
                        fp,
                        PeerEndpoint {
                            host: ep.host,
                            port: remote_port,
                            kind: ep.kind,
                        },
                    )
                    .await;
                    st.set_peer_link(&tp.fingerprint, ep.kind).await;
                    st.clipboard_guard
                        .lock()
                        .await
                        .peer_answered(&tp.fingerprint);
                    reached = true;
                    break;
                }
            }
            if !reached {
                st.mark_peer_offline_if_stale(&tp.fingerprint, PEER_STALE_MS)
                    .await;
            }
        });
    }
    while set.join_next().await.is_some() {}
}

/// Mark unpaired devices offline when they stopped answering and mDNS does not list them.
pub(super) async fn mark_silent_peers_offline(
    state: &SharedState,
    advertised: &HashMap<String, String>,
) {
    for peer in state.merged_peers().await {
        let key = peer.fingerprint.to_ascii_lowercase();
        if !peer.paired && !advertised.values().any(|fp| *fp == key) {
            state.mark_peer_offline_if_stale(&key, PEER_STALE_MS).await;
        }
    }
}

async fn clipboard_receivers(state: &SharedState) -> Option<(Config, Vec<DiscoveredPeer>)> {
    let cfg = state.config.read().await.clone();
    if !cfg.sync_clipboard {
        return None;
    }
    let peers = state.merged_peers().await;
    let online_paired: Vec<_> = peers.into_iter().filter(|p| p.paired && p.online).collect();
    (!online_paired.is_empty()).then_some((cfg, online_paired))
}

fn tailscale_allowed(cfg: &Config, payload: &ClipboardPayload) -> bool {
    cfg.sync_clipboard_images_over_tailscale || !matches!(payload, ClipboardPayload::ImagePng(_))
}

pub(super) async fn broadcast_clipboard(
    state: &Arc<SharedState>,
    sends: &mut JoinSet<()>,
    (cfg, online_paired): (Config, Vec<DiscoveredPeer>),
    payload: ClipboardPayload,
    sees_copies: bool,
) {
    let hash = payload.sha256_hex();
    let should_send = state.clipboard_guard.lock().await.should_broadcast(&hash);
    if !should_send {
        return;
    }

    let node = DroplineNode {
        inner: state.clone(),
    };
    let is_image = matches!(payload, ClipboardPayload::ImagePng(_));
    if is_image && payload.raw_bytes().len() > MAX_AUTO_SYNC_IMAGE_BYTES {
        return;
    }
    let targets = online_paired
        .into_iter()
        .filter(|p| !is_image || p.os != OsKind::Android)
        .map(|p| p.fingerprint)
        .collect();
    let tailscale_ok = tailscale_allowed(&cfg, &payload);
    send_clipboard_to_all(&node, targets, payload, tailscale_ok, sees_copies, sends);
}

/// `sees_copies` is true when copying the same content again is noticed. Polling cannot tell, so
/// there a failed send is repeated once, and once more after the device answers again.
pub(super) fn send_clipboard_to_all(
    node: &DroplineNode,
    targets: Vec<String>,
    payload: ClipboardPayload,
    tailscale_ok: bool,
    sees_copies: bool,
    sends: &mut JoinSet<()>,
) {
    *sends = JoinSet::new();
    let hash: Arc<str> = payload.sha256_hex().into();
    let payload = Arc::new(payload);
    for fingerprint in targets {
        let node = node.clone();
        let payload = payload.clone();
        let hash = hash.clone();
        sends.spawn(async move {
            let send = || send_clipboard_once(&node, &fingerprint, &payload, tailscale_ok);
            if send().await {
                return;
            }
            if sees_copies {
                let mut guard = node.inner.clipboard_guard.lock().await;
                guard.forget_failed(&hash);
            } else {
                tokio::time::sleep(CLIPBOARD_RETRY_PAUSE).await;
                let latest = node.inner.clipboard_guard.lock().await.is_latest(&hash);
                if latest && !send().await {
                    let mut guard = node.inner.clipboard_guard.lock().await;
                    guard.record_unsent(&hash, fingerprint);
                }
            }
        });
    }
}

async fn send_clipboard_once(
    node: &DroplineNode,
    fingerprint: &str,
    payload: &ClipboardPayload,
    tailscale_ok: bool,
) -> bool {
    let push = node.push_clipboard(fingerprint, payload, tailscale_ok);
    matches!(
        tokio::time::timeout(CLIPBOARD_TIMEOUT, push).await,
        Ok(Ok(_))
    )
}

pub(crate) async fn run_clipboard_watcher(
    state: Arc<SharedState>,
    mut stop: watch::Receiver<bool>,
) {
    tokio::select! {
        _ = stop.wait_for(|stopped| *stopped) => {}
        () = watch_clipboard(&state) => {}
    }
}

async fn watch_clipboard(state: &Arc<SharedState>) {
    let mut sends = JoinSet::new();

    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        let mut supported = false;
        loop {
            // Seed guard with current clipboard so startup does not broadcast stale content.
            if let Some(initial) = read_clipboard_async().await {
                remember_clipboard(state, &initial).await;
            }
            supported |= watch_wayland_clipboard("wl-paste", state, &mut sends).await;
            if !supported {
                break;
            }
            tokio::time::sleep(WATCH_RESTART_PAUSE).await;
        }
    }

    // Fallback polling when wl-paste --watch is unavailable or on non-Wayland platforms.
    let mut interval = tokio::time::interval(Duration::from_millis(1200));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut stale = true;
    loop {
        interval.tick().await;
        poll_clipboard(
            state,
            &mut sends,
            &mut stale,
            read_arboard_clipboard_async(),
        )
        .await;
    }
}

async fn remember_clipboard(state: &SharedState, payload: &ClipboardPayload) {
    let hash = payload.sha256_hex();
    state.clipboard_guard.lock().await.record_remote_write(hash);
}

#[cfg(target_os = "linux")]
pub(super) async fn watch_wayland_clipboard(
    program: &str,
    state: &Arc<SharedState>,
    sends: &mut JoinSet<()>,
) -> bool {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let mut printed = false;
    if let Ok(mut child) = tokio::process::Command::new(program)
        .args(["--watch", "printf", "1\n"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        && let Some(stdout) = child.stdout.take()
    {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(_)) = lines.next_line().await {
            printed = true;
            if let Some(receivers) = clipboard_receivers(state).await
                && let Some(payload) = read_clipboard_async().await
            {
                broadcast_clipboard(state, sends, receivers, payload, true).await;
            }
        }
    }
    printed
}

pub(super) async fn poll_clipboard(
    state: &Arc<SharedState>,
    sends: &mut JoinSet<()>,
    stale: &mut bool,
    read: impl Future<Output = Option<ClipboardPayload>>,
) {
    let Some(receivers) = clipboard_receivers(state).await else {
        *stale = true;
        return;
    };
    let received_image = std::mem::take(&mut state.clipboard_guard.lock().await.received_image);
    let payload = read.await;
    let unsent_earlier = std::mem::take(stale);
    let Some(payload) = payload else {
        return;
    };
    let hash = payload.sha256_hex();
    let resends = state.clipboard_guard.lock().await.take_resends(&hash);
    if !resends.is_empty() {
        let tailscale_ok = tailscale_allowed(&receivers.0, &payload);
        let payload = Arc::new(payload);
        for fingerprint in resends {
            let node = DroplineNode {
                inner: state.clone(),
            };
            let payload = payload.clone();
            sends.spawn(async move {
                send_clipboard_once(&node, &fingerprint, &payload, tailscale_ok).await;
            });
        }
        return;
    }
    if unsent_earlier || (received_image && matches!(payload, ClipboardPayload::ImagePng(_))) {
        remember_clipboard(state, &payload).await;
    } else {
        broadcast_clipboard(state, sends, receivers, payload, false).await;
    }
}
