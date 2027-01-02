use super::{
    DroplineNode, NodeEvent, PairProgress, PairStage, PendingKind, PendingRequest, SharedState,
    parse_host_port,
};
use crate::clipboard::ClipboardPayload;
use crate::config::TrustedPeer;
use crate::discovery::connect_to_endpoints;
use crate::identity::{PairingInfo, pair_commitment, random_nonce, sas_code};
use crate::notify::validate_open_url;
use crate::protocol::{
    Envelope, FileMeta, hash_file, read_envelope, read_envelope_up_to, send_file_stream_hashing,
    write_envelope,
};
use crate::{
    ActivityKind, DEFAULT_PORT, LinkKind, MAX_CLIPBOARD_BYTES, OsKind, PeerEndpoint,
    TransferDirection, TransferProgress, format_bytes, is_tailscale_ip, sanitize_rel_path,
    unix_now_ms,
};
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;

/// Allow up to 10 minutes for the receiver to finish syncing and committing large transfers on
/// slow storage, matching Android's backup confirmation timeout.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(600);
const FAILURE_REASON_TIMEOUT: Duration = Duration::from_secs(2);
/// Reading the receiver's answer to a file offer may have to wait for a person to answer the
/// prompt, which gets 120 seconds, plus a little slack for the answer to make it back.
const FILE_ACCEPT_TIMEOUT: Duration = Duration::from_secs(125);
/// If scanning a large or slow folder takes longer than this, drop the initial probe connection
/// well before the receiver's 15-second initial-envelope timeout and reconnect after scanning.
const SCAN_CONNECTION_GRACE: Duration = Duration::from_secs(5);

pub(super) fn estimated_file_digests_bytes(transfer_id: &str, file_count: usize) -> usize {
    // {"type":"file_digests","transfer_id":"...","hashes":["<64 hex>",...]}
    64usize
        .saturating_add(transfer_id.len())
        .saturating_add(file_count.saturating_mul(67))
}

pub(super) fn check_offer_envelope_limits(offer: &Envelope) -> Result<usize, String> {
    let offer_bytes = serde_json::to_vec(offer).map_or(0, |v| v.len());
    let digests_bytes = match offer {
        Envelope::FileOffer {
            transfer_id,
            files,
            streamed_hashes: true,
            ..
        } => estimated_file_digests_bytes(transfer_id, files.len()),
        _ => 0,
    };
    if offer_bytes > crate::MAX_TRUSTED_ENVELOPE_BYTES
        || digests_bytes > crate::MAX_TRUSTED_ENVELOPE_BYTES
    {
        return Err("too many files for one transfer; send fewer at a time".to_string());
    }
    Ok(offer_bytes)
}

/// Offer a batch of files and read the receiver's answer.
async fn offer_files(tls: &mut TlsStream<TcpStream>, offer: &Envelope) -> Result<Envelope, String> {
    let offer_bytes = check_offer_envelope_limits(offer)?;
    async {
        write_envelope(tls, offer).await?;
        tokio::time::timeout(FILE_ACCEPT_TIMEOUT, read_envelope(tls))
            .await
            .map_err(|_| "timed out waiting for the peer to accept".to_string())?
    }
    .await
    .map_err(|e| {
        if offer_bytes > crate::MAX_ENVELOPE_BYTES {
            format!("{e} (an older Dropline there can't take this many files; update it)")
        } else {
            e
        }
    })
}

fn validate_send_entries(entries: &[(PathBuf, FileMeta)]) -> Result<(), String> {
    if entries.is_empty() {
        return Err("selected folder is empty".to_string());
    }
    for (_, meta) in entries {
        if sanitize_rel_path(&meta.rel_path).is_none() {
            return Err(format!("rejected unsafe path: {}", meta.rel_path));
        }
    }
    Ok(())
}

