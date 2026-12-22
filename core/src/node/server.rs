use super::{NodeEvent, PendingKind, PendingRequest, SharedState};
use crate::clipboard::{ClipboardPayload, write_clipboard_async};
use crate::config::TrustedPeer;
use crate::identity::{pair_commitment, random_nonce, sas_code};
use crate::notify::{open_url_safely, send_notification, validate_open_url};
use crate::protocol::{
    ClipboardKind, Envelope, keep_one_copy, read_envelope, read_envelope_up_to, recv_file_stream,
    write_envelope,
};
use crate::tls::peer_cert_fingerprint;
use crate::{
    ActivityKind, LinkKind, MAX_CLIPBOARD_BYTES, OsKind, PeerEndpoint, TransferDirection,
    TransferProgress, format_bytes, sha256_hex, unix_now_ms,
};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;

const DISCARD_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) async fn run_accept_loop(
    state: Arc<SharedState>,
    listener: TcpListener,
    mut stop: watch::Receiver<bool>,
) {
    let acceptor = TlsAcceptor::from(state.server_cfg.clone());
    loop {
        tokio::select! {
            changed = stop.changed() => {
                if changed.is_ok() && *stop.borrow() {
                    break;
                }
            }
            res = listener.accept() => {
                match res {
                    Ok((tcp, remote_addr)) => {
                        let Ok(permit) = state.conn_semaphore.clone().try_acquire_owned() else {
                            drop(tcp);
                            continue;
                        };
                        let _ = tcp.set_nodelay(true);
                        let acceptor = acceptor.clone();
                        let conn_state = state.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            if let Ok(Ok(tls)) = tokio::time::timeout(
                                Duration::from_secs(5),
                                acceptor.accept(tcp),
                            ).await {
                                let _ = handle_connection(conn_state, tls, remote_addr).await;
                            }
                        });
                    }
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        }
    }
}

async fn send_ack(
    tls: &mut tokio_rustls::server::TlsStream<TcpStream>,
    ok: bool,
    reason: Option<String>,
) -> Result<(), String> {
    write_envelope(tls, &Envelope::Ack { ok, reason }).await
}

async fn discard_incoming(tls: &mut tokio_rustls::server::TlsStream<TcpStream>) {
    let mut sink = tokio::io::sink();
    let _ = tokio::time::timeout(DISCARD_TIMEOUT, tokio::io::copy(tls, &mut sink)).await;
}

async fn pair_response(state: &SharedState, accepted: bool, reason: Option<&str>) -> Envelope {
    let name = state.config.read().await.device_name.clone();
    let ts = state.tailscale_self.read().await.clone();
    Envelope::PairResponse {
        accepted,
        name,
        os: OsKind::detect(),
        port: state.advertised_port().await,
        lan_ip: state.advertised_lan_ip(),
        tailscale_ip: ts.as_ref().and_then(|t| t.ip.clone()),
        magic_dns: ts.and_then(|t| t.magic_dns),
        reason: reason.map(ToString::to_string),
    }
}

