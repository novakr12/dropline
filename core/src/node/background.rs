use super::{CLIPBOARD_TIMEOUT, DroplineNode, NodeEvent, SharedState};
#[cfg(target_os = "linux")]
use crate::clipboard::read_clipboard_async;
use crate::clipboard::{ClipboardPayload, MAX_AUTO_SYNC_IMAGE_BYTES, read_arboard_clipboard_async};
use crate::config::Config;
use crate::discovery::{MdnsService, probe_endpoint, query_tailscale_status};
use crate::protocol::Envelope;
use crate::{DiscoveredPeer, LinkKind, OsKind, PeerEndpoint, detect_local_ipv4};
use mdns_sd::ServiceEvent;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinSet;

const PEER_STALE_MS: u64 = 90_000;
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
                        }
                    }
                }
                _ = refresh.changed() => {
                    refresh_tailscale_and_trusted(&state).await;
                }
                _ = interval.tick() => {
                    refresh_tailscale_and_trusted(&state).await;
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
                    refresh_tailscale_and_trusted(&state).await;
                }
                _ = interval.tick() => {
                    refresh_tailscale_and_trusted(&state).await;
                }
            }
        }
    }

    if let Some((svc, _)) = mdns.take() {
        svc.shutdown();
    }
}

async fn refresh_tailscale_and_trusted(state: &Arc<SharedState>) {
    state.reload_peers().await;
    let port = state.advertised_port;
    let our_hello = state.our_hello().await;

    if let Some((ts_self, ts_peers)) = query_tailscale_status().await {
        *state.tailscale_self.write().await = Some(ts_self.clone());
        state.emit(NodeEvent::TailscaleUpdated(Some(ts_self)));

        for peer in ts_peers {
            let st = state.clone();
            let hello = our_hello.clone();
            tokio::spawn(async move {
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
                    &peer.ip,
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
                            host: peer.ip,
                            port: remote_port,
                            kind: LinkKind::Tailscale,
                        },
                    )
                    .await;
                }
            });
        }
    }

    // Probe saved trusted peers concurrently and mark unreachable ones offline if stale.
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

async fn clipboard_receivers(state: &SharedState) -> Option<(Config, Vec<DiscoveredPeer>)> {
    let cfg = state.config.read().await.clone();
    if !cfg.sync_clipboard {
        return None;
    }
    let peers = state.merged_peers().await;
    let online_paired: Vec<_> = peers.into_iter().filter(|p| p.paired && p.online).collect();
    (!online_paired.is_empty()).then_some((cfg, online_paired))
}

async fn broadcast_clipboard(
    state: &Arc<SharedState>,
    sends: &mut JoinSet<()>,
    (cfg, online_paired): (Config, Vec<DiscoveredPeer>),
    payload: ClipboardPayload,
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
        .filter(|p| {
            let ts_only = p.primary_link() == Some(LinkKind::Tailscale);
            !is_image
                || (p.os != OsKind::Android
                    && (!ts_only || cfg.sync_clipboard_images_over_tailscale))
        })
        .map(|p| p.fingerprint)
        .collect();
    send_clipboard_to_all(&node, targets, payload, sends);
}

pub(super) fn send_clipboard_to_all(
    node: &DroplineNode,
    targets: Vec<String>,
    payload: ClipboardPayload,
    sends: &mut JoinSet<()>,
) {
    *sends = JoinSet::new();
    let payload = Arc::new(payload);
    for fingerprint in targets {
        let node = node.clone();
        let payload = payload.clone();
        sends.spawn(async move {
            let send = node.send_clipboard(&fingerprint, &payload);
            let _ = tokio::time::timeout(CLIPBOARD_TIMEOUT, send).await;
        });
    }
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
                broadcast_clipboard(state, sends, receivers, payload).await;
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
    if unsent_earlier || (received_image && matches!(payload, ClipboardPayload::ImagePng(_))) {
        remember_clipboard(state, &payload).await;
    } else {
        broadcast_clipboard(state, sends, receivers, payload).await;
    }
}
