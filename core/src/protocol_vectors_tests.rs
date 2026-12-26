//! Deterministic cross-language golden protocol vectors.
//!
//! `ProtocolVectorsTest.kt` in dropline-android asserts the very same constants, so any drift in
//! the pairing crypto, the pairing URI, or the envelope JSON wire format fails CI on both sides.
//! Never regenerate a value for one language only.

use crate::OsKind;
use crate::identity::{self, PairingInfo};
use crate::protocol::{Batch, ClipboardKind, Envelope, FileMeta, read_envelope, write_envelope};
use serde_json::Value;

/// Initiator certificate fingerprint used by every vector below.
const INIT_FP: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
/// Responder certificate fingerprint.
const RESP_FP: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
/// Initiator pairing nonce: 64 hex characters of `a`.
const INIT_NONCE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
/// Responder pairing nonce: 64 hex characters of `5`.
const RESP_NONCE: &str = "5555555555555555555555555555555555555555555555555555555555555555";
/// `identity::pair_commitment(INIT_FP, RESP_FP, INIT_NONCE)`, byte-identical on Android.
const COMMITMENT: &str = "144c3dc7815c306196b8f84ca6d7f7e109d93c40b7cab185537c4b6afab243e9";
/// `identity::sas_code(INIT_FP, RESP_FP, INIT_NONCE, RESP_NONCE)`.
const SAS_CODE: &str = "838 117";
/// Pairing URI for a name that needs percent encoding (`(` and `)` included).
const LAPTOP_PAIRING_URI: &str = "dropline://pair?v=1&name=My%20Laptop%20%28Linux%29&fp=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef&port=42420&lan=192.168.1.42&ts=100.64.0.9&dns=laptop.tailnet.ts.net";
/// Pairing URI for a plain ASCII name: Kotlin and Rust escape it identically.
const WORKSTATION_PAIRING_URI: &str = "dropline://pair?v=1&name=Fedora%20Workstation&fp=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef&port=42420&lan=192.168.1.42&ts=100.64.0.9&dns=laptop.tailnet.ts.net";
/// Golden `note_push` envelope, reused by the framing vector.
const NOTE_PUSH_JSON: &str = r#"{"type":"note_push","text":"hello from dropline"}"#;

#[test]
fn golden_constants_are_64_hex_characters() {
    for value in [INIT_FP, RESP_FP, INIT_NONCE, RESP_NONCE, COMMITMENT] {
        assert_eq!(value.len(), 64, "{value} is not 64 hex chars");
        assert!(value.bytes().all(|b| b.is_ascii_hexdigit()));
    }
}

#[test]
fn pair_commitment_matches_the_kotlin_vector() {
    let commitment = identity::pair_commitment(INIT_FP, RESP_FP, INIT_NONCE);
    assert_eq!(commitment, COMMITMENT);
}

#[test]
fn sas_code_matches_the_kotlin_vector() {
    let sas = identity::sas_code(INIT_FP, RESP_FP, INIT_NONCE, RESP_NONCE);
    assert_eq!(sas, SAS_CODE);
}

fn laptop_pairing_info() -> PairingInfo {
    PairingInfo {
        name: "My Laptop (Linux)".to_string(),
        fingerprint: INIT_FP.to_string(),
        port: 42420,
        lan_ip: Some("192.168.1.42".to_string()),
        tailscale_ip: Some("100.64.0.9".to_string()),
        magic_dns: Some("laptop.tailnet.ts.net".to_string()),
    }
}

#[test]
fn pairing_uri_matches_the_kotlin_vector() {
    assert_eq!(laptop_pairing_info().to_uri(), LAPTOP_PAIRING_URI);
}

#[test]
fn pairing_uri_from_uri_round_trips_every_kotlin_spelling() {
    let info = laptop_pairing_info();

    let parsed = PairingInfo::from_uri(LAPTOP_PAIRING_URI).unwrap();
    assert_eq!(parsed, info);

    // Android's `Uri.Builder` leaves `(` and `)` unescaped, and Java's `URLEncoder` writes spaces
    // as `+`. Both spellings must decode to exactly the same pairing info.
    let parens_unencoded = LAPTOP_PAIRING_URI.replace("%28Linux%29", "(Linux)");
    let parsed = PairingInfo::from_uri(&parens_unencoded).unwrap();
    assert_eq!(parsed, info, "unescaped parentheses");

    let plus_encoded = parens_unencoded.replace("My%20Laptop", "My+Laptop");
    let parsed = PairingInfo::from_uri(&plus_encoded).unwrap();
    assert_eq!(parsed, info, "`+` escaped spaces");

    // Plain ASCII names need no escaping on either side, so both languages emit this same URI.
    let workstation = PairingInfo {
        name: "Fedora Workstation".to_string(),
        fingerprint: INIT_FP.to_string(),
        port: 42420,
        lan_ip: Some("192.168.1.42".to_string()),
        tailscale_ip: Some("100.64.0.9".to_string()),
        magic_dns: Some("laptop.tailnet.ts.net".to_string()),
    };
    assert_eq!(workstation.to_uri(), WORKSTATION_PAIRING_URI);
    let parsed = PairingInfo::from_uri(WORKSTATION_PAIRING_URI).unwrap();
    assert_eq!(parsed, workstation);
}

