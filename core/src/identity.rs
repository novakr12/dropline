use crate::{atomic_write, sha256_hex};
use qrcode::{Color as QrColor, QrCode};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct DeviceIdentity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub fingerprint: String,
    pub device_id: String,
}

impl DeviceIdentity {
    pub fn from_der(cert_der: Vec<u8>, key_der: Vec<u8>) -> Self {
        let fingerprint = sha256_hex(&cert_der);
        let device_id = fingerprint[..16].to_string();
        Self {
            cert_der,
            key_der,
            fingerprint,
            device_id,
        }
    }
}

pub fn load_or_create_identity(config_dir: &Path) -> Result<DeviceIdentity, String> {
    let cert_path = config_dir.join("cert.pem");
    let key_path = config_dir.join("key.pem");

    if cert_path.exists() && key_path.exists() {
        let cert_pem = std::fs::read(&cert_path).map_err(|e| format!("read cert.pem: {e}"))?;
        let key_pem = std::fs::read(&key_path).map_err(|e| format!("read key.pem: {e}"))?;
        let cert = CertificateDer::from_pem_slice(&cert_pem)
            .map_err(|e| format!("parse cert.pem: {e}"))?;
        let key =
            PrivateKeyDer::from_pem_slice(&key_pem).map_err(|e| format!("parse key.pem: {e}"))?;
        return Ok(DeviceIdentity::from_der(
            cert.as_ref().to_vec(),
            key.secret_der().to_vec(),
        ));
    }

    let ck = rcgen::generate_simple_self_signed(vec![
        "dropline.local".to_string(),
        "localhost".to_string(),
    ])
    .map_err(|e| format!("generate self-signed cert: {e}"))?;

    let cert_pem = ck.cert.pem();
    let key_pem = ck.signing_key.serialize_pem();
    let cert_der = ck.cert.der().to_vec();
    let key_der = ck.signing_key.serialize_der();

    atomic_write(&cert_path, cert_pem.as_bytes()).map_err(|e| format!("write cert.pem: {e}"))?;
    atomic_write(&key_path, key_pem.as_bytes()).map_err(|e| format!("write key.pem: {e}"))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
    }

    Ok(DeviceIdentity::from_der(cert_der, key_der))
}

pub fn random_nonce() -> Result<String, String> {
    let mut buf = [0u8; 32];
    crate::tls::crypto_provider()
        .secure_random
        .fill(&mut buf)
        .map_err(|_| "system random generator failed".to_string())?;
    Ok(crate::bytes_to_hex(&buf))
}

pub fn pair_commitment(initiator_fp: &str, responder_fp: &str, initiator_nonce: &str) -> String {
    sha256_hex(
        format!("dropline-pair-commit-v2:{initiator_fp}:{responder_fp}:{initiator_nonce}")
            .as_bytes(),
    )
}

/// 6-digit Short Authentication String (SAS) both users compare while pairing.
pub fn sas_code(
    initiator_fp: &str,
    responder_fp: &str,
    initiator_nonce: &str,
    responder_nonce: &str,
) -> String {
    let digest = Sha256::digest(
        format!(
            "dropline-sas-v2:{initiator_fp}:{responder_fp}:{initiator_nonce}:{responder_nonce}"
        )
        .as_bytes(),
    );
    let val = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{:03} {:03}", val / 1000, val % 1000)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingInfo {
    pub name: String,
    pub fingerprint: String,
    pub port: u16,
    pub lan_ip: Option<String>,
    pub tailscale_ip: Option<String>,
    pub magic_dns: Option<String>,
}

impl PairingInfo {
    pub fn to_uri(&self) -> String {
        let mut params = vec![
            ("v".to_string(), "1".to_string()),
            ("name".to_string(), percent_encode(&self.name)),
            ("fp".to_string(), self.fingerprint.clone()),
            ("port".to_string(), self.port.to_string()),
        ];
        if let Some(ip) = self.lan_ip.as_deref().filter(|s| !s.is_empty()) {
            params.push(("lan".to_string(), percent_encode(ip)));
        }
        if let Some(ip) = self.tailscale_ip.as_deref().filter(|s| !s.is_empty()) {
            params.push(("ts".to_string(), percent_encode(ip)));
        }
        if let Some(dns) = self.magic_dns.as_deref().filter(|s| !s.is_empty()) {
            params.push(("dns".to_string(), percent_encode(dns)));
        }
        let query = params
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        format!("dropline://pair?{query}")
    }

