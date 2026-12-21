use super::{NodeEvent, PendingKind, PendingRequest, SharedState};
use crate::clipboard::{ClipboardPayload, write_clipboard_async};
use crate::config::{TrustedPeer, save_peers_to};
use crate::identity::sas_code;
use crate::notify::{open_url_safely, send_notification, validate_open_url};
use crate::protocol::{ClipboardKind, Envelope, read_envelope, recv_file_stream, write_envelope};
use crate::tls::peer_cert_fingerprint;
use crate::{
    ActivityKind, LinkKind, MAX_CLIPBOARD_BYTES, OsKind, PeerEndpoint, TransferDirection,
    TransferProgress, format_bytes, sha256_hex, unix_now_ms,
};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;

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

async fn handle_connection(
    state: Arc<SharedState>,
    mut tls: tokio_rustls::server::TlsStream<TcpStream>,
    remote_addr: SocketAddr,
) -> Result<(), String> {
    let peer_fp = {
        let (_, conn) = tls.get_ref();
        peer_cert_fingerprint(conn.peer_certificates())?
    };

    let trusted_opt = state.peers.read().await.find_by_fp(&peer_fp).cloned();
    let msg = tokio::time::timeout(Duration::from_secs(15), read_envelope(&mut tls))
        .await
        .map_err(|_| "initial envelope timed out".to_string())??;

    match msg {
        Envelope::Ping => {
            write_envelope(&mut tls, &Envelope::Pong).await?;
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
            if let Some(mut tp) = state.peers.read().await.find_by_fp(&peer_fp).cloned() {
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
                if tp.name != name || tp.port != port {
                    tp.name = name;
                    tp.port = port;
                    changed = true;
                }
                if changed {
                    let mut store = state.peers.write().await;
                    store.upsert(tp);
                    let _ = save_peers_to(&state.config_dir, &store);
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
        } => {
            let code = sas_code(&state.identity.fingerprint, &peer_fp);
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
            let ts = state.tailscale_self.read().await.clone();
            if accepted {
                let peer = TrustedPeer {
                    device_id: peer_fp[..16].to_string(),
                    name: name.clone(),
                    os,
                    fingerprint: peer_fp.clone(),
                    lan_ip: lan_ip.or_else(|| Some(remote_addr.ip().to_string())),
                    tailscale_ip,
                    magic_dns,
                    port,
                    paired_at_ms: unix_now_ms(),
                };
                {
                    let mut store = state.peers.write().await;
                    store.upsert(peer);
                    let _ = save_peers_to(&state.config_dir, &store);
                }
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
            write_envelope(
                &mut tls,
                &Envelope::PairResponse {
                    accepted,
                    name: cfg.device_name,
                    os: OsKind::detect(),
                    port: state.advertised_port().await,
                    lan_ip: state.advertised_lan_ip(),
                    tailscale_ip: ts.as_ref().and_then(|t| t.ip.clone()),
                    magic_dns: ts.and_then(|t| t.magic_dns),
                    reason: if accepted {
                        None
                    } else {
                        Some("pairing declined".to_string())
                    },
                },
            )
            .await?;
        }
        Envelope::FileOffer {
            transfer_id,
            files,
            total_bytes,
        } => {
            let cfg = state.config.read().await.clone();
            let peer_name = trusted_opt
                .as_ref()
                .map(|p| p.name.clone())
                .unwrap_or_else(|| remote_addr.ip().to_string());
            let peer_os = trusted_opt.as_ref().map(|p| p.os).unwrap_or_default();
            let accepted = if trusted_opt.is_some() && cfg.auto_accept_paired {
                true
            } else {
                state
                    .request_user_approval(PendingRequest {
                        id: state.next_uid(),
                        peer_name: peer_name.clone(),
                        peer_os,
                        peer_fp: peer_fp.clone(),
                        sas_code: sas_code(&state.identity.fingerprint, &peer_fp),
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
                    reason: if accepted {
                        None
                    } else {
                        Some("declined".to_string())
                    },
                },
            )
            .await?;
            if !accepted {
                return Ok(());
            }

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

                match recv_file_stream(
                    &mut tls,
                    &cfg.download_dir,
                    &transfer_id,
                    idx,
                    meta,
                    |chunk| {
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
                    },
                )
                .await
                {
                    Ok(path) => {
                        bytes_done += meta.size;
                        saved.push(path);
                    }
                    Err(err) => {
                        let _ = write_envelope(
                            &mut tls,
                            &Envelope::FileComplete {
                                transfer_id: transfer_id.clone(),
                                ok: false,
                                saved_paths: Vec::new(),
                                reason: Some(err.clone()),
                            },
                        )
                        .await;
                        state.emit(NodeEvent::TransferUpdated(TransferProgress {
                            transfer_id,
                            peer_name,
                            direction: TransferDirection::Receive,
                            current_file: meta.rel_path.clone(),
                            files_done: idx,
                            files_total,
                            bytes_done,
                            bytes_total: total_bytes,
                            finished: true,
                            error: Some(err),
                        }));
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
        Envelope::ClipboardPush {
            kind,
            size,
            sha256,
            copied_at_ms,
        } => {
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
            let accept = state.clipboard_guard.lock().await.should_accept_remote(
                &got_sha,
                copied_at_ms,
                unix_now_ms(),
            );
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
        | Envelope::PairResponse { .. }
        | Envelope::FileAccept { .. }
        | Envelope::FileComplete { .. } => {}
    }

    Ok(())
}