/// Fill in the digests of an offered batch, for peers that expect them up front.
async fn hash_entries(entries: &[(PathBuf, FileMeta)]) -> Result<Vec<(PathBuf, FileMeta)>, String> {
    let mut hashed = Vec::with_capacity(entries.len());
    for (path, meta) in entries {
        let (size, sha256) = hash_file(path).await?;
        hashed.push((
            path.clone(),
            FileMeta {
                rel_path: meta.rel_path.clone(),
                size,
                sha256,
            },
        ));
    }
    Ok(hashed)
}

struct PairProgressGuard<'a>(&'a SharedState);

impl Drop for PairProgressGuard<'_> {
    fn drop(&mut self) {
        self.0.emit(NodeEvent::PairProgress(None));
    }
}

impl DroplineNode {
    pub async fn pair_target(&self, target: &str) -> Result<(TrustedPeer, String), String> {
        self.pair_target_named(target, None).await
    }

    pub async fn pair_target_named(
        &self,
        target: &str,
        display_name: Option<&str>,
    ) -> Result<(TrustedPeer, String), String> {
        let _guard = PairProgressGuard(&self.inner);
        let trimmed = target.trim();
        let (endpoints, expected_fp, uri_name) = if trimmed.starts_with("dropline://pair?") {
            let info = PairingInfo::from_uri(trimmed)?;
            let mut eps = Vec::new();
            if let Some(ip) = info.lan_ip {
                eps.push(PeerEndpoint {
                    host: ip,
                    port: info.port,
                    kind: LinkKind::Lan,
                });
            }
            if let Some(ip) = info.tailscale_ip {
                eps.push(PeerEndpoint {
                    host: ip,
                    port: info.port,
                    kind: LinkKind::Tailscale,
                });
            }
            if let Some(dns) = info.magic_dns {
                eps.push(PeerEndpoint {
                    host: dns,
                    port: info.port,
                    kind: LinkKind::Tailscale,
                });
            }
            let name = (!info.name.trim().is_empty()).then_some(info.name);
            (eps, Some(info.fingerprint), name)
        } else {
            let (host, port) = parse_host_port(trimmed, DEFAULT_PORT)?;
            (
                vec![PeerEndpoint {
                    host,
                    port,
                    kind: LinkKind::Direct,
                }],
                None,
                None,
            )
        };

        let label = display_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or(uri_name)
            .unwrap_or_else(|| trimmed.to_string());

        self.inner.emit(NodeEvent::PairProgress(Some(PairProgress {
            target: label.clone(),
            peer_fp: expected_fp.clone(),
            stage: PairStage::Connecting,
            sas_code: None,
        })));

        let (mut tls, link, peer_fp) = connect_to_endpoints(
            &endpoints,
            self.inner.client_cfg.clone(),
            expected_fp.as_deref(),
        )
        .await?;
        let peer_ip = tls.get_ref().0.peer_addr().map(|addr| addr.ip());

        self.inner.reload_peers().await;
        let already_trusted = self.inner.peers.read().await.find_by_fp(&peer_fp).is_some();
        let our_fp = &self.inner.identity.fingerprint;
        let nonce = random_nonce()?;
        let cfg = self.inner.config.read().await.clone();
        let ts = self.inner.tailscale_self.read().await.clone();
        let req = Envelope::PairRequest {
            name: cfg.device_name,
            os: OsKind::detect(),
            port: self.inner.advertised_port,
            lan_ip: self.inner.advertised_lan_ip(),
            tailscale_ip: ts.as_ref().and_then(|t| t.ip.clone()),
            magic_dns: ts.and_then(|t| t.magic_dns),
            commitment: Some(pair_commitment(our_fp, &peer_fp, &nonce)),
        };
        write_envelope(&mut tls, &req).await?;

        const OUTDATED: &str = "no pairing reply; update Dropline on the other device";
        let reply = tokio::time::timeout(Duration::from_secs(10), read_envelope(&mut tls))
            .await
            .map_err(|_| OUTDATED.to_string())??;
        if let Envelope::PairResponse {
            reason: Some(reason),
            ..
        } = reply
        {
            return Err(reason);
        }
        let Envelope::PairNonce { nonce: peer_nonce } = reply else {
            return Err(OUTDATED.to_string());
        };
        let code = sas_code(our_fp, &peer_fp, &nonce, &peer_nonce);
        write_envelope(&mut tls, &Envelope::PairNonce { nonce }).await?;

        self.inner.emit(NodeEvent::PairProgress(Some(PairProgress {
            target: label,
            peer_fp: Some(peer_fp.clone()),
            stage: PairStage::WaitingForApproval,
            sas_code: Some(code.clone()),
        })));

        let resp = tokio::time::timeout(Duration::from_secs(65), read_envelope(&mut tls))
            .await
            .map_err(|_| "pairing timed out waiting for approval".to_string())??;
        let Envelope::PairResponse {
            accepted,
            name,
            os,
            port,
            lan_ip,
            tailscale_ip,
            magic_dns,
            reason,
        } = resp
        else {
            return Err("unexpected response to pair request".to_string());
        };
        if !accepted {
            return Err(reason.unwrap_or_else(|| "pairing declined by peer".to_string()));
        }

        if expected_fp.is_none() && !already_trusted {
            self.inner.emit(NodeEvent::PairProgress(None));
            let confirmed = self
                .inner
                .request_user_approval(PendingRequest {
                    id: self.inner.next_uid(),
                    peer_name: name.clone(),
                    peer_os: os,
                    peer_fp: peer_fp.clone(),
                    sas_code: code.clone(),
                    kind: PendingKind::ConfirmPair,
                })
                .await
                .is_approved();
            if !confirmed {
                return Err("pairing cancelled: code not confirmed".to_string());
            }
        }

        let mut trusted = TrustedPeer {
            device_id: peer_fp[..16].to_string(),
            name: name.clone(),
            os,
            fingerprint: peer_fp.clone(),
            lan_ip,
            direct_ip: None,
            tailscale_ip: tailscale_ip
                .or_else(|| {
                    endpoints
                        .iter()
                        .find(|e| e.kind == LinkKind::Tailscale)
                        .map(|e| e.host.clone())
                })
                .or_else(|| {
                    peer_ip
                        .as_ref()
                        .ok()
                        .filter(|ip| is_tailscale_ip(**ip))
                        .map(ToString::to_string)
                }),
            magic_dns,
            port,
            paired_at_ms: unix_now_ms(),
        };
        if let Ok(ip) = peer_ip {
            trusted.remember_address(ip);
        }
        let mut stale = Vec::new();
        self.inner
            .update_peers(|store| stale = store.upsert_paired(trusted.clone()))
            .await?;
        if !stale.is_empty() {
            let mut live = self.inner.discovered.write().await;
            for fp in &stale {
                live.remove(&fp.to_ascii_lowercase());
            }
        }

        self.inner.emit_activity(
            &name,
            ActivityKind::Paired,
            format!("Paired via {}", link.label()),
            format!("SAS {code}"),
            Vec::new(),
        );
        self.inner
            .emit(NodeEvent::PeersUpdated(self.inner.merged_peers().await));
        Ok((trusted, code))
    }

