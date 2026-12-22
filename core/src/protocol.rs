use crate::{
    CHUNK_SIZE, MAX_ENVELOPE_BYTES, MAX_TRUSTED_ENVELOPE_BYTES, OsKind, bytes_to_hex,
    sanitize_rel_path, unique_dest_path,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardKind {
    Text,
    ImagePng,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMeta {
    pub rel_path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Envelope {
    Hello {
        version: u32,
        device_id: String,
        name: String,
        os: OsKind,
        port: u16,
        lan_ip: Option<String>,
        tailscale_ip: Option<String>,
        magic_dns: Option<String>,
    },
    PairRequest {
        name: String,
        os: OsKind,
        port: u16,
        lan_ip: Option<String>,
        tailscale_ip: Option<String>,
        magic_dns: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commitment: Option<String>,
    },
    PairNonce {
        nonce: String,
    },
    PairResponse {
        accepted: bool,
        name: String,
        os: OsKind,
        port: u16,
        lan_ip: Option<String>,
        tailscale_ip: Option<String>,
        magic_dns: Option<String>,
        reason: Option<String>,
    },
    FileOffer {
        transfer_id: String,
        files: Vec<FileMeta>,
        total_bytes: u64,
    },
    FileAccept {
        transfer_id: String,
        accepted: bool,
        reason: Option<String>,
    },
    FileComplete {
        transfer_id: String,
        ok: bool,
        saved_paths: Vec<String>,
        reason: Option<String>,
    },
    ClipboardPush {
        kind: ClipboardKind,
        size: u64,
        sha256: String,
    },
    OpenUrl {
        url: String,
    },
    NotePush {
        text: String,
    },
    Ack {
        ok: bool,
        reason: Option<String>,
    },
    Ping,
    Pong,
}

pub async fn write_envelope<W: AsyncWrite + Unpin>(
    writer: &mut W,
    env: &Envelope,
) -> Result<(), String> {
    let payload = serde_json::to_vec(env).map_err(|e| format!("encode envelope: {e}"))?;
    if payload.len() > MAX_TRUSTED_ENVELOPE_BYTES {
        return Err(format!(
            "envelope exceeds max size ({} > {})",
            payload.len(),
            MAX_TRUSTED_ENVELOPE_BYTES
        ));
    }
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(&payload);
    writer
        .write_all(&frame)
        .await
        .map_err(|e| format!("write envelope: {e}"))?;
    writer
        .flush()
        .await
        .map_err(|e| format!("flush envelope: {e}"))?;
    Ok(())
}

pub async fn read_envelope<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Envelope, String> {
    read_envelope_up_to(reader, MAX_ENVELOPE_BYTES).await
}

pub async fn read_envelope_up_to<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Envelope, String> {
    let mut len_buf = [0u8; 4];
    reader
        .read_exact(&mut len_buf)
        .await
        .map_err(|e| format!("read envelope len: {e}"))?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > max_bytes {
        return Err(format!("invalid envelope length: {len}"));
    }
    let mut buf = vec![0u8; len];
    reader
        .read_exact(&mut buf)
        .await
        .map_err(|e| format!("read envelope body: {e}"))?;
    serde_json::from_slice(&buf).map_err(|e| format!("decode envelope: {e}"))
}

pub async fn hash_file(path: &Path) -> Result<(u64, String), String> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .await
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, bytes_to_hex(&hasher.finalize())))
}

pub async fn send_file_stream<W, F>(
    writer: &mut W,
    path: &Path,
    expected_size: u64,
    mut on_chunk: F,
) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
    F: FnMut(u64),
{
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut sent = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .await
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        tokio::time::timeout(IDLE_TIMEOUT, writer.write_all(&buf[..n]))
            .await
            .map_err(|_| "peer stopped receiving".to_string())?
            .map_err(|e| format!("send chunk: {e}"))?;
        sent += n as u64;
        on_chunk(n as u64);
    }
    writer
        .flush()
        .await
        .map_err(|e| format!("flush file stream: {e}"))?;
    if sent != expected_size {
        return Err(format!(
            "file size changed while sending {}: expected {expected_size}, sent {sent}",
            path.display()
        ));
    }
    Ok(())
}

pub async fn recv_file_stream<R, F>(
    reader: &mut R,
    download_dir: &Path,
    transfer_id: &str,
    index: usize,
    meta: &FileMeta,
    mut on_chunk: F,
) -> Result<PathBuf, String>
where
    R: AsyncRead + Unpin,
    F: FnMut(u64),
{
    let rel = sanitize_rel_path(&meta.rel_path)
        .ok_or_else(|| format!("rejected unsafe path: {}", meta.rel_path))?;

    tokio::fs::create_dir_all(download_dir)
        .await
        .map_err(|e| format!("create download dir: {e}"))?;

    let safe_tid: String = transfer_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(32)
        .collect();
    let part_path = download_dir.join(format!(".dropline-{safe_tid}-{index}.part"));

    let mut file = tokio::fs::File::create(&part_path)
        .await
        .map_err(|e| format!("create temp file: {e}"))?;

    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut remaining = meta.size;

    let stream_res: Result<(), String> = async {
        while remaining > 0 {
            let want = (remaining as usize).min(buf.len());
            let n = tokio::time::timeout(IDLE_TIMEOUT, reader.read(&mut buf[..want]))
                .await
                .map_err(|_| "peer stopped sending".to_string())?
                .map_err(|e| format!("receive chunk: {e}"))?;
            if n == 0 {
                return Err("unexpected EOF while receiving file".to_string());
            }
            file.write_all(&buf[..n])
                .await
                .map_err(|e| format!("write temp file: {e}"))?;
            hasher.update(&buf[..n]);
            remaining -= n as u64;
            on_chunk(n as u64);
        }
        file.flush()
            .await
            .map_err(|e| format!("flush temp file: {e}"))?;
        Ok(())
    }
    .await;

    drop(file);

    if let Err(err) = stream_res {
        let _ = tokio::fs::remove_file(&part_path).await;
        return Err(err);
    }

    let got_sha = bytes_to_hex(&hasher.finalize());
    if !got_sha.eq_ignore_ascii_case(&meta.sha256) {
        let _ = tokio::fs::remove_file(&part_path).await;
        return Err(format!(
            "SHA-256 mismatch for {}: expected {}, got {got_sha}",
            meta.rel_path, meta.sha256
        ));
    }

    let final_path = unique_dest_path(download_dir, &rel);
    if let Some(parent) = final_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("create parent dir: {e}"))?;
    }
    if let Err(err) = tokio::fs::rename(&part_path, &final_path).await {
        let _ = tokio::fs::remove_file(&part_path).await;
        return Err(format!("finalize file {}: {err}", final_path.display()));
    }

    Ok(final_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn large_envelopes_need_the_trusted_limit() {
        let mut wire = Vec::new();
        let text = "x".repeat(MAX_ENVELOPE_BYTES);
        write_envelope(&mut wire, &Envelope::NotePush { text })
            .await
            .unwrap();
        assert!(read_envelope(&mut wire.as_slice()).await.is_err());
        let limit = MAX_TRUSTED_ENVELOPE_BYTES;
        assert!(
            read_envelope_up_to(&mut wire.as_slice(), limit)
                .await
                .is_ok()
        );
    }

    #[test]
    fn clipboard_timestamps_from_older_peers_are_ignored() {
        let json =
            r#"{"type":"clipboard_push","kind":"text","size":1,"sha256":"","copied_at_ms":1}"#;
        assert!(serde_json::from_str::<Envelope>(json).is_ok());
    }
}
