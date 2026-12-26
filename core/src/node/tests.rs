use super::*;
use crate::identity::{pair_commitment, sas_code};
use crate::notify::validate_open_url;
use crate::protocol::{ClipboardKind, write_envelope};
use crate::{sanitize_rel_path, sha256_hex, unique_dest_path};
use std::path::Path;

#[test]
fn sanitize_rel_path_blocks_traversal() {
    assert_eq!(sanitize_rel_path("../etc/passwd"), None);
    assert_eq!(sanitize_rel_path("a/../../b"), None);
    assert_eq!(sanitize_rel_path("/abs/path.txt"), None);
    assert_eq!(
        sanitize_rel_path("C:\\Windows\\system32"),
        Some(PathBuf::from("C_/Windows/system32"))
    );
    assert_eq!(
        sanitize_rel_path("Re: Invoice.pdf"),
        Some(PathBuf::from("Re_ Invoice.pdf"))
    );
    let marks = if cfg!(windows) { "a_b.txt" } else { "a?b.txt" };
    assert_eq!(sanitize_rel_path("a?b.txt"), Some(PathBuf::from(marks)));
    assert_eq!(sanitize_rel_path("foo\0bar"), None);
    assert_eq!(sanitize_rel_path(""), None);
    assert_eq!(
        sanitize_rel_path("docs/report.pdf"),
        Some(PathBuf::from("docs/report.pdf"))
    );
    assert_eq!(
        sanitize_rel_path("notes\\todo.txt"),
        Some(PathBuf::from("notes/todo.txt"))
    );
}

#[test]
fn sas_and_commitment_match_android() {
    let (a, b, na, nb) = (
        "a".repeat(64),
        "b".repeat(64),
        "1".repeat(64),
        "2".repeat(64),
    );
    assert_eq!(sas_code(&a, &b, &na, &nb), "334 547");
    assert_eq!(
        pair_commitment(&a, &b, &na),
        "2e386a4fd99039961e24df2dd4bf98bea01efcc121adc156b2294ce31088d074"
    );
}

#[test]
fn pairing_uri_round_trips() {
    let info = PairingInfo {
        name: "Fedora Desktop".to_string(),
        fingerprint: "a".repeat(64),
        port: 42420,
        lan_ip: Some("192.168.1.42".to_string()),
        tailscale_ip: Some("100.107.170.65".to_string()),
        magic_dns: Some("desktop.tail1234.ts.net".to_string()),
    };
    let uri = info.to_uri();
    assert!(uri.starts_with("dropline://pair?"));
    let decoded = PairingInfo::from_uri(&uri).expect("decode uri");
    assert_eq!(decoded, info);
}

#[test]
fn url_validation_enforces_http_schemes() {
    assert!(validate_open_url("https://example.com/a?b=1").is_ok());
    assert!(validate_open_url("http://localhost:3000").is_ok());
    assert!(validate_open_url("javascript:alert(1)").is_err());
    assert!(validate_open_url("file:///etc/passwd").is_err());
    assert!(validate_open_url("https://example.com\nfoo").is_err());
}

#[test]
fn clipboard_guard_suppresses_echo_and_allows_new() {
    let mut guard = ClipboardGuard::default();
    guard.record_remote_write("abc".to_string());
    assert!(!guard.should_broadcast("abc"));
    std::thread::sleep(Duration::from_millis(260));
    assert!(!guard.should_broadcast("abc"));
    assert!(guard.should_broadcast("def"));
    assert!(!guard.should_broadcast("def"));
}

#[test]
fn parse_host_port_handles_ipv4_ipv6_and_defaults() {
    assert_eq!(
        parse_host_port("192.168.1.5:5000", 42420).unwrap(),
        ("192.168.1.5".to_string(), 5000)
    );
    assert_eq!(
        parse_host_port("mybox.local", 42420).unwrap(),
        ("mybox.local".to_string(), 42420)
    );
    assert_eq!(
        parse_host_port("[::1]:5555", 42420).unwrap(),
        ("::1".to_string(), 5555)
    );
    assert_eq!(
        parse_host_port("[fe80::1]", 42420).unwrap(),
        ("fe80::1".to_string(), 42420)
    );
    assert!(parse_host_port("", 42420).is_err());
    assert!(parse_host_port("[::1", 42420).is_err());
}