    pub async fn send_files(
        &self,
        peer_fp: &str,
        paths: Vec<PathBuf>,
    ) -> Result<Vec<String>, String> {
        if paths.is_empty() {
            return Err("no files selected".to_string());
        }
        let peer = self.resolve_peer_endpoints(peer_fp).await;
        let peer_name = peer
            .as_ref()
            .map_or_else(|_| "Unknown device".to_string(), |(name, _)| name.clone());
        let transfer_id = format!("{:x}-{}", unix_now_ms(), self.inner.next_uid());
        let files_total = paths.len();
        let res = if let Err(err) = peer {
            Err(err)
        } else {
            let mut cancel_rx = self.inner.register_transfer(&transfer_id).await;
            let res = tokio::select! {
                biased;
                () = super::wait_cancelled(&mut cancel_rx) => Err("Transfer cancelled".to_string()),
                r = self.send_files_inner(peer_fp, paths, transfer_id.clone(), peer_name.clone()) => r,
            };
            self.inner.unregister_transfer(&transfer_id).await;
            res
        };
        if let Err(err) = &res {
            self.inner
                .emit(NodeEvent::TransferUpdated(TransferProgress {
                    transfer_id,
                    peer_name,
                    direction: TransferDirection::Send,
                    current_file: String::new(),
                    files_done: 0,
                    files_total,
                    bytes_done: 0,
                    bytes_total: 0,
                    file_bytes_done: 0,
                    file_bytes_total: 0,
                    finished: true,
                    error: Some(err.clone()),
                    saved: Vec::new(),
                    backup: false,
                }));
        }
        res
    }

