use super::{
    ApprovalOutcome, NodeEvent, PendingKind, PendingRequest, SharedState, cap_activity_text,
};
use crate::clipboard::{ClipboardPayload, write_clipboard_async};
use crate::config::{Config, TrustedPeer};
use crate::identity::{pair_commitment, random_nonce, sas_code};
use crate::notify::{
    open_url_safely, send_file_notification, send_notification, validate_open_url,
};
use crate::protocol::{
    Batch, ClipboardKind, Envelope, FileMeta, StagedFile, TransferPartLock, commit_staged_file,
    keep_one_copy, read_envelope, read_envelope_up_to, recv_file_stream, recv_file_stream_staged,
    remove_abandoned_parts, remove_parts_for_transfer, write_envelope,
};
use crate::tls::peer_cert_fingerprint;
use crate::{
    ActivityKind, LinkKind, MAX_CLIPBOARD_BYTES, OsKind, PeerEndpoint, TransferDirection,
    TransferProgress, format_bytes, is_tailscale_ip, sanitize_rel_path, sha256_hex, unix_now_ms,
};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

const DISCARD_TIMEOUT: Duration = Duration::from_secs(5);
const DIGEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Remove the `.part` files a transfer staged but never moved into place.
async fn discard_staged(files: &[StagedFile]) {
    for file in files {
        let _ = tokio::fs::remove_file(&file.part_path).await;
    }
}

/// Remove files already moved into their final destination when a later file in the same
/// transfer fails to commit or the transfer is cancelled. Never for a backup, where a saved path
/// can be a copy the user already had.
async fn rollback_saved(paths: &[PathBuf]) {
    for path in paths {
        let _ = tokio::fs::remove_file(path).await;
    }
}

/// Build a `FileComplete` confirmation envelope that fits within `MAX_TRUSTED_ENVELOPE_BYTES`,
/// omitting `saved_paths` if listing every path would overflow the envelope limit.
pub(super) fn build_file_complete_envelope(transfer_id: String, saved: &[PathBuf]) -> Envelope {
    let saved_paths: Vec<String> = saved
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let complete = Envelope::FileComplete {
        transfer_id: transfer_id.clone(),
        ok: true,
        saved_paths,
        reason: None,
    };
    let fits = serde_json::to_vec(&complete)
        .is_ok_and(|bytes| bytes.len() <= crate::MAX_TRUSTED_ENVELOPE_BYTES);
    if fits {
        complete
    } else {
        Envelope::FileComplete {
            transfer_id,
            ok: true,
            saved_paths: Vec::new(),
            reason: None,
        }
    }
}

/// Move one verified `.part` file into place and, for a backup, drop it again if an identical
/// copy is already kept.
async fn commit_one(file: &StagedFile, dest_dir: &Path, backup: bool) -> Result<PathBuf, String> {
    let path = commit_staged_file(file, dest_dir).await?;
    if !backup {
        return Ok(path);
    }
    let meta = FileMeta {
        rel_path: file.rel_path.clone(),
        size: file.size,
        sha256: file.sha256.clone(),
    };
    keep_one_copy(dest_dir, &meta, path).await
}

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

