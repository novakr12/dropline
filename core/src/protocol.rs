use crate::{
    CHUNK_SIZE, MAX_ENVELOPE_BYTES, MAX_TRUSTED_ENVELOPE_BYTES, OsKind, bytes_to_hex,
    dest_candidates, own_folder::is_in_own_folder, sanitize_rel_path, unique_dest_path,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const ABANDONED_AFTER: Duration = Duration::from_secs(60 * 60);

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Batch {
    pub number: usize,
    pub total: usize,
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
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        backup: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        batch: Option<Batch>,
        /// The sender will stream the file contents first and only then reveal the digests, so
        /// every file is read from disk exactly once. Older peers ignore this field.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        streamed_hashes: bool,
    },
    FileAccept {
        transfer_id: String,
        accepted: bool,
        reason: Option<String>,
        /// The receiver agreed to verify the digests that follow the file bytes.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        streamed_hashes: bool,
    },
    /// Sent after the file bytes when `streamed_hashes` was negotiated, in the order of the offer.
    FileDigests {
        transfer_id: String,
        hashes: Vec<String>,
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
    ShowWindow,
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
    on_chunk: F,
) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
    F: FnMut(u64),
{
    send_file_stream_hashing(writer, path, expected_size, on_chunk)
        .await
        .map(|_| ())
}

/// Stream `expected_size` bytes of `path` to `writer` while hashing them, so the file is read
/// from disk only once. Returns the lowercase hex SHA-256 digest of the bytes that were sent.
pub async fn send_file_stream_hashing<W, F>(
    writer: &mut W,
    path: &Path,
    expected_size: u64,
    mut on_chunk: F,
) -> Result<String, String>
where
    W: AsyncWrite + Unpin,
    F: FnMut(u64),
{
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|e| format!("open {}: {e}", path.display()))?
        .take(expected_size);
    let mut hasher = Sha256::new();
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
        hasher.update(&buf[..n]);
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
    Ok(bytes_to_hex(&hasher.finalize()))
}

pub async fn remove_abandoned_parts(download_dir: &Path) {
    let Ok(mut entries) = tokio::fs::read_dir(download_dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(".dropline-") || !name.ends_with(".part") {
            continue;
        }
        let Ok(info) = entry.metadata().await else {
            continue;
        };
        let age = info.modified().ok().and_then(|time| time.elapsed().ok());
        if info.is_file() && age.is_some_and(|age| age > ABANDONED_AFTER) {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

pub async fn recv_file_stream<R, F>(
    reader: &mut R,
    download_dir: &Path,
    part_id: &str,
    index: usize,
    meta: &FileMeta,
    on_chunk: F,
) -> Result<PathBuf, String>
where
    R: AsyncRead + Unpin,
    F: FnMut(u64),
{
    let staged =
        recv_file_stream_staged(reader, download_dir, part_id, index, meta, on_chunk).await?;
    if !staged.sha256.eq_ignore_ascii_case(&meta.sha256) {
        let _ = tokio::fs::remove_file(&staged.part_path).await;
        return Err(format!(
            "SHA-256 mismatch for {}: expected {}, got {}",
            meta.rel_path, meta.sha256, staged.sha256
        ));
    }
    let saved = commit_staged_file(&staged, download_dir).await;
    if saved.is_err() {
        let _ = tokio::fs::remove_file(&staged.part_path).await;
    }
    saved
}

/// A file that was received into a `.part` file but not yet moved into place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedFile {
    pub part_path: PathBuf,
    pub rel_path: String,
    pub sha256: String,
    pub size: u64,
}

/// Receive `meta.size` bytes into a `.part` file, hashing them on the way and syncing the file
/// to disk. Nothing is renamed or moved into place yet: the caller decides once every file of
/// the transfer has been verified.
pub async fn recv_file_stream_staged<R, F>(
    reader: &mut R,
    download_dir: &Path,
    part_id: &str,
    index: usize,
    meta: &FileMeta,
    mut on_chunk: F,
) -> Result<StagedFile, String>
where
    R: AsyncRead + Unpin,
    F: FnMut(u64),
{
    let rel = sanitize_rel_path(&meta.rel_path)
        .ok_or_else(|| format!("rejected unsafe path: {}", meta.rel_path))?;

    tokio::fs::create_dir_all(download_dir)
        .await
        .map_err(|e| format!("create download dir: {e}"))?;

    if is_in_own_folder(&download_dir.join(&rel)) {
        return Err(
            "Dropline can't save files into its own folder, choose another download folder"
                .to_string(),
        );
    }

    let part_path = download_dir.join(format!(".dropline-{part_id}-{index}.part"));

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
        file.sync_all()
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

    Ok(StagedFile {
        part_path,
        rel_path: rel.to_string_lossy().into_owned(),
        sha256: bytes_to_hex(&hasher.finalize()),
        size: meta.size,
    })
}

/// Move a verified `.part` file into its final destination, applying the same name, backup and
/// own-folder safety rules as a direct receive.
pub async fn commit_staged_file(
    staged: &StagedFile,
    download_dir: &Path,
) -> Result<PathBuf, String> {
    let rel = sanitize_rel_path(&staged.rel_path)
        .ok_or_else(|| format!("rejected unsafe path: {}", staged.rel_path))?;
    let saved = move_into_place(&staged.part_path, download_dir, &rel).await;
    if saved.is_err() {
        let _ = tokio::fs::remove_file(&staged.part_path).await;
    }
    saved
}

async fn move_into_place(
    part_path: &Path,
    download_dir: &Path,
    rel: &Path,
) -> Result<PathBuf, String> {
    if let Some(parent) = download_dir.join(rel).parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("create parent dir: {e}"))?;
    }
    let final_path = reserve_dest_path(download_dir, rel)
        .await
        .map_err(|e| format!("reserve file name for {}: {e}", rel.display()))?;
    if let Err(err) = tokio::fs::rename(part_path, &final_path).await {
        let _ = tokio::fs::remove_file(&final_path).await;
        return Err(format!("finalize file {}: {err}", final_path.display()));
    }
    Ok(final_path)
}