    async fn send_files_inner(
        &self,
        peer_fp: &str,
        paths: Vec<PathBuf>,
        transfer_id: String,
        peer_name: String,
    ) -> Result<Vec<String>, String> {
        let progress = TransferProgress {
            transfer_id: transfer_id.clone(),
            peer_name: peer_name.clone(),
            direction: TransferDirection::Send,
            current_file: "Preparing…".to_string(),
            files_done: 0,
            files_total: paths.len(),
            bytes_done: 0,
            bytes_total: 0,
            file_bytes_done: 0,
            file_bytes_total: 0,
            finished: false,
            error: None,
            saved: Vec::new(),
            backup: false,
        };
        self.inner
            .emit(NodeEvent::TransferUpdated(progress.clone()));

        // Check reachability before touching disk so an unreachable peer fails fast, while
        // dropping the idle socket if scanning takes more than a few seconds so a slow folder
        // walk never hits the receiver's 15-second initial-envelope timeout.
        let (_, tls, link) = self.connect_verified(peer_fp).await?;
        let (mut tls, link, entries, total_bytes) = self
            .scan_entries_with_connection(peer_fp, tls, link, &paths, SCAN_CONNECTION_GRACE)
            .await?;
        validate_send_entries(&entries)?;

        let offer = Envelope::FileOffer {
            transfer_id: transfer_id.clone(),
            files: entries.iter().map(|(_, m)| m.clone()).collect(),
            total_bytes,
            backup: false,
            batch: None,
            streamed_hashes: true,
        };
        let streamed = match offer_files(&mut tls, &offer).await? {
            Envelope::FileAccept {
                accepted: true,
                streamed_hashes,
                ..
            } => streamed_hashes,
            Envelope::FileAccept {
                accepted: false,
                reason,
                ..
            } => return Err(reason.unwrap_or_else(|| "transfer declined".to_string())),
            _ => return Err("unexpected response to file offer".to_string()),
        };

        let files_total = entries.len();
        let progress = TransferProgress {
            files_total,
            bytes_total: total_bytes,
            ..progress
        };
        let (link, saved_paths) = if streamed {
            let saved = self
                .stream_entries(tls, &entries, &transfer_id, total_bytes, &progress, true)
                .await?;
            (link, saved)
        } else {
            // A peer that ignored `streamed_hashes` checks every file against the digests in the
            // offer, so hash the files here and offer them again on a fresh connection.
            drop(tls);
            let hashed = hash_entries(&entries).await?;
            let (_, mut tls, link) = self.connect_verified(peer_fp).await?;
            let offer = Envelope::FileOffer {
                transfer_id: transfer_id.clone(),
                files: hashed.iter().map(|(_, m)| m.clone()).collect(),
                total_bytes,
                backup: false,
                batch: None,
                streamed_hashes: false,
            };
            match offer_files(&mut tls, &offer).await? {
                Envelope::FileAccept { accepted: true, .. } => {}
                Envelope::FileAccept {
                    accepted: false,
                    reason,
                    ..
                } => return Err(reason.unwrap_or_else(|| "transfer declined".to_string())),
                _ => return Err("unexpected response to file offer".to_string()),
            }
            let saved = self
                .stream_entries(tls, &hashed, &transfer_id, total_bytes, &progress, false)
                .await?;
            (link, saved)
        };

        self.inner
            .emit(NodeEvent::TransferUpdated(TransferProgress {
                current_file: String::new(),
                files_done: files_total,
                bytes_done: total_bytes,
                finished: true,
                ..progress
            }));

        let summary = if files_total == 1 {
            entries[0].1.rel_path.clone()
        } else {
            format!("{files_total} files")
        };
        self.inner.emit_activity(
            &peer_name,
            ActivityKind::FileSent,
            summary,
            format!("{} via {}", format_bytes(total_bytes), link.label()),
            paths,
        );
        let saved_paths = if saved_paths.is_empty() && !entries.is_empty() {
            entries.iter().map(|(_, m)| m.rel_path.clone()).collect()
        } else {
            saved_paths
        };
        Ok(saved_paths)
    }