    pub fn from_uri(uri: &str) -> Result<Self, String> {
        let trimmed = uri.trim();
        let query = trimmed
            .strip_prefix("dropline://pair?")
            .ok_or_else(|| "URI must start with dropline://pair?".to_string())?;

        let mut name = None;
        let mut fp = None;
        let mut port = crate::DEFAULT_PORT;
        let mut lan_ip = None;
        let mut tailscale_ip = None;
        let mut magic_dns = None;

        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = pair
                .split_once('=')
                .ok_or_else(|| format!("invalid query parameter: {pair}"))?;
            let decoded = percent_decode(v)?;
            match k {
                "name" => name = Some(decoded),
                "fp" => fp = Some(decoded.to_ascii_lowercase()),
                "port" => {
                    port = decoded
                        .parse::<u16>()
                        .map_err(|_| format!("invalid port: {decoded}"))?;
                }
                "lan" if !decoded.is_empty() => lan_ip = Some(decoded),
                "ts" if !decoded.is_empty() => tailscale_ip = Some(decoded),
                "dns" if !decoded.is_empty() => magic_dns = Some(decoded),
                _ => {}
            }
        }

        let fingerprint = fp.ok_or_else(|| "pairing URI missing fp".to_string())?;
        if fingerprint.len() != 64 || !fingerprint.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("pairing URI has invalid SHA-256 fingerprint".to_string());
        }
        if lan_ip.is_none() && tailscale_ip.is_none() && magic_dns.is_none() {
            return Err("pairing URI has no reachable host endpoint".to_string());
        }

        Ok(Self {
            name: name.unwrap_or_else(|| "Dropline Device".to_string()),
            fingerprint,
            port,
            lan_ip,
            tailscale_ip,
            magic_dns,
        })
    }
}

pub fn qr_matrix(data: &str) -> Result<(usize, Vec<bool>), String> {
    let code = QrCode::new(data.as_bytes()).map_err(|e| format!("qr encode: {e}"))?;
    let width = code.width();
    let colors = code.to_colors();
    let bits = colors
        .into_iter()
        .map(|c| matches!(c, QrColor::Dark))
        .collect();
    Ok((width, bits))
}

pub fn render_qr_terminal(data: &str) -> Result<String, String> {
    let (width, bits) = qr_matrix(data)?;
    let quiet = 2usize;
    let total = width + quiet * 2;
    let is_dark = |x: usize, y: usize| -> bool {
        if x < quiet || y < quiet || x >= width + quiet || y >= width + quiet {
            false
        } else {
            bits[(y - quiet) * width + (x - quiet)]
        }
    };

    let mut out = String::new();
    let mut y = 0;
    while y < total {
        for x in 0..total {
            let top = is_dark(x, y);
            let bottom = if y + 1 < total {
                is_dark(x, y + 1)
            } else {
                false
            };
            let ch = match (top, bottom) {
                (true, true) => ' ',
                (true, false) => '▄',
                (false, true) => '▀',
                (false, false) => '█',
            };
            out.push(ch);
        }
        out.push('\n');
        y += 2;
    }
    Ok(out)
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(hex_upper(b >> 4));
            out.push(hex_upper(b & 0x0f));
        }
    }
    out
}

fn hex_upper(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        10..=15 => (b'A' + (n - 10)) as char,
        _ => '0',
    }
}

fn percent_decode(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = from_hex(bytes[i + 1]).ok_or_else(|| "invalid percent escape".to_string())?;
            let lo = from_hex(bytes[i + 2]).ok_or_else(|| "invalid percent escape".to_string())?;
            out.push((hi << 4) | lo);
            i += 3;
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "invalid utf-8 in pairing URI".to_string())
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