fn file_meta(rel_path: &str, size: u64, sha256: &str) -> FileMeta {
    FileMeta {
        rel_path: rel_path.to_string(),
        size,
        sha256: sha256.to_string(),
    }
}

fn batch(number: usize, total: usize) -> Batch {
    Batch { number, total }
}

/// Every `Envelope` variant as `(golden JSON, envelope)`.
///
/// The JSON strings are byte for byte what both languages put on the wire.
fn envelope_vectors() -> Vec<(&'static str, Envelope)> {
    vec![
        (
            r#"{"type":"hello","version":1,"device_id":"0123456789abcdef","name":"Fedora Workstation","os":"linux","port":42420,"lan_ip":"192.168.1.42","tailscale_ip":"100.64.0.9","magic_dns":"laptop.tailnet.ts.net"}"#,
            Envelope::Hello {
                version: crate::PROTOCOL_VERSION,
                device_id: "0123456789abcdef".to_string(),
                name: "Fedora Workstation".to_string(),
                os: OsKind::Linux,
                port: 42420,
                lan_ip: Some("192.168.1.42".to_string()),
                tailscale_ip: Some("100.64.0.9".to_string()),
                magic_dns: Some("laptop.tailnet.ts.net".to_string()),
            },
        ),
        (
            r#"{"type":"pair_request","name":"Pixel 9","os":"android","port":42420,"lan_ip":"192.168.1.77","tailscale_ip":null,"magic_dns":null,"commitment":"144c3dc7815c306196b8f84ca6d7f7e109d93c40b7cab185537c4b6afab243e9"}"#,
            Envelope::PairRequest {
                name: "Pixel 9".to_string(),
                os: OsKind::Android,
                port: 42420,
                lan_ip: Some("192.168.1.77".to_string()),
                tailscale_ip: None,
                magic_dns: None,
                commitment: Some(COMMITMENT.to_string()),
            },
        ),
        (
            r#"{"type":"pair_nonce","nonce":"5555555555555555555555555555555555555555555555555555555555555555"}"#,
            Envelope::PairNonce {
                nonce: RESP_NONCE.to_string(),
            },
        ),
        (
            r#"{"type":"pair_response","accepted":true,"name":"Fedora Workstation","os":"linux","port":42420,"lan_ip":"192.168.1.42","tailscale_ip":null,"magic_dns":null,"reason":null}"#,
            Envelope::PairResponse {
                accepted: true,
                name: "Fedora Workstation".to_string(),
                os: OsKind::Linux,
                port: 42420,
                lan_ip: Some("192.168.1.42".to_string()),
                tailscale_ip: None,
                magic_dns: None,
                reason: None,
            },
        ),
        (
            r#"{"type":"file_offer","transfer_id":"tx-001","files":[{"rel_path":"docs/readme.txt","size":12,"sha256":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"}],"total_bytes":12}"#,
            Envelope::FileOffer {
                transfer_id: "tx-001".to_string(),
                files: vec![file_meta(
                    "docs/readme.txt",
                    12,
                    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
                )],
                total_bytes: 12,
                backup: false,
                batch: None,
                streamed_hashes: false,
            },
        ),
        (
            r#"{"type":"file_offer","transfer_id":"tx-002","files":[{"rel_path":"DCIM/Camera/IMG_001.jpg","size":4096,"sha256":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}],"total_bytes":4096,"backup":true,"batch":{"number":2,"total":5}}"#,
            Envelope::FileOffer {
                transfer_id: "tx-002".to_string(),
                files: vec![file_meta("DCIM/Camera/IMG_001.jpg", 4096, INIT_FP)],
                total_bytes: 4096,
                backup: true,
                batch: Some(batch(2, 5)),
                streamed_hashes: false,
            },
        ),
        (
            r#"{"type":"file_offer","transfer_id":"tx-003","files":[{"rel_path":"docs/readme.txt","size":12,"sha256":""}],"total_bytes":12,"streamed_hashes":true}"#,
            Envelope::FileOffer {
                transfer_id: "tx-003".to_string(),
                files: vec![file_meta("docs/readme.txt", 12, "")],
                total_bytes: 12,
                backup: false,
                batch: None,
                streamed_hashes: true,
            },
        ),
        (
            r#"{"type":"file_accept","transfer_id":"tx-001","accepted":true,"reason":null}"#,
            Envelope::FileAccept {
                transfer_id: "tx-001".to_string(),
                accepted: true,
                reason: None,
                streamed_hashes: false,
            },
        ),
        (
            r#"{"type":"file_accept","transfer_id":"tx-003","accepted":true,"reason":null,"streamed_hashes":true}"#,
            Envelope::FileAccept {
                transfer_id: "tx-003".to_string(),
                accepted: true,
                reason: None,
                streamed_hashes: true,
            },
        ),
        (
            r#"{"type":"file_digests","transfer_id":"tx-001","hashes":["2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"]}"#,
            Envelope::FileDigests {
                transfer_id: "tx-001".to_string(),
                hashes: vec![
                    "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".to_string(),
                ],
            },
        ),
        (
            r#"{"type":"file_complete","transfer_id":"tx-001","ok":true,"saved_paths":["/downloads/readme.txt"],"reason":null}"#,
            Envelope::FileComplete {
                transfer_id: "tx-001".to_string(),
                ok: true,
                saved_paths: vec!["/downloads/readme.txt".to_string()],
                reason: None,
            },
        ),
        (
            r#"{"type":"clipboard_push","kind":"text","size":5,"sha256":"2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"}"#,
            Envelope::ClipboardPush {
                kind: ClipboardKind::Text,
                size: 5,
                sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
                    .to_string(),
            },
        ),
        (
            r#"{"type":"clipboard_push","kind":"image_png","size":128,"sha256":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"}"#,
            Envelope::ClipboardPush {
                kind: ClipboardKind::ImagePng,
                size: 128,
                sha256: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
                    .to_string(),
            },
        ),
        (
            r#"{"type":"open_url","url":"https://example.com/test?a=1&b=2"}"#,
            Envelope::OpenUrl {
                url: "https://example.com/test?a=1&b=2".to_string(),
            },
        ),
        (
            NOTE_PUSH_JSON,
            Envelope::NotePush {
                text: "hello from dropline".to_string(),
            },
        ),
        (
            r#"{"type":"ack","ok":true,"reason":null}"#,
            Envelope::Ack {
                ok: true,
                reason: None,
            },
        ),
        (r#"{"type":"ping"}"#, Envelope::Ping),
        (r#"{"type":"pong"}"#, Envelope::Pong),
        (r#"{"type":"show_window"}"#, Envelope::ShowWindow),
    ]
}

#[test]
fn envelope_wire_vectors_match_the_kotlin_goldens() {
    for (golden, envelope) in envelope_vectors() {
        let decoded: Envelope = serde_json::from_str(golden)
            .unwrap_or_else(|err| panic!("cannot decode {golden}: {err}"));
        assert_eq!(decoded, envelope, "decoded {golden}");

        let expected: Value = serde_json::from_str(golden).unwrap();
        let reencoded = serde_json::to_value(&envelope).unwrap();
        assert_eq!(reencoded, expected, "re-encoded {golden}");

        // Key order, omitted optionals and escaping are all part of the wire contract.
        assert_eq!(serde_json::to_string(&envelope).unwrap(), golden);
    }
}

#[tokio::test]
async fn framed_envelopes_use_a_big_endian_length_prefix() {
    let envelope = Envelope::NotePush {
        text: "hello from dropline".to_string(),
    };

    let mut wire = Vec::new();
    write_envelope(&mut wire, &envelope).await.unwrap();

    // The frame is a 4-byte big-endian length followed by the UTF-8 JSON body, byte for byte.
    let mut expected = (NOTE_PUSH_JSON.len() as u32).to_be_bytes().to_vec();
    expected.extend_from_slice(NOTE_PUSH_JSON.as_bytes());
    assert_eq!(wire, expected);

    let mut reader = wire.as_slice();
    assert_eq!(read_envelope(&mut reader).await.unwrap(), envelope);
    assert!(reader.is_empty(), "frame not fully consumed");
}