    /// Scan `paths` while reusing `tls` when scanning finishes quickly, or drop `tls` and
    /// reconnect once scanning completes if it exceeds `grace`.
    async fn scan_entries_with_connection(
        &self,
        peer_fp: &str,
        tls: TlsStream<TcpStream>,
        link: LinkKind,
        paths: &[PathBuf],
        grace: Duration,
    ) -> Result<
        (
            TlsStream<TcpStream>,
            LinkKind,
            Vec<(PathBuf, FileMeta)>,
            u64,
        ),
        String,
    > {
        self.scan_future_with_connection(peer_fp, tls, link, collect_send_entries(paths), grace)
            .await
    }

    pub(super) async fn scan_future_with_connection<F>(
        &self,
        peer_fp: &str,
        tls: TlsStream<TcpStream>,
        link: LinkKind,
        scan: F,
        grace: Duration,
    ) -> Result<
        (
            TlsStream<TcpStream>,
            LinkKind,
            Vec<(PathBuf, FileMeta)>,
            u64,
        ),
        String,
    >
    where
        F: std::future::Future<Output = Result<(Vec<(PathBuf, FileMeta)>, u64), String>>,
    {
        tokio::pin!(scan);
        tokio::select! {
            res = &mut scan => {
                let (entries, total_bytes) = res?;
                Ok((tls, link, entries, total_bytes))
            }
            () = tokio::time::sleep(grace) => {
                drop(tls);
                let (entries, total_bytes) = scan.await?;
                validate_send_entries(&entries)?;
                let (_, fresh_tls, fresh_link) = self.connect_verified(peer_fp).await?;
                Ok((fresh_tls, fresh_link, entries, total_bytes))
            }
        }
    }