#[test]
fn unique_dest_path_appends_incrementing_suffix() {
    let dir = temp_dir("unique-dest");
    let rel = Path::new("report.txt");
    let first = unique_dest_path(&dir, rel);
    assert_eq!(first, dir.join("report.txt"));
    std::fs::write(&first, b"1").unwrap();

    let second = unique_dest_path(&dir, rel);
    assert_eq!(second, dir.join("report (2).txt"));
    std::fs::write(&second, b"2").unwrap();

    let third = unique_dest_path(&dir, rel);
    assert_eq!(third, dir.join("report (3).txt"));
    let _ = std::fs::remove_dir_all(&dir);
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dropline-test-{label}-{}-{}",
        std::process::id(),
        unix_now_ms()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn end_to_end_mutual_tls_pair_transfer_note_and_reject_untrusted() {
    let dir_a = temp_dir("node-a");
    let dir_b = temp_dir("node-b");
    let dir_c = temp_dir("node-c");
    let dl_b = dir_b.join("downloads");

    let node_a = DroplineNode::start(
        dir_a.clone(),
        Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        false,
        false,
    )
    .await
    .expect("start A");
    let node_b = DroplineNode::start(
        dir_b.clone(),
        Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        false,
        false,
    )
    .await
    .expect("start B");
    let node_c = DroplineNode::start(
        dir_c.clone(),
        Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        false,
        false,
    )
    .await
    .expect("start C");

    let mut cfg_b = node_b.config().await;
    cfg_b.download_dir = dl_b.clone();
    cfg_b.notifications = false;
    node_b.update_config(cfg_b).await.unwrap();

    let mut rx_b = node_b.subscribe();
    let node_b_accept = node_b.clone();
    let accept_task = tokio::spawn(async move {
        while let Ok(ev) = rx_b.recv().await {
            if let NodeEvent::IncomingRequest(req) = ev
                && matches!(req.kind, PendingKind::Pair)
            {
                node_b_accept.respond_request(req.id, true).await;
                return req.sas_code;
            }
        }
        String::new()
    });

    let mut rx_a_progress = node_a.subscribe();
    let progress_task = tokio::spawn(async move {
        let mut events = Vec::new();
        while let Ok(ev) = rx_a_progress.recv().await {
            if let NodeEvent::PairProgress(p) = ev {
                let is_done = p.is_none();
                events.push(p);
                if is_done {
                    break;
                }
            }
        }
        events
    });

    let mut rx_a = node_a.subscribe();
    let node_a_confirm = node_a.clone();
    let confirm_task = tokio::spawn(async move {
        while let Ok(ev) = rx_a.recv().await {
            if let NodeEvent::IncomingRequest(req) = ev
                && matches!(req.kind, PendingKind::ConfirmPair)
            {
                node_a_confirm.respond_request(req.id, true).await;
                return req.sas_code;
            }
        }
        String::new()
    });

    let target_b = format!("127.0.0.1:{}", node_b.local_addr().port());
    let (paired_b, sas_a) = node_a.pair_target(&target_b).await.expect("pair A -> B");
    let sas_b = accept_task.await.unwrap();
    let pair_events = tokio::time::timeout(Duration::from_secs(3), progress_task)
        .await
        .expect("pair progress events")
        .unwrap();
    assert_eq!(sas_a, sas_b);
    assert_eq!(sas_a, confirm_task.await.unwrap());
    assert_eq!(paired_b.fingerprint, node_b.identity().fingerprint);
    assert!(pair_events.iter().any(|e| matches!(
        e,
        Some(p) if p.stage == PairStage::Connecting
    )));
    assert!(pair_events.iter().any(|e| matches!(
        e,
        Some(p) if p.stage == PairStage::WaitingForApproval && p.sas_code.as_deref() == Some(sas_a.as_str())
    )));
    assert_eq!(pair_events.last(), Some(&None));

    let mut cfg_a = node_a.config().await;
    cfg_a.device_name = "renamed-a".to_string();
    node_a.update_config(cfg_a).await.unwrap();
    let hello = node_a.inner.our_hello().await;
    crate::discovery::probe_endpoint(
        "127.0.0.1",
        node_b.local_addr().port(),
        LinkKind::Lan,
        node_a.inner.client_cfg.clone(),
        &hello,
    )
    .await
    .expect("hello A -> B");
    tokio::time::timeout(Duration::from_secs(3), async {
        while !node_b
            .list_peers()
            .await
            .iter()
            .any(|p| p.name == "renamed-a")
            || load_peers_from(&dir_b).unwrap().peers[0].name != "renamed-a"
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("peers lock deadlocked after rename");

    let mut rx_fail = node_a.subscribe();
    let missing = dir_a.join("does-not-exist");
    let fp_b = node_b.identity().fingerprint.clone();
    assert!(node_a.send_files(&fp_b, vec![missing]).await.is_err());
    let mut last = None;
    while let Ok(NodeEvent::TransferUpdated(p)) = rx_fail.try_recv() {
        last = Some(p);
    }
    assert!(last.is_some_and(|p| p.finished && p.error.is_some()));

    // Prepare two files: small text + 400 KiB binary spanning multiple 256 KiB chunks
    let f1 = dir_a.join("hello.txt");
    let f2 = dir_a.join("blob.bin");
    let f1_bytes = b"dropline test payload".to_vec();
    let f2_bytes: Vec<u8> = (0..(400 * 1024)).map(|i| (i % 251) as u8).collect();
    std::fs::write(&f1, &f1_bytes).unwrap();
    std::fs::write(&f2, &f2_bytes).unwrap();

    let saved = node_a
        .send_files(&node_b.identity().fingerprint, vec![f1, f2])
        .await
        .expect("send files A -> B");
    assert_eq!(saved.len(), 2);
    assert_eq!(std::fs::read(&saved[0]).unwrap(), f1_bytes);
    assert_eq!(std::fs::read(&saved[1]).unwrap(), f2_bytes);

    let many: Vec<_> = (0..1000)
        .map(|i| {
            let path = dir_a.join(format!("many-{i:04}.txt"));
            std::fs::write(&path, i.to_string()).unwrap();
            path
        })
        .collect();
    let saved = node_a
        .send_files(&node_b.identity().fingerprint, many)
        .await
        .expect("send 1000 files");
    assert_eq!(saved.len(), 1000);
    assert_eq!(std::fs::read(&saved[999]).unwrap(), b"999");

    // Send a note A -> B and verify ActivityAdded
    let mut rx_b_note = node_b.subscribe();
    node_a
        .send_note(&node_b.identity().fingerprint, "hello from node A")
        .await
        .expect("send note A -> B");
    let got_note = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(NodeEvent::ActivityAdded(item)) = rx_b_note.recv().await
                && item.kind == ActivityKind::NoteReceived
            {
                return item.summary;
            }
        }
    })
    .await
    .expect("note event");
    assert_eq!(got_note, "hello from node A");

    // Untrusted node C tries ClipboardPush & OpenUrl to B -> rejected
    let (mut tls_c, _, _) = connect_to_endpoints(
        &[PeerEndpoint {
            host: "127.0.0.1".to_string(),
            port: node_b.local_addr().port(),
            kind: LinkKind::Direct,
        }],
        node_c.inner.client_cfg.clone(),
        None,
    )
    .await
    .unwrap();
    let payload = b"evil clip";
    write_envelope(
        &mut tls_c,
        &Envelope::ClipboardPush {
            kind: ClipboardKind::Text,
            size: payload.len() as u64,
            sha256: sha256_hex(payload),
        },
    )
    .await
    .unwrap();
    match read_envelope(&mut tls_c).await.unwrap() {
        Envelope::Ack { ok: false, .. } => {}
        other => panic!("expected untrusted clipboard rejection, got {other:?}"),
    }

    let (mut tls_c2, _, _) = connect_to_endpoints(
        &[PeerEndpoint {
            host: "127.0.0.1".to_string(),
            port: node_b.local_addr().port(),
            kind: LinkKind::Direct,
        }],
        node_c.inner.client_cfg.clone(),
        None,
    )
    .await
    .unwrap();
    write_envelope(
        &mut tls_c2,
        &Envelope::OpenUrl {
            url: "https://example.com".to_string(),
        },
    )
    .await
    .unwrap();
    match read_envelope(&mut tls_c2).await.unwrap() {
        Envelope::Ack { ok: false, .. } => {}
        other => panic!("expected untrusted URL rejection, got {other:?}"),
    }

    node_a.shutdown();
    node_b.shutdown();
    node_c.shutdown();
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
    let _ = std::fs::remove_dir_all(&dir_c);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finding_peers_while_the_list_reloads_does_not_freeze() {
    let dir = temp_dir("peer-locks");
    let lo = Some(SocketAddr::from(([127, 0, 0, 1], 0)));
    let node = DroplineNode::start(dir.clone(), lo, false, false)
        .await
        .unwrap();
    let mut tasks = Vec::new();
    for worker in 0..12u32 {
        let state = node.inner.clone();
        tasks.push(tokio::spawn(async move {
            for round in 0..300u32 {
                match worker % 3 {
                    0 => drop(state.merged_peers().await),
                    1 => state.reload_peers().await,
                    _ => {
                        let fp = format!("{:064x}", worker * 1000 + round);
                        let endpoint = PeerEndpoint {
                            host: "10.0.0.2".into(),
                            port: 1,
                            kind: LinkKind::Lan,
                        };
                        state
                            .record_live_peer("id".into(), "n".into(), OsKind::Linux, fp, endpoint)
                            .await;
                    }
                }
            }
        }));
    }
    let all = async {
        for task in tasks {
            task.await.unwrap();
        }
    };
    assert!(
        tokio::time::timeout(Duration::from_secs(20), all)
            .await
            .is_ok()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn initiator_rejecting_the_code_does_not_trust_the_peer() {
    let (dir_a, dir_b) = (temp_dir("reject-a"), temp_dir("reject-b"));
    let lo = Some(SocketAddr::from(([127, 0, 0, 1], 0)));
    let a = DroplineNode::start(dir_a.clone(), lo, false, false)
        .await
        .unwrap();
    let b = DroplineNode::start(dir_b.clone(), lo, false, false)
        .await
        .unwrap();
    let mut cfg = b.config().await;
    cfg.notifications = false;
    b.update_config(cfg).await.unwrap();
    for (node, answer) in [(a.clone(), false), (b.clone(), true)] {
        let mut rx = node.subscribe();
        tokio::spawn(async move {
            while let Ok(ev) = rx.recv().await {
                if let NodeEvent::IncomingRequest(req) = ev {
                    node.respond_request(req.id, answer).await;
                }
            }
        });
    }
    let target = format!("127.0.0.1:{}", b.local_addr().port());
    assert!(a.pair_target(&target).await.is_err());
    assert!(a.inner.peers.read().await.peers.is_empty());
    a.shutdown();
    b.shutdown();
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[tokio::test]
async fn processes_sharing_a_config_dir_keep_each_others_peers() {
    let dir = temp_dir("shared");
    let lo = Some(SocketAddr::from(([127, 0, 0, 1], 0)));
    let daemon = DroplineNode::start(dir.clone(), lo, false, false)
        .await
        .unwrap();
    let cli = DroplineNode::start(dir.clone(), lo, false, false)
        .await
        .unwrap();
    let peer = |c: &str| crate::config::TrustedPeer {
        device_id: c.repeat(16),
        name: c.to_string(),
        os: OsKind::Linux,
        fingerprint: c.repeat(64),
        lan_ip: None,
        direct_ip: None,
        tailscale_ip: None,
        magic_dns: None,
        port: 1,
        paired_at_ms: 0,
    };
    cli.inner
        .update_peers(|s| s.upsert(peer("a")))
        .await
        .unwrap();
    daemon
        .inner
        .update_peers(|s| s.upsert(peer("b")))
        .await
        .unwrap();
    assert_eq!(load_peers_from(&dir).unwrap().peers.len(), 2);
    assert_eq!(daemon.list_peers().await.len(), 2);
    cli.inner.reload_peers().await;
    assert_eq!(cli.list_peers().await.len(), 2);
    daemon.shutdown();
    cli.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