async fn handle_connection(
    state: Arc<SharedState>,
    mut tls: tokio_rustls::server::TlsStream<TcpStream>,
    remote_addr: SocketAddr,
) -> Result<(), String> {
    let peer_fp = {
        let (_, conn) = tls.get_ref();
        peer_cert_fingerprint(conn.peer_certificates())?
    };

    state.reload_peers().await;
    let trusted_opt = state.peers.read().await.find_by_fp(&peer_fp).cloned();
    let limit = if trusted_opt.is_some() {
        crate::MAX_TRUSTED_ENVELOPE_BYTES
    } else {
        crate::MAX_ENVELOPE_BYTES
    };
    let msg = tokio::time::timeout(
        Duration::from_secs(15),
        read_envelope_up_to(&mut tls, limit),
    )
    .await
    .map_err(|_| "initial envelope timed out".to_string())??;

    match msg {
        Envelope::Ping => {
            write_envelope(&mut tls, &Envelope::Pong).await?;
        }
        Envelope::ShowWindow => {
            let allowed =
                peer_fp == state.identity.fingerprint && state.has_window.load(Ordering::Relaxed);
            if allowed {
                state.emit(NodeEvent::ShowWindow);
            }
            let reason = (!allowed).then(|| "no window to show".to_string());
            send_ack(&mut tls, allowed, reason).await?;
        }
        Envelope::Hello {
            device_id,
            name,
            os,
            port,
            lan_ip,
            tailscale_ip,
            magic_dns,
            ..
        } => {
            let reply = state.our_hello().await;
            write_envelope(&mut tls, &reply).await?;
            let host = remote_addr.ip().to_string();
            let kind = if tailscale_ip.as_deref() == Some(host.as_str()) {
                LinkKind::Tailscale
            } else {
                LinkKind::Lan
            };
            state
                .record_live_peer(
                    device_id,
                    name.clone(),
                    os,
                    peer_fp.clone(),
                    PeerEndpoint { host, port, kind },
                )
                .await;
            if let Some(mut tp) = trusted_opt {
                let mut changed = false;
                if lan_ip.is_some() && tp.lan_ip != lan_ip {
                    tp.lan_ip = lan_ip;
                    changed = true;
                }
                if tailscale_ip.is_some() && tp.tailscale_ip != tailscale_ip {
                    tp.tailscale_ip = tailscale_ip;
                    changed = true;
                }
                if magic_dns.is_some() && tp.magic_dns != magic_dns {
                    tp.magic_dns = magic_dns;
                    changed = true;
                }
                changed |= tp.remember_address(remote_addr.ip());
                if tp.name != name || tp.port != port {
                    tp.name = name;
                    tp.port = port;
                    changed = true;
                }
                if changed {
                    let _ = state
                        .update_peers(|store| {
                            if store.find_by_fp(&tp.fingerprint).is_some() {
                                store.upsert(tp);
                            }
                        })
                        .await;
                }
            }
        }
        Envelope::PairRequest {
            name,
            os,
            port,
            lan_ip,
            tailscale_ip,
            magic_dns,
            commitment,
        } => {
            let Some(commitment) = commitment else {
                let reason = Some("update Dropline on this device to pair");
                let reply = pair_response(&state, false, reason).await;
                return write_envelope(&mut tls, &reply).await;
            };
            let our_fp = &state.identity.fingerprint;
            let nonce = random_nonce()?;
            write_envelope(
                &mut tls,
                &Envelope::PairNonce {
                    nonce: nonce.clone(),
                },
            )
            .await?;
            let reveal = tokio::time::timeout(Duration::from_secs(15), read_envelope(&mut tls))
                .await
                .map_err(|_| "pairing nonce timed out".to_string())??;
            let Envelope::PairNonce { nonce: peer_nonce } = reveal else {
                return Err("unexpected pairing message".to_string());
            };
            if pair_commitment(&peer_fp, our_fp, &peer_nonce) != commitment {
                return Err("pairing commitment mismatch".to_string());
            }
            let code = sas_code(&peer_fp, our_fp, &peer_nonce, &nonce);
            let accepted = if trusted_opt.is_some() {
                true
            } else {
                state
                    .request_user_approval(PendingRequest {
                        id: state.next_uid(),
                        peer_name: name.clone(),
                        peer_os: os,
                        peer_fp: peer_fp.clone(),
                        sas_code: code.clone(),
                        kind: PendingKind::Pair,
                    })
                    .await
            };
            let cfg = state.config.read().await.clone();
            if accepted {
                let mut peer = TrustedPeer {
                    device_id: peer_fp[..16].to_string(),
                    name: name.clone(),
                    os,
                    fingerprint: peer_fp.clone(),
                    lan_ip: lan_ip.or_else(|| Some(remote_addr.ip().to_string())),
                    direct_ip: None,
                    tailscale_ip,
                    magic_dns,
                    port,
                    paired_at_ms: unix_now_ms(),
                };
                peer.remember_address(remote_addr.ip());
                let _ = state.update_peers(|store| store.upsert(peer)).await;
                state.emit_activity(
                    &name,
                    ActivityKind::Paired,
                    "Paired".to_string(),
                    format!("SAS {code}"),
                    None,
                );
                if cfg.notifications {
                    send_notification("Dropline", &format!("Paired with {name}"));
                }
                state.emit(NodeEvent::PeersUpdated(state.merged_peers().await));
            }
            let reason = (!accepted).then_some("pairing declined");
            let reply = pair_response(&state, accepted, reason).await;
            write_envelope(&mut tls, &reply).await?;
        }
        Envelope::FileOffer {
            transfer_id,
            mut files,
            total_bytes,
            backup,
        } => {
            let cfg = state.config.read().await.clone();
            let peer_name = trusted_opt
                .as_ref()
                .map(|p| p.name.clone())
                .unwrap_or_else(|| remote_addr.ip().to_string());
            let peer_os = trusted_opt.as_ref().map(|p| p.os).unwrap_or_default();
            let trusted = trusted_opt.is_some() && cfg.auto_accept_paired;
            let photo_dir = cfg.photo_dir.as_ref().filter(|_| backup);
            let backup_refusal = if !backup {
                None
            } else if !trusted {
                Some(
                    "turn on \"Auto-accept files from paired devices\" in Dropline on the computer",
                )
            } else if photo_dir.is_some_and(|dir| !dir.is_dir()) {
                Some("the photo backup folder is missing on the computer")
            } else {
                None
            };
            let accepted = if backup {
                backup_refusal.is_none()
            } else if trusted {
                true
            } else {
                state
                    .request_user_approval(PendingRequest {
                        id: state.next_uid(),
                        peer_name: peer_name.clone(),
                        peer_os,
                        peer_fp: peer_fp.clone(),
                        sas_code: String::new(),
                        kind: PendingKind::FileOffer {
                            transfer_id: transfer_id.clone(),
                            files: files.clone(),
                            total_bytes,
                        },
                    })
                    .await
            };
            write_envelope(
                &mut tls,
                &Envelope::FileAccept {
                    transfer_id: transfer_id.clone(),
                    accepted,
                    reason: (!accepted).then(|| backup_refusal.unwrap_or("declined").to_string()),
                },
            )
            .await?;
            if !accepted {
                return Ok(());
            }

            if photo_dir.is_some() {
                for file in &mut files {
                    if let Some(rest) = file.rel_path.strip_prefix("Photos/") {
                        file.rel_path = rest.to_string();
                    }
                }
            }
            let dest_dir = photo_dir.unwrap_or(&cfg.download_dir);
            crate::protocol::remove_abandoned_parts(dest_dir).await;
            let part_id = format!("{}-{}", std::process::id(), state.next_uid());
            let mut saved = Vec::with_capacity(files.len());
            let mut bytes_done = 0u64;
            let files_total = files.len();
            for (idx, meta) in files.iter().enumerate() {
                let progress_state = state.clone();
                let tid = transfer_id.clone();
                let pname = peer_name.clone();
                let fname = meta.rel_path.clone();
                let base = bytes_done;
                let mut local_done = 0u64;
                let mut last_emit = std::time::Instant::now();

                match recv_file_stream(&mut tls, dest_dir, &part_id, idx, meta, |chunk| {
                    local_done += chunk;
                    if last_emit.elapsed() >= Duration::from_millis(80)
                        || base + local_done == total_bytes
                    {
                        progress_state.emit(NodeEvent::TransferUpdated(TransferProgress {
                            transfer_id: tid.clone(),
                            peer_name: pname.clone(),
                            direction: TransferDirection::Receive,
                            current_file: fname.clone(),
                            files_done: idx,
                            files_total,
                            bytes_done: base + local_done,
                            bytes_total: total_bytes,
                            finished: false,
                            error: None,
                        }));
                        last_emit = std::time::Instant::now();
                    }
                })
                .await
                {
                    Ok(mut path) => {
                        if backup {
                            path = keep_one_copy(dest_dir, meta, path).await;
                        }
                        bytes_done += meta.size;
                        saved.push(path);
                    }
                    Err(err) => {
                        state.emit(NodeEvent::TransferUpdated(TransferProgress {
                            transfer_id: transfer_id.clone(),
                            peer_name,
                            direction: TransferDirection::Receive,
                            current_file: meta.rel_path.clone(),
                            files_done: idx,
                            files_total,
                            bytes_done,
                            bytes_total: total_bytes,
                            finished: true,
                            error: Some(err.clone()),
                        }));
                        let failed = Envelope::FileComplete {
                            transfer_id,
                            ok: false,
                            saved_paths: Vec::new(),
                            reason: Some(err),
                        };
                        write_envelope(&mut tls, &failed).await?;
                        discard_incoming(&mut tls).await;
                        return Ok(());
                    }
                }
            }

            let saved_strings: Vec<String> = saved
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            let _ = write_envelope(
                &mut tls,
                &Envelope::FileComplete {
                    transfer_id: transfer_id.clone(),
                    ok: true,
                    saved_paths: saved_strings,
                    reason: None,
                },
            )
            .await;

            state.emit(NodeEvent::TransferUpdated(TransferProgress {
                transfer_id,
                peer_name: peer_name.clone(),
                direction: TransferDirection::Receive,
                current_file: String::new(),
                files_done: files_total,
                files_total,
                bytes_done,
                bytes_total: total_bytes,
                finished: true,
                error: None,
            }));

            if backup {
                return Ok(());
            }
            let summary = if files_total == 1 {
                files[0].rel_path.clone()
            } else {
                format!("{files_total} files")
            };
            state.emit_activity(
                &peer_name,
                ActivityKind::FileReceived,
                summary.clone(),
                format_bytes(total_bytes),
                saved.first().cloned(),
            );
            if cfg.notifications {
                send_notification(&format!("From {peer_name}"), &summary);
            }
        }
        Envelope::ClipboardPush { kind, size, sha256 } => {
            let arrived = std::time::Instant::now();
            let Some(peer) = trusted_opt else {
                let _ = send_ack(&mut tls, false, Some("untrusted peer".to_string())).await;
                return Ok(());
            };
            if size as usize > MAX_CLIPBOARD_BYTES {
                let _ = send_ack(
                    &mut tls,
                    false,
                    Some("clipboard payload too large".to_string()),
                )
                .await;
                return Ok(());
            }
            let mut buf = vec![0u8; size as usize];
            tokio::time::timeout(Duration::from_secs(15), tls.read_exact(&mut buf))
                .await
                .map_err(|_| "clipboard read timed out".to_string())?
                .map_err(|e| format!("read clipboard bytes: {e}"))?;
            let got_sha = sha256_hex(&buf);
            if !got_sha.eq_ignore_ascii_case(&sha256) {
                let _ = send_ack(&mut tls, false, Some("SHA-256 mismatch".to_string())).await;
                return Ok(());
            }
            let accept = state
                .clipboard_guard
                .lock()
                .await
                .should_accept_remote(&got_sha, arrived);
            if !accept {
                send_ack(&mut tls, true, None).await?;
                return Ok(());
            }
            let payload = match kind {
                ClipboardKind::Text => {
                    ClipboardPayload::Text(String::from_utf8_lossy(&buf).into_owned())
                }
                ClipboardKind::ImagePng => ClipboardPayload::ImagePng(buf),
            };
            let preview = payload.preview();
            state
                .clipboard_guard
                .lock()
                .await
                .record_remote_write(got_sha);
            match write_clipboard_async(payload).await {
                Ok(()) => {
                    state.emit_activity(
                        &peer.name,
                        ActivityKind::ClipboardReceived,
                        preview,
                        "synced".to_string(),
                        None,
                    );
                    send_ack(&mut tls, true, None).await?;
                }
                Err(err) => {
                    send_ack(&mut tls, false, Some(err)).await?;
                }
            }
        }
        Envelope::OpenUrl { url } => {
            let Some(peer) = trusted_opt else {
                let _ = send_ack(&mut tls, false, Some("untrusted peer".to_string())).await;
                return Ok(());
            };
            match validate_open_url(&url) {
                Ok(clean) => {
                    let _ = open_url_safely(&clean);
                    let cfg = state.config.read().await.clone();
                    state.emit_activity(
                        &peer.name,
                        ActivityKind::UrlReceived,
                        clean.clone(),
                        "opened".to_string(),
                        None,
                    );
                    if cfg.notifications {
                        send_notification(&format!("Link from {}", peer.name), &clean);
                    }
                    send_ack(&mut tls, true, None).await?;
                }
                Err(err) => {
                    send_ack(&mut tls, false, Some(err)).await?;
                }
            }
        }
        Envelope::NotePush { text } => {
            let Some(peer) = trusted_opt else {
                let _ = send_ack(&mut tls, false, Some("untrusted peer".to_string())).await;
                return Ok(());
            };
            let clean = text.trim().to_string();
            let cfg = state.config.read().await.clone();
            state.emit_activity(
                &peer.name,
                ActivityKind::NoteReceived,
                clean.clone(),
                "note".to_string(),
                None,
            );
            if cfg.notifications {
                send_notification(&format!("Note from {}", peer.name), &clean);
            }
            send_ack(&mut tls, true, None).await?;
        }
        Envelope::Ack { .. }
        | Envelope::Pong
        | Envelope::PairNonce { .. }
        | Envelope::PairResponse { .. }
        | Envelope::FileAccept { .. }
        | Envelope::FileComplete { .. } => {}
    }

    Ok(())
}