    /// Stream every file over `tls` while hashing it, and with `digests` send the resulting
    /// `FileDigests` envelope once all bytes are on the wire. Returns the paths the peer saved.
    async fn stream_entries(
        &self,
        tls: TlsStream<TcpStream>,
        entries: &[(PathBuf, FileMeta)],
        transfer_id: &str,
        total_bytes: u64,
        progress: &TransferProgress,
        digests: bool,
    ) -> Result<Vec<String>, String> {
        let (mut reader, mut writer) = tokio::io::split(tls);
        let sending = async {
            let mut bytes_done = 0u64;
            let mut last_emit = std::time::Instant::now();
            let mut hashes = Vec::with_capacity(entries.len());
            for (idx, (path, meta)) in entries.iter().enumerate() {
                let mut sent = bytes_done;
                let digest = send_file_stream_hashing(&mut writer, path, meta.size, |chunk| {
                    sent += chunk;
                    if last_emit.elapsed() >= Duration::from_millis(80) || sent == total_bytes {
                        self.inner
                            .emit(NodeEvent::TransferUpdated(TransferProgress {
                                current_file: meta.rel_path.clone(),
                                files_done: idx,
                                bytes_done: sent,
                                file_bytes_done: sent - bytes_done,
                                file_bytes_total: meta.size,
                                ..progress.clone()
                            }));
                        last_emit = std::time::Instant::now();
                    }
                })
                .await?;
                hashes.push(digest);
                bytes_done += meta.size;
            }
            if digests {
                write_envelope(
                    &mut writer,
                    &Envelope::FileDigests {
                        transfer_id: transfer_id.to_string(),
                        hashes,
                    },
                )
                .await?;
            }
            Ok::<(), String>(())
        };
        let reply = read_envelope_up_to(&mut reader, crate::MAX_TRUSTED_ENVELOPE_BYTES);
        tokio::pin!(reply);
        let complete = tokio::select! {
            early = &mut reply => early?,
            sent = sending => {
                let patience = if sent.is_ok() { CONFIRM_TIMEOUT } else { FAILURE_REASON_TIMEOUT };
                match (tokio::time::timeout(patience, reply).await, sent) {
                    (Ok(Ok(envelope)), _) => envelope,
                    (_, Err(err)) | (Ok(Err(err)), Ok(())) => return Err(err),
                    (Err(_), Ok(())) => {
                        return Err("timed out waiting for transfer confirmation".to_string());
                    }
                }
            }
        };
        let Envelope::FileComplete {
            ok,
            saved_paths,
            reason,
            ..
        } = complete
        else {
            return Err("missing file completion confirmation".to_string());
        };
        if !ok {
            return Err(reason.unwrap_or_else(|| "transfer failed on peer".to_string()));
        }
        Ok(saved_paths)
    }

    pub async fn send_clipboard(
        &self,
        peer_fp: &str,
        payload: &ClipboardPayload,
    ) -> Result<LinkKind, String> {
        self.push_clipboard(peer_fp, payload, true).await
    }

    /// Like [`Self::send_clipboard`], but sends nothing when only Tailscale reaches the device
    /// and `tailscale_ok` is false.
    pub(super) async fn push_clipboard(
        &self,
        peer_fp: &str,
        payload: &ClipboardPayload,
        tailscale_ok: bool,
    ) -> Result<LinkKind, String> {
        let bytes = payload.raw_bytes();
        if bytes.len() > MAX_CLIPBOARD_BYTES {
            return Err("clipboard payload exceeds 16 MB".to_string());
        }
        let (peer_name, mut tls, link) = self.connect_paired(peer_fp).await?;
        if link == LinkKind::Tailscale && !tailscale_ok {
            return Ok(link);
        }
        let env = Envelope::ClipboardPush {
            kind: payload.kind(),
            size: bytes.len() as u64,
            sha256: payload.sha256_hex(),
        };
        write_envelope(&mut tls, &env).await?;
        tokio::time::timeout(super::CLIPBOARD_TIMEOUT, async {
            tls.write_all(bytes)
                .await
                .map_err(|e| format!("send clipboard bytes: {e}"))?;
            tls.flush()
                .await
                .map_err(|e| format!("flush clipboard: {e}"))
        })
        .await
        .map_err(|_| "peer stopped receiving".to_string())??;
        Self::expect_ack(&mut tls, "clipboard push").await?;
        let text = match payload {
            ClipboardPayload::Text(s) => Some(s.as_str()),
            ClipboardPayload::ImagePng(_) => None,
        };
        self.inner.emit_activity_with_text(
            &peer_name,
            ActivityKind::ClipboardSent,
            payload.preview(),
            format!("via {}", link.label()),
            Vec::new(),
            text,
        );
        Ok(link)
    }