/// Why a request was turned down, as told to the peer that asked.
fn refusal_reason(outcome: &ApprovalOutcome, declined: &'static str) -> Option<&'static str> {
    match outcome {
        ApprovalOutcome::Approved(_) => None,
        ApprovalOutcome::Declined => Some(declined),
        ApprovalOutcome::Refused => Some("too many requests are already waiting for approval"),
    }
}

async fn pair_response(state: &SharedState, accepted: bool, reason: Option<&str>) -> Envelope {
    let name = state.config.read().await.device_name.clone();
    let ts = state.tailscale_self.read().await.clone();
    Envelope::PairResponse {
        accepted,
        name,
        os: OsKind::detect(),
        port: state.advertised_port,
        lan_ip: state.advertised_lan_ip(),
        tailscale_ip: ts.as_ref().and_then(|t| t.ip.clone()),
        magic_dns: ts.and_then(|t| t.magic_dns),
        reason: reason.map(ToString::to_string),
    }
}

struct Connection {
    state: Arc<SharedState>,
    tls: TlsStream<TcpStream>,
    remote_addr: SocketAddr,
    peer_fp: String,
    trusted: Option<TrustedPeer>,
}

async fn handle_connection(
    state: Arc<SharedState>,
    mut tls: TlsStream<TcpStream>,
    remote_addr: SocketAddr,
) -> Result<(), String> {
    let peer_fp = {
        let (_, conn) = tls.get_ref();
        peer_cert_fingerprint(conn.peer_certificates())?
    };

    state.reload_peers().await;
    let trusted = state.peers.read().await.find_by_fp(&peer_fp).cloned();
    let limit = if trusted.is_some() {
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

    let mut conn = Connection {
        state,
        tls,
        remote_addr,
        peer_fp,
        trusted,
    };
    match msg {
        Envelope::Ping => write_envelope(&mut conn.tls, &Envelope::Pong).await,
        Envelope::ShowWindow => conn.on_show_window().await,
        Envelope::Hello { .. } => conn.on_hello(msg).await,
        Envelope::PairRequest { .. } => conn.on_pair_request(msg).await,
        Envelope::FileOffer {
            transfer_id,
            files,
            total_bytes,
            backup,
            batch,
            streamed_hashes,
        } => {
            let batch = batch.filter(|b| backup && (1..=b.total).contains(&b.number));
            conn.on_file_offer(
                transfer_id,
                files,
                total_bytes,
                backup,
                batch,
                streamed_hashes,
            )
            .await
        }
        Envelope::ClipboardPush { kind, size, sha256 } => {
            conn.on_clipboard_push(kind, size, sha256).await
        }
        Envelope::OpenUrl { url } => conn.on_open_url(url).await,
        Envelope::NotePush { text } => conn.on_note_push(text).await,
        Envelope::Ack { .. }
        | Envelope::Pong
        | Envelope::PairNonce { .. }
        | Envelope::PairResponse { .. }
        | Envelope::FileAccept { .. }
        | Envelope::FileComplete { .. }
        | Envelope::FileDigests { .. } => Ok(()),
    }
}

impl Connection {
    async fn send_ack(&mut self, ok: bool, reason: Option<String>) -> Result<(), String> {
        write_envelope(&mut self.tls, &Envelope::Ack { ok, reason }).await
    }

    async fn trusted_or_refuse(&mut self) -> Option<TrustedPeer> {
        if self.trusted.is_none() {
            let reason = Some("untrusted peer".to_string());
            let _ = self.send_ack(false, reason).await;
        }
        self.trusted.clone()
    }

    /// Wait for the user to approve or decline `req` while watching the TLS stream so that if
    /// the peer cancels or disconnects, the prompt is dismissed immediately instead of blocking
    /// new requests from that device.
    async fn await_approval(
        &mut self,
        req: PendingRequest,
        disconnect_err: &str,
    ) -> Result<ApprovalOutcome, String> {
        let id = req.id;
        let asked = self.state.request_user_approval(req);
        tokio::pin!(asked);
        tokio::select! {
            biased;
            answer = &mut asked => Ok(answer),
            _ = self.tls.read_u8() => {
                self.state.pending.lock().await.remove(&id);
                asked.await;
                Err(disconnect_err.to_string())
            }
        }
    }

    async fn on_show_window(&mut self) -> Result<(), String> {
        let allowed = self.peer_fp == self.state.identity.fingerprint
            && self.state.has_window.load(Ordering::Relaxed);
        if allowed {
            self.state.emit(NodeEvent::ShowWindow);
        }
        let reason = (!allowed).then(|| "no window to show".to_string());
        self.send_ack(allowed, reason).await
    }

    async fn on_hello(&mut self, msg: Envelope) -> Result<(), String> {
        let Envelope::Hello {
            device_id,
            name,
            os,
            port,
            lan_ip,
            tailscale_ip,
            magic_dns,
            ..
        } = msg
        else {
            return Ok(());
        };
        let reply = self.state.our_hello().await;
        write_envelope(&mut self.tls, &reply).await?;
        let host = self.remote_addr.ip().to_string();
        let kind = if tailscale_ip.as_deref() == Some(host.as_str())
            || is_tailscale_ip(self.remote_addr.ip())
        {
            LinkKind::Tailscale
        } else {
            LinkKind::Lan
        };
        self.state
            .record_live_peer(
                device_id,
                name.clone(),
                os,
                self.peer_fp.clone(),
                PeerEndpoint { host, port, kind },
            )
            .await;
        if let Some(mut tp) = self.trusted.clone() {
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
            changed |= tp.remember_address(self.remote_addr.ip());
            if tp.name != name || tp.port != port {
                tp.name = name;
                tp.port = port;
                changed = true;
            }
            if changed {
                let _ = self
                    .state
                    .update_peers(|store| {
                        if store.find_by_fp(&tp.fingerprint).is_some() {
                            store.upsert(tp);
                        }
                    })
                    .await;
            }
        }
        Ok(())
    }

    async fn on_pair_request(&mut self, msg: Envelope) -> Result<(), String> {
        let Envelope::PairRequest {
            name,
            os,
            port,
            lan_ip,
            tailscale_ip,
            magic_dns,
            commitment,
        } = msg
        else {
            return Ok(());
        };
        let Some(commitment) = commitment else {
            let reason = Some("update Dropline on this device to pair");
            let reply = pair_response(&self.state, false, reason).await;
            return write_envelope(&mut self.tls, &reply).await;
        };
        let our_fp = &self.state.identity.fingerprint;
        let nonce = random_nonce()?;
        write_envelope(
            &mut self.tls,
            &Envelope::PairNonce {
                nonce: nonce.clone(),
            },
        )
        .await?;
        let reveal = tokio::time::timeout(Duration::from_secs(15), read_envelope(&mut self.tls))
            .await
            .map_err(|_| "pairing nonce timed out".to_string())??;
        let Envelope::PairNonce { nonce: peer_nonce } = reveal else {
            return Err("unexpected pairing message".to_string());
        };
        if pair_commitment(&self.peer_fp, our_fp, &peer_nonce) != commitment {
            return Err("pairing commitment mismatch".to_string());
        }
        let code = sas_code(&self.peer_fp, our_fp, &peer_nonce, &nonce);
        let id = self.state.next_uid();
        let approval = self
            .await_approval(
                PendingRequest {
                    id,
                    peer_name: name.clone(),
                    peer_os: os,
                    peer_fp: self.peer_fp.clone(),
                    sas_code: code.clone(),
                    kind: PendingKind::Pair,
                },
                "the other device stopped pairing",
            )
            .await?;
        let mut accepted = approval.is_approved();
        let mut save_error: Option<String> = None;
        let cfg = self.state.config.read().await.clone();
        if accepted {
            let tailscale_ip = tailscale_ip.or_else(|| {
                is_tailscale_ip(self.remote_addr.ip()).then(|| self.remote_addr.ip().to_string())
            });
            let mut peer = TrustedPeer {
                device_id: self.peer_fp[..16].to_string(),
                name: name.clone(),
                os,
                fingerprint: self.peer_fp.clone(),
                lan_ip,
                direct_ip: None,
                tailscale_ip,
                magic_dns,
                port,
                paired_at_ms: unix_now_ms(),
            };
            peer.remember_address(self.remote_addr.ip());
            let mut stale = Vec::new();
            match self
                .state
                .update_peers(|store| stale = store.upsert_paired(peer))
                .await
            {
                Ok(()) => {
                    if !stale.is_empty() {
                        let mut live = self.state.discovered.write().await;
                        for fp in &stale {
                            live.remove(&fp.to_ascii_lowercase());
                        }
                    }
                    self.state.emit_activity(
                        &name,
                        ActivityKind::Paired,
                        "Paired".to_string(),
                        format!("SAS {code}"),
                        Vec::new(),
                    );
                    if cfg.notifications {
                        send_notification("Dropline", &format!("Paired with {name}"));
                    }
                    self.state
                        .emit(NodeEvent::PeersUpdated(self.state.merged_peers().await));
                }
                Err(err) => {
                    accepted = false;
                    save_error = Some(format!("could not save pairing: {err}"));
                }
            }
        }
        let reason = save_error
            .as_deref()
            .or_else(|| refusal_reason(&approval, "pairing declined"));
        let reply = pair_response(&self.state, accepted, reason).await;
        write_envelope(&mut self.tls, &reply).await?;
        Ok(())
    }

    fn auto_accepts(&self, cfg: &Config) -> bool {
        self.trusted.is_some() && cfg.auto_accept_paired
    }

    fn backup_refusal(&self, cfg: &Config) -> Option<&'static str> {
        if !self.auto_accepts(cfg) {
            return Some(
                "turn on \"Auto-accept files from paired devices\" in Dropline on the computer",
            );
        }
        let missing = cfg.photo_dir.as_ref().is_some_and(|dir| !dir.is_dir());
        missing.then_some("the photo backup folder is missing on the computer")
    }

    async fn on_file_offer(
        &mut self,
        transfer_id: String,
        mut files: Vec<FileMeta>,
        total_bytes: u64,
        backup: bool,
        batch: Option<Batch>,
        streamed_hashes: bool,
    ) -> Result<(), String> {
        let cfg = self.state.config.read().await.clone();
        let peer_name = match &self.trusted {
            Some(peer) => peer.name.clone(),
            None => self.remote_addr.ip().to_string(),
        };
        if let Some(bad) = files
            .iter()
            .find(|file| sanitize_rel_path(&file.rel_path).is_none())
        {
            let answer = Envelope::FileAccept {
                transfer_id,
                accepted: false,
                reason: Some(format!("rejected unsafe path: {}", bad.rel_path)),
                streamed_hashes: false,
            };
            write_envelope(&mut self.tls, &answer).await?;
            return Ok(());
        }
        let mut custom_dir: Option<PathBuf> = None;
        let refusal = if backup {
            self.backup_refusal(&cfg)
        } else if self.auto_accepts(&cfg) {
            None
        } else {
            let approval = self
                .await_approval(
                    PendingRequest {
                        id: self.state.next_uid(),
                        peer_name: peer_name.clone(),
                        peer_os: self.trusted.as_ref().map(|p| p.os).unwrap_or_default(),
                        peer_fp: self.peer_fp.clone(),
                        sas_code: String::new(),
                        kind: PendingKind::FileOffer {
                            transfer_id: transfer_id.clone(),
                            files: files.clone(),
                            total_bytes,
                        },
                    },
                    "the sender cancelled the transfer",
                )
                .await?;
            if let ApprovalOutcome::Approved(dir) = &approval {
                custom_dir = dir.clone();
            }
            refusal_reason(&approval, "declined")
        };
        let answer = Envelope::FileAccept {
            transfer_id: transfer_id.clone(),
            accepted: refusal.is_none(),
            reason: refusal.map(ToString::to_string),
            streamed_hashes: refusal.is_none() && streamed_hashes,
        };
        write_envelope(&mut self.tls, &answer).await?;
        if refusal.is_some() {
            return Ok(());
        }

        let photo_dir = cfg.photo_dir.as_ref().filter(|_| backup);
        if photo_dir.is_some() {
            for file in &mut files {
                if let Some(rest) = file.rel_path.strip_prefix("Photos/") {
                    file.rel_path = rest.to_string();
                }
            }
        }
        let dest_dir: &Path = custom_dir
            .as_deref()
            .or(photo_dir.map(PathBuf::as_path))
            .unwrap_or(&cfg.download_dir);
        let progress = TransferProgress {
            transfer_id: transfer_id.clone(),
            peer_name: peer_name.clone(),
            direction: TransferDirection::Receive,
            current_file: String::new(),
            files_done: batch.map_or(0, |b| b.number - 1),
            files_total: batch.map_or(files.len(), |b| b.total),
            bytes_done: 0,
            bytes_total: total_bytes,
            file_bytes_done: 0,
            file_bytes_total: 0,
            finished: false,
            error: None,
            saved: Vec::new(),
            backup,
        };
        let mut cancel_rx = self.state.register_transfer(&transfer_id).await;
        let mut stop_rx = self.state.shutdown_tx.subscribe();
        let part_id = format!("{}-{}", std::process::id(), self.state.next_uid());
        let received = match tokio::fs::create_dir_all(dest_dir)
            .await
            .map_err(|e| format!("create download dir: {e}"))
        {
            Err(err) => {
                self.emit_receive_failure(&files, &progress, &err);
                Err(err)
            }
            Ok(()) => {
                let part_lock = TransferPartLock::acquire(dest_dir, &part_id).await;
                let res = if streamed_hashes {
                    self.receive_files_streamed(
                        &files,
                        dest_dir,
                        backup,
                        &transfer_id,
                        &part_id,
                        &progress,
                        &mut cancel_rx,
                        &mut stop_rx,
                    )
                    .await
                } else {
                    let fut = self.receive_files(&files, dest_dir, backup, &part_id, &progress);
                    let res = tokio::select! {
                        biased;
                        () = super::wait_cancelled(&mut cancel_rx) => None,
                        () = super::wait_cancelled(&mut stop_rx) => None,
                        r = fut => Some(r),
                    };
                    match res {
                        Some(r) => r,
                        None => {
                            remove_parts_for_transfer(dest_dir, &part_id).await;
                            self.emit_receive_failure(&files, &progress, "Transfer cancelled");
                            Err("Transfer cancelled".to_string())
                        }
                    }
                };
                drop(part_lock);
                res
            }
        };
        self.state.unregister_transfer(&transfer_id).await;
        let saved = match received {
            Ok(saved) => saved,
            Err(reason) => {
                let failed = Envelope::FileComplete {
                    transfer_id,
                    ok: false,
                    saved_paths: Vec::new(),
                    reason: Some(reason),
                };
                write_envelope(&mut self.tls, &failed).await?;
                let mut sink = tokio::io::sink();
                let rest = tokio::io::copy(&mut self.tls, &mut sink);
                let _ = tokio::time::timeout(DISCARD_TIMEOUT, rest).await;
                return Ok(());
            }
        };

        let complete = build_file_complete_envelope(transfer_id, &saved);
        let _ = write_envelope(&mut self.tls, &complete).await;

        self.state
            .emit(NodeEvent::TransferUpdated(TransferProgress {
                files_done: progress.files_done + files.len(),
                bytes_done: files.iter().map(|f| f.size).sum(),
                finished: true,
                saved: if backup { Vec::new() } else { saved.clone() },
                ..progress
            }));

        if backup {
            return Ok(());
        }
        let summary = match files.as_slice() {
            [file] => file.rel_path.clone(),
            _ => format!("{} files", files.len()),
        };
        self.state.emit_activity(
            &peer_name,
            ActivityKind::FileReceived,
            summary.clone(),
            format_bytes(total_bytes),
            saved.clone(),
        );
        if cfg.notifications {
            tokio::spawn(async move {
                send_file_notification(&format!("From {peer_name}"), &summary, &saved).await;
            });
        }
        Ok(())
    }

    async fn receive_files(
        &mut self,
        files: &[FileMeta],
        dest_dir: &Path,
        backup: bool,
        part_id: &str,
        progress: &TransferProgress,
    ) -> Result<Vec<PathBuf>, String> {
        remove_abandoned_parts(dest_dir).await;
        let mut saved = Vec::with_capacity(files.len());
        let mut bytes_done = 0u64;
        let mut last_emit = std::time::Instant::now();
        for (idx, meta) in files.iter().enumerate() {
            let state = &self.state;
            let mut received = bytes_done;
            let result = recv_file_stream(&mut self.tls, dest_dir, part_id, idx, meta, |chunk| {
                received += chunk;
                if last_emit.elapsed() >= Duration::from_millis(80)
                    || received == progress.bytes_total
                {
                    state.emit(NodeEvent::TransferUpdated(TransferProgress {
                        current_file: meta.rel_path.clone(),
                        files_done: progress.files_done + idx,
                        bytes_done: received,
                        file_bytes_done: received - bytes_done,
                        file_bytes_total: meta.size,
                        ..progress.clone()
                    }));
                    last_emit = std::time::Instant::now();
                }
            })
            .await;
            let result = match result {
                Ok(path) if backup => keep_one_copy(dest_dir, meta, path).await,
                other => other,
            };
            match result {
                Ok(path) => saved.push(path),
                Err(err) => {
                    state.emit(NodeEvent::TransferUpdated(TransferProgress {
                        current_file: meta.rel_path.clone(),
                        files_done: progress.files_done + idx,
                        bytes_done,
                        finished: true,
                        error: Some(err.clone()),
                        ..progress.clone()
                    }));
                    return Err(err);
                }
            }
            bytes_done += meta.size;
        }
        Ok(saved)
    }

    /// Receive a transfer whose sender only reveals the digests once every byte arrived. Each
    /// file is staged in a `.part` file, so a missing, cancelled, or tampered transfer leaves
    /// nothing behind.
    #[allow(clippy::too_many_arguments)]
    async fn receive_files_streamed(
        &mut self,
        files: &[FileMeta],
        dest_dir: &Path,
        backup: bool,
        transfer_id: &str,
        part_id: &str,
        progress: &TransferProgress,
        cancel_rx: &mut watch::Receiver<bool>,
        stop_rx: &mut watch::Receiver<bool>,
    ) -> Result<Vec<PathBuf>, String> {
        let staged_res = {
            let fut = async {
                let staged = self.stage_files(files, dest_dir, part_id, progress).await?;
                if let Err(err) = self.verify_streamed_digests(transfer_id, &staged).await {
                    discard_staged(&staged).await;
                    return Err(err);
                }
                Ok(staged)
            };
            tokio::select! {
                biased;
                () = super::wait_cancelled(cancel_rx) => None,
                () = super::wait_cancelled(stop_rx) => None,
                r = fut => Some(r),
            }
        };
        let staged = match staged_res {
            Some(Ok(staged)) => staged,
            Some(Err(err)) => {
                self.emit_receive_failure(files, progress, &err);
                return Err(err);
            }
            None => {
                remove_parts_for_transfer(dest_dir, part_id).await;
                self.emit_receive_failure(files, progress, "Transfer cancelled");
                return Err("Transfer cancelled".to_string());
            }
        };
        let mut saved = Vec::with_capacity(staged.len());
        for (idx, file) in staged.iter().enumerate() {
            if *cancel_rx.borrow() || *stop_rx.borrow() {
                if !backup {
                    rollback_saved(&saved).await;
                }
                discard_staged(&staged[idx..]).await;
                self.emit_receive_failure(files, progress, "Transfer cancelled");
                return Err("Transfer cancelled".to_string());
            }
            match commit_one(file, dest_dir, backup).await {
                Ok(path) => saved.push(path),
                Err(err) => {
                    if !backup {
                        rollback_saved(&saved).await;
                    }
                    discard_staged(&staged[idx..]).await;
                    self.emit_receive_failure(files, progress, &err);
                    return Err(err);
                }
            }
        }
        Ok(saved)
    }

    /// Stream every file into a `.part` file without renaming anything into place yet. On any
    /// failure every `.part` file of the batch is removed.
    async fn stage_files(
        &mut self,
        files: &[FileMeta],
        dest_dir: &Path,
        part_id: &str,
        progress: &TransferProgress,
    ) -> Result<Vec<StagedFile>, String> {
        remove_abandoned_parts(dest_dir).await;
        let mut staged = Vec::with_capacity(files.len());
        let mut bytes_done = 0u64;
        let mut last_emit = std::time::Instant::now();
        for (idx, meta) in files.iter().enumerate() {
            let state = &self.state;
            let mut received = bytes_done;
            let result =
                recv_file_stream_staged(&mut self.tls, dest_dir, part_id, idx, meta, |chunk| {
                    received += chunk;
                    if last_emit.elapsed() >= Duration::from_millis(80)
                        || received == progress.bytes_total
                    {
                        state.emit(NodeEvent::TransferUpdated(TransferProgress {
                            current_file: meta.rel_path.clone(),
                            files_done: progress.files_done + idx,
                            bytes_done: received,
                            file_bytes_done: received - bytes_done,
                            file_bytes_total: meta.size,
                            ..progress.clone()
                        }));
                        last_emit = std::time::Instant::now();
                    }
                })
                .await;
            match result {
                Ok(file) => staged.push(file),
                Err(err) => {
                    discard_staged(&staged).await;
                    return Err(err);
                }
            }
            bytes_done += meta.size;
        }
        Ok(staged)
    }

    /// Read the `FileDigests` envelope that follows the file bytes and compare it with the
    /// digests computed while receiving.
    async fn verify_streamed_digests(
        &mut self,
        transfer_id: &str,
        staged: &[StagedFile],
    ) -> Result<(), String> {
        let next = tokio::time::timeout(
            DIGEST_TIMEOUT,
            read_envelope_up_to(&mut self.tls, crate::MAX_TRUSTED_ENVELOPE_BYTES),
        )
        .await
        .map_err(|_| "timed out waiting for the file digests".to_string())??;
        let Envelope::FileDigests {
            transfer_id: confirmed_for,
            hashes,
        } = next
        else {
            return Err("the sender did not confirm the file contents".to_string());
        };
        if confirmed_for != transfer_id {
            return Err("the sender confirmed a different transfer".to_string());
        }
        if hashes.len() != staged.len() {
            return Err(format!(
                "the sender confirmed {} of {} files",
                hashes.len(),
                staged.len()
            ));
        }
        for (file, expected) in staged.iter().zip(&hashes) {
            if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("invalid SHA-256 for {}", file.rel_path));
            }
            if !file.sha256.eq_ignore_ascii_case(expected) {
                return Err(format!(
                    "SHA-256 mismatch for {}: expected {expected}, got {}",
                    file.rel_path, file.sha256
                ));
            }
        }
        Ok(())
    }

    fn emit_receive_failure(&self, files: &[FileMeta], progress: &TransferProgress, err: &str) {
        self.state
            .emit(NodeEvent::TransferUpdated(TransferProgress {
                current_file: files.last().map(|f| f.rel_path.clone()).unwrap_or_default(),
                finished: true,
                error: Some(err.to_string()),
                ..progress.clone()
            }));
    }

    async fn on_clipboard_push(
        &mut self,
        kind: ClipboardKind,
        size: u64,
        sha256: String,
    ) -> Result<(), String> {
        let arrived = std::time::Instant::now();
        let Some(peer) = self.trusted_or_refuse().await else {
            return Ok(());
        };
        if size as usize > MAX_CLIPBOARD_BYTES {
            let _ = self
                .send_ack(false, Some("clipboard payload too large".to_string()))
                .await;
            return Ok(());
        }
        let mut buf = vec![0u8; size as usize];
        tokio::time::timeout(super::CLIPBOARD_TIMEOUT, self.tls.read_exact(&mut buf))
            .await
            .map_err(|_| "clipboard read timed out".to_string())?
            .map_err(|e| format!("read clipboard bytes: {e}"))?;
        // Refusing before the payload is read resets the connection, and the reason is lost.
        if !self.state.config.read().await.sync_clipboard {
            let _ = self
                .send_ack(
                    false,
                    Some("clipboard sync is turned off on this device".to_string()),
                )
                .await;
            return Ok(());
        }
        let got_sha = sha256_hex(&buf);
        if !got_sha.eq_ignore_ascii_case(&sha256) {
            let _ = self
                .send_ack(false, Some("SHA-256 mismatch".to_string()))
                .await;
            return Ok(());
        }
        let accept = self
            .state
            .clipboard_guard
            .lock()
            .await
            .should_accept_remote(arrived);
        if !accept {
            self.send_ack(true, None).await?;
            return Ok(());
        }
        let payload = match kind {
            ClipboardKind::Text => {
                ClipboardPayload::Text(String::from_utf8_lossy(&buf).into_owned())
            }
            ClipboardKind::ImagePng => ClipboardPayload::ImagePng(buf),
        };
        let preview = payload.preview();
        let text = match &payload {
            ClipboardPayload::Text(s) => Some(cap_activity_text(s)),
            ClipboardPayload::ImagePng(_) => None,
        };
        self.state
            .clipboard_guard
            .lock()
            .await
            .record_remote_write(got_sha);
        match write_clipboard_async(payload).await {
            Ok(()) => {
                self.state.clipboard_guard.lock().await.received_image =
                    kind == ClipboardKind::ImagePng;
                self.state.emit_activity_with_text(
                    &peer.name,
                    ActivityKind::ClipboardReceived,
                    preview,
                    "synced".to_string(),
                    Vec::new(),
                    text.as_deref(),
                );
                self.send_ack(true, None).await?;
            }
            Err(err) => {
                self.send_ack(false, Some(err)).await?;
            }
        }
        Ok(())
    }

    async fn on_open_url(&mut self, url: String) -> Result<(), String> {
        let Some(peer) = self.trusted_or_refuse().await else {
            return Ok(());
        };
        match validate_open_url(&url) {
            Ok(clean) => {
                if let Err(err) = open_url_safely(&clean) {
                    self.send_ack(false, Some(err)).await?;
                    return Ok(());
                }
                let cfg = self.state.config.read().await.clone();
                self.state.emit_activity_with_text(
                    &peer.name,
                    ActivityKind::UrlReceived,
                    clean.clone(),
                    "opened".to_string(),
                    Vec::new(),
                    Some(clean.as_str()),
                );
                if cfg.notifications {
                    send_notification(&format!("Link from {}", peer.name), &clean);
                }
                self.send_ack(true, None).await?;
            }
            Err(err) => {
                self.send_ack(false, Some(err)).await?;
            }
        }
        Ok(())
    }

    async fn on_note_push(&mut self, text: String) -> Result<(), String> {
        let Some(peer) = self.trusted_or_refuse().await else {
            return Ok(());
        };
        let clean = text.trim().to_string();
        let cfg = self.state.config.read().await.clone();
        self.state.emit_activity(
            &peer.name,
            ActivityKind::NoteReceived,
            clean.clone(),
            "note".to_string(),
            Vec::new(),
        );
        if cfg.notifications {
            send_notification(&format!("Note from {}", peer.name), &clean);
        }
        self.send_ack(true, None).await?;
        Ok(())
    }
}
