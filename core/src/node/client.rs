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
    Envelope, FileMeta, hash_file, read_envelope, read_envelope_up_to, send_file_stream,
    write_envelope,
};
use crate::{
    ActivityKind, DEFAULT_PORT, LinkKind, MAX_CLIPBOARD_BYTES, OsKind, PeerEndpoint,
    TransferDirection, TransferProgress, format_bytes, unix_now_ms,
};
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

const CONFIRM_TIMEOUT: Duration = Duration::from_secs(65);
const FAILURE_REASON_TIMEOUT: Duration = Duration::from_secs(2);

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
            port: self.inner.advertised_port().await,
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
                .await;
            if !confirmed {
                return Err("pairing cancelled: code not confirmed".to_string());
            }
        }

        let mut trusted = TrustedPeer {
            device_id: peer_fp[..16].to_string(),
            name: name.clone(),
            os,
            fingerprint: peer_fp.clone(),
            lan_ip: lan_ip.or_else(|| {
                endpoints
                    .iter()
                    .find(|e| e.kind == LinkKind::Lan || e.kind == LinkKind::Direct)
                    .map(|e| e.host.clone())
            }),
            direct_ip: None,
            tailscale_ip: tailscale_ip.or_else(|| {
                endpoints
                    .iter()
                    .find(|e| e.kind == LinkKind::Tailscale)
                    .map(|e| e.host.clone())
            }),
            magic_dns,
            port,
            paired_at_ms: unix_now_ms(),
        };
        if let Ok(ip) = peer_ip {
            trusted.remember_address(ip);
        }
        self.inner
            .update_peers(|store| store.upsert(trusted.clone()))
            .await?;

        self.inner.emit_activity(
            &name,
            ActivityKind::Paired,
            format!("Paired via {}", link.label()),
            format!("SAS {code}"),
            None,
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
        let (peer_name, _) = self.resolve_peer_endpoints(peer_fp).await?;
        let transfer_id = format!("{:x}-{}", unix_now_ms(), self.inner.next_uid());
        let files_total = paths.len();
        let res = self
            .send_files_inner(peer_fp, paths, transfer_id.clone(), peer_name.clone())
            .await;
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
                    finished: true,
                    error: Some(err.clone()),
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
        self.inner
            .emit(NodeEvent::TransferUpdated(TransferProgress {
                transfer_id: transfer_id.clone(),
                peer_name: peer_name.clone(),
                direction: TransferDirection::Send,
                current_file: "Preparing…".to_string(),
                files_done: 0,
                files_total: paths.len(),
                bytes_done: 0,
                bytes_total: 0,
                finished: false,
                error: None,
            }));

        let mut entries = Vec::with_capacity(paths.len());
        let mut total_bytes = 0u64;
        for path in &paths {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| format!("invalid file name: {}", path.display()))?
                .to_string();
            let (size, sha) = hash_file(path).await?;
            total_bytes += size;
            entries.push((
                path.clone(),
                FileMeta {
                    rel_path: name,
                    size,
                    sha256: sha,
                },
            ));
        }

        let (_, mut tls, link) = self.connect_verified(peer_fp).await?;
        let offer = Envelope::FileOffer {
            transfer_id: transfer_id.clone(),
            files: entries.iter().map(|(_, m)| m.clone()).collect(),
            total_bytes,
            backup: false,
        };
        let offer_bytes = serde_json::to_vec(&offer).map_or(0, |v| v.len());
        if offer_bytes > crate::MAX_TRUSTED_ENVELOPE_BYTES {
            return Err("too many files for one transfer; send fewer at a time".to_string());
        }
        let reply = async {
            write_envelope(&mut tls, &offer).await?;
            tokio::time::timeout(Duration::from_secs(65), read_envelope(&mut tls))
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
        })?;
        match reply {
            Envelope::FileAccept { accepted: true, .. } => {}
            Envelope::FileAccept {
                accepted: false,
                reason,
                ..
            } => {
                return Err(reason.unwrap_or_else(|| "transfer declined".to_string()));
            }
            _ => return Err("unexpected response to file offer".to_string()),
        }

        let files_total = entries.len();
        let (mut reader, mut writer) = tokio::io::split(tls);
        let sending = async {
            let mut bytes_done = 0u64;
            for (idx, (path, meta)) in entries.iter().enumerate() {
                let progress_state = self.inner.clone();
                let tid = transfer_id.clone();
                let pname = peer_name.clone();
                let fname = meta.rel_path.clone();
                let mut last_emit = std::time::Instant::now();
                let base = bytes_done;
                let mut local_done = 0u64;

                send_file_stream(&mut writer, path, meta.size, |chunk| {
                    local_done += chunk;
                    if last_emit.elapsed() >= Duration::from_millis(80)
                        || base + local_done == total_bytes
                    {
                        progress_state.emit(NodeEvent::TransferUpdated(TransferProgress {
                            transfer_id: tid.clone(),
                            peer_name: pname.clone(),
                            direction: TransferDirection::Send,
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
                .await?;
                bytes_done += meta.size;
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

        self.inner
            .emit(NodeEvent::TransferUpdated(TransferProgress {
                transfer_id,
                peer_name: peer_name.clone(),
                direction: TransferDirection::Send,
                current_file: String::new(),
                files_done: files_total,
                files_total,
                bytes_done: total_bytes,
                bytes_total: total_bytes,
                finished: true,
                error: None,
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
            paths.first().cloned(),
        );
        Ok(saved_paths)
    }

    pub async fn send_clipboard(
        &self,
        peer_fp: &str,
        payload: &ClipboardPayload,
    ) -> Result<LinkKind, String> {
        let bytes = payload.raw_bytes();
        if bytes.len() > MAX_CLIPBOARD_BYTES {
            return Err("clipboard payload exceeds 16 MB".to_string());
        }
        let (peer_name, mut tls, link) = self.connect_verified(peer_fp).await?;
        let env = Envelope::ClipboardPush {
            kind: payload.kind(),
            size: bytes.len() as u64,
            sha256: payload.sha256_hex(),
        };
        write_envelope(&mut tls, &env).await?;
        tls.write_all(bytes)
            .await
            .map_err(|e| format!("send clipboard bytes: {e}"))?;
        tls.flush()
            .await
            .map_err(|e| format!("flush clipboard: {e}"))?;
        Self::expect_ack(&mut tls, "clipboard push").await?;
        self.inner.emit_activity(
            &peer_name,
            ActivityKind::ClipboardSent,
            payload.preview(),
            format!("via {}", link.label()),
            None,
        );
        Ok(link)
    }

    pub async fn send_url(&self, peer_fp: &str, url: &str) -> Result<LinkKind, String> {
        let clean = validate_open_url(url)?;
        let (peer_name, mut tls, link) = self.connect_verified(peer_fp).await?;
        write_envelope(&mut tls, &Envelope::OpenUrl { url: clean.clone() }).await?;
        Self::expect_ack(&mut tls, "URL push").await?;
        self.inner.emit_activity(
            &peer_name,
            ActivityKind::UrlSent,
            clean,
            format!("via {}", link.label()),
            None,
        );
        Ok(link)
    }

    pub async fn send_note(&self, peer_fp: &str, text: &str) -> Result<LinkKind, String> {
        let clean = text.trim().to_string();
        if clean.is_empty() {
            return Err("note is empty".to_string());
        }
        let (peer_name, mut tls, link) = self.connect_verified(peer_fp).await?;
        write_envelope(
            &mut tls,
            &Envelope::NotePush {
                text: clean.clone(),
            },
        )
        .await?;
        Self::expect_ack(&mut tls, "note push").await?;
        self.inner.emit_activity(
            &peer_name,
            ActivityKind::NoteSent,
            clean,
            format!("via {}", link.label()),
            None,
        );
        Ok(link)
    }
}