    pub async fn send_url(&self, peer_fp: &str, url: &str) -> Result<LinkKind, String> {
        let clean = validate_open_url(url)?;
        let (peer_name, mut tls, link) = self.connect_paired(peer_fp).await?;
        write_envelope(&mut tls, &Envelope::OpenUrl { url: clean.clone() }).await?;
        Self::expect_ack(&mut tls, "URL push").await?;
        self.inner.emit_activity_with_text(
            &peer_name,
            ActivityKind::UrlSent,
            clean.clone(),
            format!("via {}", link.label()),
            Vec::new(),
            Some(clean.as_str()),
        );
        Ok(link)
    }

    pub async fn send_note(&self, peer_fp: &str, text: &str) -> Result<LinkKind, String> {
        let clean = text.trim().to_string();
        if clean.is_empty() {
            return Err("note is empty".to_string());
        }
        let (peer_name, mut tls, link) = self.connect_paired(peer_fp).await?;
        write_envelope(
            &mut tls,
            &Envelope::NotePush {
                text: clean.clone(),
            },
        )
        .await?;
        Self::expect_ack(&mut tls, "note push").await?;
        self.inner.emit_activity_with_text(
            &peer_name,
            ActivityKind::NoteSent,
            clean.clone(),
            format!("via {}", link.label()),
            Vec::new(),
            Some(clean.as_str()),
        );
        Ok(link)
    }
}