async fn sync_to_disk(path: &Path) -> std::io::Result<()> {
    tokio::fs::OpenOptions::new()
        .read(true)
        .write(cfg!(windows))
        .open(path)
        .await?
        .sync_all()
        .await
}

pub async fn keep_one_copy(
    download_dir: &Path,
    meta: &FileMeta,
    saved: PathBuf,
) -> Result<PathBuf, String> {
    let rel = sanitize_rel_path(&meta.rel_path)
        .ok_or_else(|| format!("rejected unsafe path: {}", meta.rel_path))?;
    for existing in dest_candidates(download_dir, &rel).take_while(|path| *path != saved) {
        let same_size = tokio::fs::symlink_metadata(&existing)
            .await
            .is_ok_and(|info| info.is_file() && info.len() == meta.size);
        if same_size
            && let Ok((_, sha)) = hash_file(&existing).await
            && sha.eq_ignore_ascii_case(&meta.sha256)
            && sync_to_disk(&existing).await.is_ok()
        {
            let _ = tokio::fs::remove_file(&saved).await;
            return Ok(existing);
        }
    }
    if let Err(err) = sync_to_disk(&saved).await {
        let _ = tokio::fs::remove_file(&saved).await;
        return Err(format!("write {} to disk: {err}", saved.display()));
    }
    Ok(saved)
}

async fn reserve_dest_path(download_dir: &Path, rel: &Path) -> std::io::Result<PathBuf> {
    loop {
        let path = unique_dest_path(download_dir, rel);
        match tokio::fs::File::create_new(&path).await {
            Ok(_) => return Ok(path),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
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
    fn messages_match_the_samples_shared_with_android() {
        let samples: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("protocol-samples.json")).unwrap();
        for sample in samples {
            let envelope: Envelope = serde_json::from_value(sample.clone()).unwrap();
            assert_eq!(serde_json::to_value(envelope).unwrap(), sample);
        }
    }

    #[test]
    fn clipboard_timestamps_from_older_peers_are_ignored() {
        let json =
            r#"{"type":"clipboard_push","kind":"text","size":1,"sha256":"","copied_at_ms":1}"#;
        assert!(serde_json::from_str::<Envelope>(json).is_ok());
    }
}