async fn collect_send_entries(
    paths: &[PathBuf],
) -> Result<(Vec<(PathBuf, FileMeta)>, u64), String> {
    let owned = paths.to_vec();
    tokio::task::spawn_blocking(move || {
        let mut entries = Vec::new();
        let mut total_bytes = 0u64;
        for path in &owned {
            let root_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| format!("invalid file name: {}", path.display()))?
                .to_string();
            let meta =
                std::fs::metadata(path).map_err(|e| format!("open {}: {e}", path.display()))?;
            if meta.is_dir() {
                let mut stack = vec![(path.clone(), root_name)];
                while let Some((dir, prefix)) = stack.pop() {
                    let read = std::fs::read_dir(&dir)
                        .map_err(|e| format!("read {}: {e}", dir.display()))?;
                    let mut children = read
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|e| format!("read {}: {e}", dir.display()))?;
                    children.sort_by_key(|e| e.file_name());
                    for entry in children {
                        let ft = entry
                            .file_type()
                            .map_err(|e| format!("stat {}: {e}", entry.path().display()))?;
                        if ft.is_symlink() || (!ft.is_dir() && !ft.is_file()) {
                            continue;
                        }
                        let name = entry
                            .file_name()
                            .to_str()
                            .ok_or_else(|| {
                                format!("invalid file name: {}", entry.path().display())
                            })?
                            .to_string();
                        let rel = format!("{prefix}/{name}");
                        let child_path = entry.path();
                        if ft.is_dir() {
                            stack.push((child_path, rel));
                        } else {
                            let size = entry
                                .metadata()
                                .map_err(|e| format!("stat {}: {e}", child_path.display()))?
                                .len();
                            total_bytes += size;
                            entries.push((
                                child_path,
                                FileMeta {
                                    rel_path: rel,
                                    size,
                                    sha256: String::new(),
                                },
                            ));
                        }
                    }
                }
            } else {
                let size = meta.len();
                total_bytes += size;
                entries.push((
                    path.clone(),
                    FileMeta {
                        rel_path: root_name,
                        size,
                        sha256: String::new(),
                    },
                ));
            }
        }
        Ok((entries, total_bytes))
    })
    .await
    .map_err(|e| format!("scan files failed: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::collect_send_entries;
    use crate::protocol::FileMeta;
    use std::path::PathBuf;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dropline-send-entries-{label}-{}-{}",
            std::process::id(),
            crate::unix_now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn named(entries: &[(PathBuf, FileMeta)]) -> Vec<(String, u64)> {
        let mut found: Vec<(String, u64)> = entries
            .iter()
            .map(|(_, meta)| (meta.rel_path.clone(), meta.size))
            .collect();
        found.sort();
        found
    }

    #[tokio::test]
    async fn nested_folders_are_collected_with_forward_slash_paths_and_exact_bytes() {
        let dir = temp_dir("nested");
        let folder = dir.join("Folder");
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        std::fs::create_dir_all(folder.join("sub/deeper")).unwrap();
        std::fs::write(folder.join("top.txt"), b"top").unwrap();
        std::fs::write(folder.join("sub/file.txt"), b"nested").unwrap();
        std::fs::write(folder.join("sub/deeper/deep.bin"), [7u8; 100]).unwrap();

        let (entries, total_bytes) = collect_send_entries(std::slice::from_ref(&folder))
            .await
            .unwrap();

        assert_eq!(
            named(&entries),
            [
                ("Folder/sub/deeper/deep.bin".to_string(), 100),
                ("Folder/sub/file.txt".to_string(), 6),
                ("Folder/top.txt".to_string(), 3),
            ]
        );
        assert_eq!(total_bytes, 109);
        for (path, meta) in &entries {
            assert_eq!(std::fs::metadata(path).unwrap().len(), meta.size);
            assert!(meta.rel_path.starts_with("Folder/"), "{}", meta.rel_path);
            assert!(!meta.rel_path.contains('\\'), "{}", meta.rel_path);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn folders_holding_nothing_but_empty_folders_are_skipped_cleanly() {
        let dir = temp_dir("empty");
        let hollow = dir.join("Hollow");
        std::fs::create_dir_all(hollow.join("deeper")).unwrap();
        std::fs::create_dir_all(hollow.join("deeper/still-empty")).unwrap();

        let (entries, total_bytes) = collect_send_entries(std::slice::from_ref(&hollow))
            .await
            .unwrap();

        assert!(entries.is_empty(), "{entries:?}");
        assert_eq!(total_bytes, 0);

        // An empty folder next to a real file is skipped without hiding the file.
        let mixed = dir.join("Mixed");
        std::fs::create_dir_all(mixed.join("empty")).unwrap();
        std::fs::write(mixed.join("one.txt"), b"12345").unwrap();
        let (entries, total_bytes) = collect_send_entries(std::slice::from_ref(&mixed))
            .await
            .unwrap();

        assert_eq!(named(&entries), [("Mixed/one.txt".to_string(), 5)]);
        assert_eq!(total_bytes, 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn non_utf8_filename_inside_folder_returns_error() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let dir = temp_dir("non-utf8");
        let folder = dir.join("Archive");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("ok.txt"), b"ok").unwrap();
        let bad_name = OsStr::from_bytes(b"legacy-\xff.txt");
        std::fs::write(folder.join(bad_name), b"bytes").unwrap();

        let err = collect_send_entries(std::slice::from_ref(&folder))
            .await
            .unwrap_err();
        assert!(err.contains("invalid file name"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn offer_limit_rejects_batches_whose_digests_exceed_max_envelope() {
        let files: Vec<FileMeta> = (0..65_000)
            .map(|i| FileMeta {
                rel_path: format!("d/{i}.a"),
                size: 1,
                sha256: String::new(),
            })
            .collect();
        let offer = crate::protocol::Envelope::FileOffer {
            transfer_id: "tx-huge".to_string(),
            files,
            total_bytes: 65_000,
            backup: false,
            batch: None,
            streamed_hashes: true,
        };
        let offer_bytes = serde_json::to_vec(&offer).unwrap().len();
        assert!(offer_bytes <= crate::MAX_TRUSTED_ENVELOPE_BYTES);
        assert!(super::check_offer_envelope_limits(&offer).is_err());
    }

    #[test]
    fn confirm_timeout_matches_android_ten_minute_limit() {
        assert_eq!(super::CONFIRM_TIMEOUT, std::time::Duration::from_secs(600));
    }
}
