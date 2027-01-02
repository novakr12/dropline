use super::*;
use crate::config::TrustedPeer;
use crate::protocol::{Batch, hash_file, recv_file_stream, send_file_stream, write_envelope};
use crate::sha256_hex;
use std::path::Path;
use tokio::io::AsyncWriteExt;

const WAIT: Duration = Duration::from_secs(10);

struct TestNode {
    node: DroplineNode,
    dir: PathBuf,
}

impl TestNode {
    async fn start(label: &str) -> Self {
        let dir = temp_dir(label);
        let node = DroplineNode::start(
            dir.clone(),
            Some(SocketAddr::from(([127, 0, 0, 1], 0))),
            false,
            false,
        )
        .await
        .unwrap();
        let test_node = Self { node, dir };
        test_node.save_into(test_node.downloads()).await;
        test_node
    }

    fn downloads(&self) -> PathBuf {
        self.dir.join("downloads")
    }

    async fn save_into(&self, download_dir: PathBuf) {
        let mut cfg = self.node.config().await;
        cfg.download_dir = download_dir;
        cfg.notifications = false;
        cfg.auto_accept_paired = true;
        self.node.update_config(cfg).await.unwrap();
    }

    async fn trust(&self, other: &TestNode) {
        let peer = TrustedPeer {
            device_id: other.fp()[..16].to_string(),
            name: "peer".to_string(),
            os: OsKind::Linux,
            fingerprint: other.fp(),
            lan_ip: Some("127.0.0.1".to_string()),
            direct_ip: None,
            tailscale_ip: None,
            magic_dns: None,
            port: other.node.local_addr().port(),
            paired_at_ms: 0,
        };
        self.node
            .inner
            .update_peers(|store| store.upsert(peer))
            .await
            .unwrap();
    }

    fn fp(&self) -> String {
        self.node.identity().fingerprint.clone()
    }

    fn file(&self, folder: &str, name: &str, bytes: &[u8]) -> PathBuf {
        let folder = self.dir.join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for TestNode {
    fn drop(&mut self) {
        self.node.shutdown();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dropline-transfer-{label}-{}-{}",
        std::process::id(),
        unix_now_ms()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn paired(label: &str) -> (TestNode, TestNode) {
    let sender = TestNode::start(&format!("{label}-sender")).await;
    let receiver = TestNode::start(&format!("{label}-receiver")).await;
    sender.trust(&receiver).await;
    receiver.trust(&sender).await;
    (sender, receiver)
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

fn meta(name: &str, bytes: &[u8]) -> FileMeta {
    FileMeta {
        rel_path: name.to_string(),
        size: bytes.len() as u64,
        sha256: sha256_hex(bytes),
    }
}

async fn transfer_error(events: &mut broadcast::Receiver<NodeEvent>) -> String {
    tokio::time::timeout(WAIT, async {
        loop {
            if let NodeEvent::TransferUpdated(progress) = events.recv().await.unwrap()
                && progress.finished
            {
                return progress.error.expect("transfer should have failed");
            }
        }
    })
    .await
    .expect("receiver never reported the failure")
}

#[tokio::test]
async fn empty_large_and_same_named_files_all_arrive_intact() {
    let (sender, receiver) = paired("mixed").await;
    let large = pattern(20 * 1024 * 1024 + 7);
    let files = vec![
        sender.file("one", "photo.jpg", b"first"),
        sender.file("two", "photo.jpg", b"second"),
        sender.file("one", "empty.txt", b""),
        sender.file("one", "large.bin", &large),
    ];

    let saved = sender.node.send_files(&receiver.fp(), files).await.unwrap();

    let contents: Vec<_> = saved.iter().map(|p| std::fs::read(p).unwrap()).collect();
    assert_eq!(
        contents,
        [b"first".to_vec(), b"second".to_vec(), Vec::new(), large]
    );
    assert_eq!(
        names_in(&receiver.downloads()),
        ["empty.txt", "large.bin", "photo (2).jpg", "photo.jpg"]
    );
}

#[tokio::test]
async fn cancelling_a_transfer_stops_it_and_leaves_no_part_files() {
    let (sender, receiver) = paired("cancel").await;
    let mut events = sender.node.subscribe();
    let big = sender.file("out", "movie.bin", &pattern(8 * 1024 * 1024));
    let node = sender.node.clone();
    let fp = receiver.fp();
    let sending = tokio::spawn(async move { node.send_files(&fp, vec![big]).await });

    let transfer_id = tokio::time::timeout(WAIT, async {
        loop {
            if let NodeEvent::TransferUpdated(progress) = events.recv().await.unwrap() {
                return progress.transfer_id;
            }
        }
    })
    .await
    .expect("the transfer never started");

    assert!(sender.node.cancel_transfer(&transfer_id).await);
    let error = sending.await.unwrap().unwrap_err();
    assert!(error.contains("cancelled"), "{error}");

    // The receiver notices the dropped connection and removes whatever it staged.
    tokio::time::timeout(WAIT, async {
        while names_in(&receiver.downloads())
            .iter()
            .any(|name| name.ends_with(".part"))
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a .part file was left behind");
    assert_eq!(names_in(&receiver.downloads()), [""; 0]);
}

#[tokio::test]
async fn cut_connection_leaves_nothing_behind_and_is_reported() {
    let (sender, receiver) = paired("cut").await;
    let mut events = receiver.node.subscribe();
    let bytes = pattern(1024 * 1024);
    let (_, mut tls, _) = sender.node.connect_verified(&receiver.fp()).await.unwrap();
    let offer = Envelope::FileOffer {
        transfer_id: "cut".to_string(),
        files: vec![meta("movie.mkv", &bytes)],
        total_bytes: bytes.len() as u64,
        backup: false,
        batch: None,
        streamed_hashes: false,
    };
    write_envelope(&mut tls, &offer).await.unwrap();
    let reply = read_envelope(&mut tls).await.unwrap();
    assert!(matches!(reply, Envelope::FileAccept { accepted: true, .. }));
    tls.write_all(&bytes[..bytes.len() / 2]).await.unwrap();
    tls.flush().await.unwrap();
    drop(tls);

    assert!(!transfer_error(&mut events).await.is_empty());
    assert_eq!(names_in(&receiver.downloads()), [""; 0]);
}

#[tokio::test]
async fn sending_to_a_device_that_was_unpaired_is_reported_as_a_failed_transfer() {
    let (sender, receiver) = paired("unpaired").await;
    let file = sender.file("outbox", "note.txt", b"hello");
    sender
        .node
        .inner
        .update_peers(|store| {
            store.remove_by_fp(&receiver.fp());
        })
        .await
        .unwrap();
    let mut events = sender.node.subscribe();
    let result = sender.node.send_files(&receiver.fp(), vec![file]).await;
    assert_eq!(result, Err("peer not found".to_string()));
    assert_eq!(transfer_error(&mut events).await, "peer not found");
}

#[tokio::test]
async fn sender_is_told_why_the_receiver_could_not_save() {
    let (sender, receiver) = paired("unwritable").await;
    let blocker = receiver.file("", "not-a-folder", b"");
    receiver.save_into(blocker.join("downloads")).await;
    let mut events = receiver.node.subscribe();
    let file = sender.file("", "large.bin", &pattern(32 * 1024 * 1024));

    let error = sender
        .node
        .send_files(&receiver.fp(), vec![file])
        .await
        .unwrap_err();

    assert_eq!(error, transfer_error(&mut events).await);
    assert!(error.contains("create download dir"), "{error}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_devices_sending_the_same_names_never_overwrite_each_other() {
    const FILES: usize = 150;
    let (first, receiver) = paired("same-names").await;
    let second = TestNode::start("same-names-second").await;
    second.trust(&receiver).await;
    receiver.trust(&second).await;
    let files = |node: &TestNode, who: &str| -> Vec<PathBuf> {
        (0..FILES)
            .map(|i| node.file(&format!("{i}"), "note.txt", format!("{who} {i}").as_bytes()))
            .collect()
    };
    let (from_first, from_second) = (files(&first, "first"), files(&second, "second"));
    let fp = receiver.fp();

    let (a, b) = tokio::join!(
        first.node.send_files(&fp, from_first),
        second.node.send_files(&fp, from_second),
    );
    assert_eq!((a.unwrap().len(), b.unwrap().len()), (FILES, FILES));

    let mut received: Vec<_> = names_in(&receiver.downloads())
        .iter()
        .map(|name| std::fs::read_to_string(receiver.downloads().join(name)).unwrap())
        .collect();
    received.sort();
    received.dedup();
    assert_eq!(received.len(), FILES * 2);
}

#[tokio::test]
async fn transfers_with_the_same_id_do_not_share_a_temporary_file() {
    let (sender, receiver) = paired("same-id").await;
    let contents = [pattern(600_000), vec![7u8; 600_000]];
    let mut streams = Vec::new();
    for bytes in &contents {
        let (_, mut tls, _) = sender.node.connect_verified(&receiver.fp()).await.unwrap();
        let offer = Envelope::FileOffer {
            transfer_id: "same".to_string(),
            files: vec![meta("clip.mp4", bytes)],
            total_bytes: bytes.len() as u64,
            backup: false,
            batch: None,
            streamed_hashes: false,
        };
        write_envelope(&mut tls, &offer).await.unwrap();
        let reply = read_envelope(&mut tls).await.unwrap();
        assert!(matches!(reply, Envelope::FileAccept { accepted: true, .. }));
        tls.write_all(&bytes[..300_000]).await.unwrap();
        tls.flush().await.unwrap();
        streams.push(tls);
    }
    for (tls, bytes) in streams.iter_mut().zip(&contents) {
        tls.write_all(&bytes[300_000..]).await.unwrap();
        tls.flush().await.unwrap();
        let done = read_envelope(tls).await.unwrap();
        let Envelope::FileComplete {
            ok: true,
            saved_paths,
            ..
        } = done
        else {
            panic!("transfer failed: {done:?}");
        };
        assert!(
            std::fs::read(&saved_paths[0]).unwrap() == *bytes,
            "file contents were mixed up"
        );
    }
}

#[tokio::test]
async fn leftovers_from_a_crash_are_removed_but_active_files_are_kept() {
    let (sender, receiver) = paired("leftovers").await;
    let two_hours_ago = std::time::SystemTime::now() - Duration::from_secs(2 * 60 * 60);
    for name in [".dropline-1-1-0.part", "movie.part"] {
        let path = receiver.file("downloads", name, b"old");
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(two_hours_ago).unwrap();
    }
    receiver.file("downloads", ".dropline-2-1-0.part", b"active");
    let note = sender.file("out", "note.txt", b"hi");

    sender
        .node
        .send_files(&receiver.fp(), vec![note])
        .await
        .unwrap();

    let expected = [".dropline-2-1-0.part", "movie.part", "note.txt"];
    assert_eq!(names_in(&receiver.downloads()), expected);
}

#[tokio::test]
async fn unpaired_device_cannot_send_without_approval() {
    let (stranger, receiver) = (
        TestNode::start("stranger").await,
        TestNode::start("stranger-target").await,
    );
    stranger.trust(&receiver).await;
    let mut events = receiver.node.subscribe();
    let node = receiver.node.clone();
    let decline = tokio::spawn(async move {
        loop {
            if let NodeEvent::IncomingRequest(request) = events.recv().await.unwrap() {
                assert!(matches!(request.kind, PendingKind::FileOffer { .. }));
                node.respond_request(request.id, false).await;
                return;
            }
        }
    });
    let file = stranger.file("", "unwanted.exe", b"unwanted");

    let error = stranger
        .node
        .send_files(&receiver.fp(), vec![file])
        .await
        .unwrap_err();

    tokio::time::timeout(WAIT, decline).await.unwrap().unwrap();
    assert_eq!(error, "declined");
    assert_eq!(names_in(&receiver.downloads()), [""; 0]);
}

#[tokio::test]
async fn damaged_and_unsafe_files_are_not_saved() {
    let dir = temp_dir("damaged");
    let expected = meta("report.pdf", b"original");
    let outside = meta("../escape.txt", b"original");
    for (wanted, bytes) in [(&expected, &b"0riginal"[..]), (&outside, &b"original"[..])] {
        let mut wire = bytes;
        let saved = recv_file_stream(&mut wire, &dir, "t", 0, wanted, |_| {}).await;
        assert!(saved.is_err());
    }
    assert_eq!(names_in(&dir), [""; 0]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn full_disk_is_reported_and_leaves_nothing_behind() {
    let dir = temp_dir("full-disk");
    std::os::unix::fs::symlink("/dev/full", dir.join(".dropline-full-0.part")).unwrap();
    let bytes = pattern(1024 * 1024);
    let mut wire = bytes.as_slice();

    let error = recv_file_stream(&mut wire, &dir, "full", 0, &meta("a.bin", &bytes), |_| {})
        .await
        .unwrap_err();

    assert!(error.contains("No space left on device"), "{error}");
    assert_eq!(names_in(&dir), [""; 0]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn file_that_grows_while_sending_stays_within_its_announced_size() {
    let dir = temp_dir("growing");
    let path = dir.join("app.log");
    std::fs::write(&path, b"line 1\n").unwrap();
    let (size, _) = hash_file(&path).await.unwrap();
    std::fs::write(&path, b"line 1\nline 2\n").unwrap();
    let mut wire = Vec::new();

    send_file_stream(&mut wire, &path, size, |_| {})
        .await
        .unwrap();

    assert_eq!(wire, b"line 1\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn unpairing_a_device_cuts_off_its_access() {
    let (sender, receiver) = paired("unpair").await;
    receiver.node.unpair(&sender.fp()).await.unwrap();

    let note = sender.node.send_note(&receiver.fp(), "still there?").await;

    assert!(note.is_err());
    assert!(load_peers_from(&receiver.dir).unwrap().peers.is_empty());
}

async fn next_request(events: &mut broadcast::Receiver<NodeEvent>) -> PendingRequest {
    loop {
        if let NodeEvent::IncomingRequest(request) = events.recv().await.unwrap() {
            return request;
        }
    }
}

#[tokio::test]
async fn giving_up_on_pairing_takes_the_prompt_away() {
    let laptop = TestNode::start("giveup-laptop").await;
    let pc = TestNode::start("giveup-pc").await;
    let target = format!("127.0.0.1:{}", pc.node.local_addr().port());
    let mut on_pc = pc.node.subscribe();

    let node = laptop.node.clone();
    let attempt = tokio::spawn(async move { node.pair_target(&target).await });
    let request = tokio::time::timeout(WAIT, next_request(&mut on_pc)).await;
    let id = request.expect("the PC never asked").id;
    attempt.abort();
    tokio::time::timeout(WAIT, async {
        while !matches!(on_pc.recv().await.unwrap(), NodeEvent::RequestResolved(r) if r == id) {}
    })
    .await
    .expect("the prompt stayed on the PC");
    assert!(pc.node.inner.pending.lock().await.is_empty());
    assert!(pc.node.list_peers().await.iter().all(|p| !p.paired));
}

#[tokio::test]
async fn pairing_again_still_asks_the_other_device() {
    let laptop = TestNode::start("repair-laptop").await;
    let pc = TestNode::start("repair-pc").await;
    pc.trust(&laptop).await;
    let target = format!("127.0.0.1:{}", pc.node.local_addr().port());

    for accept in [false, true] {
        let mut on_pc = pc.node.subscribe();
        let mut on_laptop = laptop.node.subscribe();
        let asked = async {
            let request = next_request(&mut on_pc).await;
            assert!(matches!(request.kind, PendingKind::Pair));
            pc.node.respond_request(request.id, accept).await;
            if accept {
                let confirm = next_request(&mut on_laptop).await;
                assert_eq!(confirm.sas_code, request.sas_code);
                laptop.node.respond_request(confirm.id, true).await;
            }
        };
        let (paired, asked) = tokio::join!(
            laptop.node.pair_target(&target),
            tokio::time::timeout(WAIT, asked)
        );
        asked.expect("the PC never asked");
        assert_eq!(paired.is_ok(), accept);
    }
}

#[tokio::test]
async fn stranger_at_a_paired_address_receives_nothing() {
    let (sender, receiver) = paired("stranger").await;
    let stranger = TestNode::start("stranger-other").await;
    stranger.trust(&sender).await;
    let port = stranger.node.local_addr().port();
    sender
        .node
        .inner
        .update_peers(|store| store.peers[0].port = port)
        .await
        .unwrap();
    let file = sender.file("out", "secret.txt", b"secret");

    let result = sender.node.send_files(&receiver.fp(), vec![file]).await;

    assert!(result.is_err());
    assert!(names_in(&stranger.downloads()).is_empty());
}

#[tokio::test]
async fn unreachable_device_is_noticed_before_files_are_read() {
    let (sender, receiver) = paired("offline").await;
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    sender
        .node
        .inner
        .update_peers(|store| store.peers[0].port = port)
        .await
        .unwrap();
    let missing = sender.dir.join("missing.bin");

    let error = sender
        .node
        .send_files(&receiver.fp(), vec![missing.clone()])
        .await
        .unwrap_err();
    let reachable_error = {
        let (sender, receiver) = paired("online").await;
        sender
            .node
            .send_files(&receiver.fp(), vec![missing])
            .await
            .unwrap_err()
    };

    assert!(!error.contains("missing.bin"), "{error}");
    assert!(reachable_error.contains("missing.bin"), "{reachable_error}");
}

#[tokio::test]
async fn a_stuck_device_does_not_hold_up_the_clipboard_of_others() {
    let sender = TestNode::start("clipboard-sender").await;
    let mut listeners = Vec::new();
    let mut targets = Vec::new();
    for id in ["a", "b"] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer = TrustedPeer {
            device_id: id.repeat(16),
            name: id.to_string(),
            os: OsKind::Linux,
            fingerprint: id.repeat(64),
            lan_ip: Some("127.0.0.1".to_string()),
            direct_ip: None,
            tailscale_ip: None,
            magic_dns: None,
            port: listener.local_addr().unwrap().port(),
            paired_at_ms: 0,
        };
        targets.push(peer.fingerprint.clone());
        sender
            .node
            .inner
            .update_peers(|store| store.upsert(peer))
            .await
            .unwrap();
        listeners.push(listener);
    }
    let mut sends = tokio::task::JoinSet::new();

    background::send_clipboard_to_all(
        &sender.node,
        targets,
        crate::clipboard::ClipboardPayload::Text("hello".to_string()),
        true,
        true,
        &mut sends,
    );

    let mut open = Vec::new();
    for listener in &listeners {
        let connected = tokio::time::timeout(Duration::from_secs(2), listener.accept()).await;
        open.push(
            connected
                .expect("both devices are contacted at once")
                .unwrap(),
        );
    }
}

#[tokio::test]
async fn damaged_settings_and_peers_are_backed_up_before_being_replaced() {
    let (sender, receiver) = paired("damaged").await;
    for name in ["peers.json", "config.json"] {
        std::fs::write(sender.dir.join(name), "{ damaged").unwrap();
    }
    let restarted = DroplineNode::start(
        sender.dir.clone(),
        Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        false,
        false,
    )
    .await
    .unwrap();
    restarted.update_config(Config::default()).await.unwrap();
    restarted.shutdown();
    sender.trust(&receiver).await;

    let backups: Vec<_> = names_in(&sender.dir)
        .into_iter()
        .filter(|name| name.contains(".corrupt."))
        .collect();
    assert_eq!(backups.len(), 2, "{backups:?}");
    for name in backups {
        let kept = std::fs::read_to_string(sender.dir.join(name)).unwrap();
        assert_eq!(kept, "{ damaged");
    }
}

#[test]
fn macs_paired_with_an_older_version_stay_paired() {
    let dir = temp_dir("old-mac");
    let old = r#"{"peers":[{"device_id":"a","name":"Mac","os":"mac_os","fingerprint":"ab",
        "lan_ip":null,"tailscale_ip":null,"magic_dns":null,"port":1,"paired_at_ms":0}]}"#;
    std::fs::write(dir.join("peers.json"), old).unwrap();

    let peers = load_peers_from(&dir).unwrap().peers;

    assert_eq!(peers[0].os, OsKind::MacOs);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn only_this_computer_can_bring_up_the_window() {
    let (sender, receiver) = paired("show-window").await;
    let mut cfg = receiver.node.config().await;
    cfg.port = receiver.node.local_addr().port();
    receiver.node.update_config(cfg).await.unwrap();
    assert!(show_running_window(&receiver.dir).await.is_err());
    receiver.node.allow_showing_window();
    let mut events = receiver.node.subscribe();

    let (_, mut tls, _) = sender.node.connect_verified(&receiver.fp()).await.unwrap();
    write_envelope(&mut tls, &Envelope::ShowWindow)
        .await
        .unwrap();
    let refused = DroplineNode::expect_ack(&mut tls, "show").await;
    assert_eq!(refused.unwrap_err(), "no window to show");
    assert!(events.try_recv().is_err());

    show_running_window(&receiver.dir).await.unwrap();
    assert!(matches!(events.try_recv(), Ok(NodeEvent::ShowWindow)));
}

#[tokio::test]
async fn address_that_worked_is_kept_when_the_home_address_is_unreachable() {
    let (sender, receiver) = paired("vpn-address").await;
    let mut hello = sender.node.inner.our_hello().await;
    if let Envelope::Hello { lan_ip, .. } = &mut hello {
        *lan_ip = Some("192.0.2.1".to_string());
    }
    let (_, mut tls, _) = sender.node.connect_verified(&receiver.fp()).await.unwrap();
    write_envelope(&mut tls, &hello).await.unwrap();
    read_envelope(&mut tls).await.unwrap();
    tokio::time::timeout(WAIT, async {
        while load_peers_from(&receiver.dir).unwrap().peers[0]
            .direct_ip
            .is_none()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    let saved = load_peers_from(&receiver.dir).unwrap().peers.remove(0);
    let hosts: Vec<_> = saved.endpoints().into_iter().map(|e| e.host).collect();
    assert_eq!(hosts, ["192.0.2.1", "127.0.0.1"]);
    receiver.node.inner.discovered.write().await.clear();
    let file = receiver.file("out", "a.txt", b"hi");
    receiver
        .node
        .send_files(&sender.fp(), vec![file])
        .await
        .unwrap();
}

async fn back_up(from: &TestNode, to: &TestNode, name: &str, bytes: &[u8]) -> Envelope {
    back_up_batch(from, to, name, bytes, None).await
}

async fn back_up_batch(
    from: &TestNode,
    to: &TestNode,
    name: &str,
    bytes: &[u8],
    batch: Option<Batch>,
) -> Envelope {
    let (_, mut tls, _) = from.node.connect_verified(&to.fp()).await.unwrap();
    let offer = Envelope::FileOffer {
        transfer_id: "backup".to_string(),
        files: vec![meta(name, bytes)],
        total_bytes: bytes.len() as u64,
        backup: true,
        batch,
        streamed_hashes: false,
    };
    write_envelope(&mut tls, &offer).await.unwrap();
    let reply = read_envelope(&mut tls).await.unwrap();
    if !matches!(reply, Envelope::FileAccept { accepted: true, .. }) {
        return reply;
    }
    tls.write_all(bytes).await.unwrap();
    tls.flush().await.unwrap();
    read_envelope(&mut tls).await.unwrap()
}

#[tokio::test]
async fn repeated_backup_keeps_one_copy_and_never_overwrites() {
    let (phone, computer) = paired("backup").await;
    let name = "Photos/Pixel/2026-12/IMG_1.jpg";
    for bytes in [
        b"original",
        b"original",
        b"edited!!",
        b"edited!!",
        b"original",
    ] {
        let done = back_up(&phone, &computer, name, bytes).await;
        assert!(matches!(done, Envelope::FileComplete { ok: true, .. }));
    }

    let month = computer.downloads().join("Photos/Pixel/2026-12");
    assert_eq!(names_in(&month), ["IMG_1 (2).jpg", "IMG_1.jpg"]);
    assert_eq!(std::fs::read(month.join("IMG_1.jpg")).unwrap(), b"original");
    assert_eq!(
        std::fs::read(month.join("IMG_1 (2).jpg")).unwrap(),
        b"edited!!"
    );
}

#[tokio::test]
async fn backup_is_refused_when_files_need_approval() {
    let (phone, computer) = paired("backup-approval").await;
    let mut cfg = computer.node.config().await;
    cfg.auto_accept_paired = false;
    computer.node.update_config(cfg).await.unwrap();

    let reply = back_up(&phone, &computer, "Photos/a.jpg", b"x").await;

    let Envelope::FileAccept {
        accepted: false,
        reason: Some(reason),
        ..
    } = reply
    else {
        panic!("expected a refusal: {reply:?}");
    };
    assert!(reason.contains("Auto-accept"), "{reason}");
}

#[tokio::test]
async fn backup_uses_the_photo_folder_and_is_refused_while_it_is_missing() {
    let (phone, computer) = paired("photo-dir").await;
    let photos = computer.dir.join("drive");
    let mut cfg = computer.node.config().await;
    cfg.photo_dir = Some(photos.clone());
    computer.node.update_config(cfg).await.unwrap();
    let name = "Photos/Pixel/2026-12/a.jpg";

    let missing = back_up(&phone, &computer, name, b"x").await;
    assert!(
        matches!(&missing, Envelope::FileAccept { accepted: false, reason: Some(r), .. } if r.contains("missing")),
        "{missing:?}"
    );
    assert!(!photos.exists());

    std::fs::create_dir(&photos).unwrap();
    for _ in 0..2 {
        let done = back_up(&phone, &computer, name, b"x").await;
        assert!(matches!(done, Envelope::FileComplete { ok: true, .. }));
    }
    assert_eq!(names_in(&photos.join("Pixel/2026-12")), ["a.jpg"]);
    assert!(!computer.downloads().join("Photos").exists());
}

#[tokio::test]
async fn notes_links_and_clipboard_only_go_to_paired_devices() {
    let sender = TestNode::start("unpaired-sender").await;
    let nearby = TestNode::start("unpaired-nearby").await;
    sender
        .node
        .inner
        .record_live_peer(
            "id".to_string(),
            "Nearby".to_string(),
            OsKind::Linux,
            nearby.fp(),
            PeerEndpoint {
                host: "127.0.0.1".to_string(),
                port: nearby.node.local_addr().port(),
                kind: LinkKind::Lan,
            },
        )
        .await;

    let errors = [
        sender.node.send_note(&nearby.fp(), "hi").await.unwrap_err(),
        sender
            .node
            .send_url(&nearby.fp(), "https://example.com")
            .await
            .unwrap_err(),
        sender
            .node
            .send_clipboard(
                &nearby.fp(),
                &crate::clipboard::ClipboardPayload::Text("hi".to_string()),
            )
            .await
            .unwrap_err(),
    ];

    for error in &errors {
        assert_eq!(error, "pair with this device first");
    }
}

#[tokio::test]
async fn paired_devices_win_when_a_name_matches_several() {
    let node = TestNode::start("find-peer").await;
    let peer = |id: &str, name: &str| TrustedPeer {
        device_id: id.repeat(16),
        name: name.to_string(),
        os: OsKind::Linux,
        fingerprint: id.repeat(64),
        lan_ip: None,
        direct_ip: None,
        tailscale_ip: None,
        magic_dns: None,
        port: 1,
        paired_at_ms: 0,
    };
    node.node
        .inner
        .update_peers(|store| {
            store.upsert(peer("a", "Office laptop"));
            store.upsert(peer("b", "Laptop"));
        })
        .await
        .unwrap();
    for (id, name) in [("c", "Laptop"), ("d", "Tablet")] {
        node.node
            .inner
            .record_live_peer(
                id.repeat(16),
                name.to_string(),
                OsKind::Linux,
                id.repeat(64),
                PeerEndpoint {
                    host: "127.0.0.1".to_string(),
                    port: 1,
                    kind: LinkKind::Lan,
                },
            )
            .await;
    }

    let laptop = node.node.find_peer("laptop").await.unwrap();
    let office = node.node.find_peer("office").await.unwrap();
    let tablet = node.node.find_peer("tablet").await.unwrap();

    assert_eq!(laptop.fingerprint, "b".repeat(64));
    assert_eq!(office.fingerprint, "a".repeat(64));
    assert_eq!(tablet.fingerprint, "d".repeat(64));
}

#[tokio::test]
async fn devices_are_told_the_port_that_is_really_open() {
    let node = TestNode::start("port").await;
    let open = node.node.local_addr().port();
    let mut cfg = node.node.config().await;
    cfg.port = open;
    assert!(!node.node.update_config(cfg.clone()).await.unwrap());
    let configured = if open == 1 { 2 } else { 1 };
    cfg.port = configured;
    assert!(node.node.update_config(cfg).await.unwrap());

    let uri = crate::identity::PairingInfo::from_uri(&node.node.pairing_uri().await).unwrap();
    assert_eq!(uri.port, open);
    let Envelope::Hello { port, .. } = node.node.inner.our_hello().await else {
        panic!("not a hello");
    };
    assert_eq!(port, open);

    let cli = DroplineNode::start(
        node.dir.clone(),
        Some(SocketAddr::from(([0, 0, 0, 0], 0))),
        false,
        false,
    )
    .await
    .unwrap();
    assert_eq!(cli.inner.advertised_port, configured);
    cli.shutdown();
}

#[tokio::test]
async fn old_copies_and_received_images_are_not_sent_by_polling() {
    let computer = TestNode::start("stale-clipboard").await;
    let nearby = TestNode::start("stale-clipboard-peer").await;
    computer.trust(&nearby).await;
    let state = &computer.node.inner;
    let copied = |text: &str| {
        let payload = crate::clipboard::ClipboardPayload::Text(text.to_string());
        std::future::ready(Some(payload))
    };
    let mut sends = tokio::task::JoinSet::new();
    let mut stale = false;

    background::poll_clipboard(state, &mut sends, &mut stale, copied("old")).await;
    let endpoint = PeerEndpoint {
        host: "127.0.0.1".to_string(),
        port: 1,
        kind: LinkKind::Lan,
    };
    state
        .record_live_peer(
            "id".to_string(),
            "peer".to_string(),
            OsKind::Linux,
            nearby.fp(),
            endpoint,
        )
        .await;
    background::poll_clipboard(state, &mut sends, &mut stale, copied("old")).await;
    background::poll_clipboard(state, &mut sends, &mut stale, copied("old")).await;
    assert!(sends.is_empty());

    tokio::time::sleep(Duration::from_millis(260)).await;
    background::poll_clipboard(state, &mut sends, &mut stale, copied("new")).await;
    assert_eq!(sends.len(), 1);

    let image = |bytes: &[u8]| {
        let payload = crate::clipboard::ClipboardPayload::ImagePng(bytes.to_vec());
        std::future::ready(Some(payload))
    };
    sends = tokio::task::JoinSet::new();
    state.clipboard_guard.lock().await.received_image = true;
    for _ in 0..2 {
        background::poll_clipboard(state, &mut sends, &mut stale, image(b"encoded again")).await;
        tokio::time::sleep(Duration::from_millis(260)).await;
    }
    assert!(sends.is_empty(), "echo of a received image");
    background::poll_clipboard(state, &mut sends, &mut stale, image(b"copied here")).await;
    assert_eq!(sends.len(), 1);

    sends = tokio::task::JoinSet::new();
    state.clipboard_guard.lock().await.received_image = true;
    background::poll_clipboard(state, &mut sends, &mut stale, copied("text")).await;
    assert_eq!(sends.len(), 1);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn watching_is_unsupported_only_when_nothing_was_ever_printed() {
    let node = TestNode::start("watch").await;
    let mut sends = tokio::task::JoinSet::new();
    for (program, supported) in [("echo", true), ("true", false), ("no-such-program", false)] {
        let printed =
            background::watch_wayland_clipboard(program, &node.node.inner, &mut sends).await;
        assert_eq!(printed, supported, "{program}");
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn photo_that_cannot_be_synced_to_disk_is_removed_and_reported() {
    let dir = temp_dir("sync");
    let saved = dir.join("a.jpg");
    std::os::unix::fs::symlink("/dev/null", &saved).unwrap();

    let error = crate::protocol::keep_one_copy(&dir, &meta("a.jpg", b"x"), saved)
        .await
        .unwrap_err();

    assert!(error.contains("to disk"), "{error}");
    assert_eq!(names_in(&dir), [""; 0]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn received_files_are_offered_for_opening() {
    let (sender, receiver) = paired("open").await;
    let mut events = receiver.node.subscribe();
    let single = sender.file("out", "report.txt", b"report");

    sender
        .node
        .send_files(&receiver.fp(), vec![single])
        .await
        .unwrap();

    let (saved, item) = tokio::time::timeout(WAIT, async {
        let (mut saved, mut item): (Option<Vec<PathBuf>>, Option<ActivityItem>) = (None, None);
        while saved.is_none() || item.is_none() {
            match events.recv().await.unwrap() {
                NodeEvent::TransferUpdated(progress) if progress.finished => {
                    saved = Some(progress.saved);
                }
                NodeEvent::ActivityAdded(entry) if entry.kind == ActivityKind::FileReceived => {
                    item = Some(entry);
                }
                _ => {}
            }
        }
        (saved.unwrap(), item.unwrap())
    })
    .await
    .expect("receiver never reported the finished transfer");

    assert_eq!(saved.len(), 1);
    assert!(saved[0].is_file());
    assert_eq!(item.paths, saved);

    let two = vec![
        sender.file("out", "a.txt", b"a"),
        sender.file("out", "b.txt", b"b"),
    ];
    sender.node.send_files(&receiver.fp(), two).await.unwrap();

    let paths = tokio::time::timeout(WAIT, async {
        loop {
            if let NodeEvent::ActivityAdded(entry) = events.recv().await.unwrap()
                && entry.kind == ActivityKind::FileReceived
            {
                return entry.paths;
            }
        }
    })
    .await
    .expect("receiver never reported the second transfer");

    assert_eq!(paths.len(), 2);
}

#[tokio::test]
async fn a_backup_batch_reports_its_place_in_the_whole_backup() {
    let (phone, computer) = paired("batch").await;
    let mut events = computer.node.subscribe();
    for number in 1..=2 {
        let batch = Some(Batch { number, total: 2 });
        let name = format!("Photos/{number}.jpg");
        let done = back_up_batch(&phone, &computer, &name, b"x", batch).await;
        assert!(matches!(done, Envelope::FileComplete { ok: true, .. }));
    }

    let mut seen = Vec::new();
    while seen.last() != Some(&(2, true)) {
        if let NodeEvent::TransferUpdated(progress) = events.recv().await.unwrap() {
            assert_eq!(progress.files_total, 2);
            assert_eq!(progress.is_over(), progress.files_done == 2);
            seen.push((progress.files_done, progress.finished));
        }
    }
    assert_eq!(seen, [(0, false), (1, true), (1, false), (2, true)]);
}

#[tokio::test]
async fn a_transfer_reports_the_whole_and_the_current_file() {
    let (sender, receiver) = paired("both-bars").await;
    let mut events = receiver.node.subscribe();
    let files = ["a.bin", "b.bin"].map(|name| sender.file("out", name, &pattern(512 * 1024)));
    sender
        .node
        .send_files(&receiver.fp(), files.to_vec())
        .await
        .unwrap();

    loop {
        let NodeEvent::TransferUpdated(progress) = events.recv().await.unwrap() else {
            continue;
        };
        if progress.finished {
            break assert_eq!(progress.fraction(), 1.0);
        }
        let before = progress.files_done as u64 * 512 * 1024;
        assert_eq!(progress.bytes_done, before + progress.file_bytes_done);
        assert_eq!(progress.file_bytes_total, 512 * 1024);
    }
}

#[tokio::test]
async fn tampered_streamed_digests_are_rejected_and_leave_no_files_behind() {
    let (sender, receiver) = paired("tampered").await;
    let payload: &[u8] = b"top secret payload";
    let (_, mut tls, _) = sender.node.connect_verified(&receiver.fp()).await.unwrap();
    let offer = Envelope::FileOffer {
        transfer_id: "tampered".to_string(),
        files: vec![FileMeta {
            rel_path: "secret.bin".to_string(),
            size: payload.len() as u64,
            sha256: String::new(),
        }],
        total_bytes: payload.len() as u64,
        backup: false,
        batch: None,
        streamed_hashes: true,
    };
    write_envelope(&mut tls, &offer).await.unwrap();
    let reply = read_envelope(&mut tls).await.unwrap();
    let Envelope::FileAccept {
        accepted: true,
        streamed_hashes: true,
        ..
    } = reply
    else {
        panic!("the streamed offer was not accepted: {reply:?}");
    };
    tls.write_all(payload).await.unwrap();
    tls.flush().await.unwrap();
    let digests = Envelope::FileDigests {
        transfer_id: "tampered".to_string(),
        hashes: vec!["0".repeat(64)],
    };
    write_envelope(&mut tls, &digests).await.unwrap();
    let done = read_envelope(&mut tls).await.unwrap();

    let Envelope::FileComplete {
        ok: false,
        saved_paths,
        ..
    } = done
    else {
        panic!("tampered digests were accepted: {done:?}");
    };
    assert!(saved_paths.is_empty(), "{saved_paths:?}");
    assert_eq!(names_in(&receiver.downloads()), [""; 0]);
}

#[tokio::test]
async fn save_to_custom_folder_writes_outside_default_dir() {
    let (sender, receiver) = paired("save-to").await;
    let mut cfg = receiver.node.config().await;
    cfg.auto_accept_paired = false;
    receiver.node.update_config(cfg).await.unwrap();
    let custom_dir = receiver.dir.join("picked-by-hand");
    std::fs::create_dir_all(&custom_dir).unwrap();
    let mut events = receiver.node.subscribe();
    let node = receiver.node.clone();
    let dest = custom_dir.clone();
    let save_to_custom = tokio::spawn(async move {
        loop {
            if let NodeEvent::IncomingRequest(request) = events.recv().await.unwrap() {
                assert!(matches!(request.kind, PendingKind::FileOffer { .. }));
                node.respond_request_to(request.id, dest).await;
                return;
            }
        }
    });
    let bytes = pattern(64 * 1024);
    let file = sender.file("out", "report.pdf", &bytes);

    let saved = sender
        .node
        .send_files(&receiver.fp(), vec![file])
        .await
        .unwrap();

    tokio::time::timeout(WAIT, save_to_custom)
        .await
        .unwrap()
        .unwrap();
    let expected = custom_dir.join("report.pdf");
    assert_eq!(saved, std::slice::from_ref(&expected));
    assert_eq!(std::fs::read(&expected).unwrap(), bytes);
    assert!(names_in(&receiver.downloads()).is_empty());
}

#[tokio::test]
async fn legacy_offer_without_streamed_hashes_is_still_accepted() {
    let (sender, receiver) = paired("legacy").await;
    let payload: &[u8] = b"hello legacy";
    let (_, mut tls, _) = sender.node.connect_verified(&receiver.fp()).await.unwrap();
    let offer = Envelope::FileOffer {
        transfer_id: "legacy".to_string(),
        files: vec![meta("legacy.txt", payload)],
        total_bytes: payload.len() as u64,
        backup: false,
        batch: None,
        streamed_hashes: false,
    };
    write_envelope(&mut tls, &offer).await.unwrap();
    let reply = read_envelope(&mut tls).await.unwrap();
    let Envelope::FileAccept {
        accepted: true,
        streamed_hashes: false,
        ..
    } = reply
    else {
        panic!("the legacy offer was not accepted as before: {reply:?}");
    };
    tls.write_all(payload).await.unwrap();
    tls.flush().await.unwrap();
    let done = read_envelope(&mut tls).await.unwrap();

    assert!(matches!(done, Envelope::FileComplete { ok: true, .. }));
    let saved = std::fs::read(receiver.downloads().join("legacy.txt")).unwrap();
    assert_eq!(saved, payload);
}

impl TestNode {
    /// Report `other` as reachable at `host`.
    async fn found(&self, other: &TestNode, host: &str, kind: LinkKind) {
        let endpoint = PeerEndpoint {
            host: host.to_string(),
            port: other.node.local_addr().port(),
            kind,
        };
        self.node
            .inner
            .record_live_peer(
                "id".to_string(),
                "peer".to_string(),
                OsKind::Linux,
                other.fp(),
                endpoint,
            )
            .await;
    }

    /// Trust `other` at a home address that no longer answers.
    async fn trust_away_from_home(&self, other: &TestNode) {
        self.trust(other).await;
        self.node
            .inner
            .update_peers(|store| store.peers[0].lan_ip = Some("192.0.2.1".to_string()))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn images_stay_off_tailscale_when_only_the_lan_address_is_dead() {
    let sender = TestNode::start("image-sender").await;
    let receiver = TestNode::start("image-receiver").await;
    sender.trust_away_from_home(&receiver).await;
    receiver.trust(&sender).await;
    sender
        .found(&receiver, "127.0.0.1", LinkKind::Tailscale)
        .await;
    let state = &sender.node.inner;
    let image = crate::clipboard::ClipboardPayload::ImagePng(b"not a real picture".to_vec());
    let hash = image.sha256_hex();
    let mut sends = tokio::task::JoinSet::new();

    let read = std::future::ready(Some(image));
    background::poll_clipboard(state, &mut sends, &mut false, read).await;
    assert_eq!(sends.len(), 1);
    while sends.join_next().await.is_some() {}

    let mut guard = receiver.node.inner.clipboard_guard.lock().await;
    assert!(guard.should_broadcast(&hash), "the image arrived");
    drop(guard);

    background::probe_trusted(state, &state.our_hello().await).await;
    let peer = sender.node.list_peers().await.remove(0);
    assert_eq!(peer.primary_link(), Some(LinkKind::Tailscale));
    assert!(peer.primary_host().unwrap().starts_with("127.0.0.1:"));
}

#[tokio::test]
async fn old_lan_addresses_do_not_pile_up_before_tailscale() {
    let sender = TestNode::start("roaming-sender").await;
    let receiver = TestNode::start("roaming-receiver").await;
    sender.trust_away_from_home(&receiver).await;
    sender
        .found(&receiver, "127.0.0.1", LinkKind::Tailscale)
        .await;
    for last in 2..8 {
        let host = format!("192.0.2.{last}");
        sender.found(&receiver, &host, LinkKind::Lan).await;
    }

    let peer = sender.node.list_peers().await.remove(0);
    let hosts: Vec<_> = peer.endpoints.iter().map(|e| e.host.as_str()).collect();
    assert_eq!(hosts, ["192.0.2.1", "192.0.2.7", "192.0.2.6", "127.0.0.1"]);

    let started = std::time::Instant::now();
    let (_, _, link) = sender.node.connect_paired(&receiver.fp()).await.unwrap();
    assert_eq!(link, LinkKind::Tailscale);
    assert!(started.elapsed() < Duration::from_millis(2500));
}

#[tokio::test]
async fn our_tailscale_address_is_dropped_after_two_missing_answers() {
    let node = TestNode::start("tailscale-gone").await;
    let state = &node.node.inner;
    let status = crate::discovery::TailscaleSelf {
        ip: Some("100.64.0.9".to_string()),
        magic_dns: None,
        online: true,
    };
    let mut missed = false;
    background::remember_tailscale(state, Some((status, Vec::new())), &mut missed).await;
    background::remember_tailscale(state, None, &mut missed).await;
    assert!(node.node.pairing_uri().await.contains("100.64.0.9"));

    let mut events = node.node.subscribe();
    background::remember_tailscale(state, None, &mut missed).await;
    assert!(!node.node.pairing_uri().await.contains("100.64.0.9"));
    assert!(matches!(
        events.try_recv(),
        Ok(NodeEvent::TailscaleUpdated(None))
    ));
}

#[tokio::test]
async fn silent_unpaired_devices_go_offline_unless_mdns_lists_them() {
    let node = TestNode::start("silent").await;
    let gone = TestNode::start("silent-gone").await;
    let listed = TestNode::start("silent-listed").await;
    let fresh = TestNode::start("silent-fresh").await;
    for other in [&gone, &listed, &fresh] {
        node.found(other, "127.0.0.1", LinkKind::Tailscale).await;
    }
    for other in [&gone, &listed] {
        let mut live = node.node.inner.discovered.write().await;
        live.get_mut(&other.fp()).unwrap().last_seen_ms = 0;
    }

    let advertised = HashMap::from([("listed".to_string(), listed.fp())]);
    background::mark_silent_peers_offline(&node.node.inner, &advertised).await;

    for peer in node.node.list_peers().await {
        assert_eq!(peer.online, peer.fingerprint != gone.fp());
    }
}

#[tokio::test]
async fn text_that_failed_to_send_is_sent_when_copied_again() {
    let sender = TestNode::start("resend").await;
    let away = TestNode::start("resend-away").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    sender.trust(&away).await;
    sender
        .node
        .inner
        .update_peers(|store| store.peers[0].port = listener.local_addr().unwrap().port())
        .await
        .unwrap();
    let text = || crate::clipboard::ClipboardPayload::Text("again".to_string());
    let peers = sender.node.list_peers().await;
    let mut sends = tokio::task::JoinSet::new();

    for _ in 0..2 {
        background::broadcast_clipboard(
            &sender.node.inner,
            &mut sends,
            (sender.node.config().await, peers.clone()),
            text(),
            true,
        )
        .await;
        assert_eq!(sends.len(), 1);
        drop(listener.accept().await.unwrap());
        while sends.join_next().await.is_some() {}
    }

    let receivers = (sender.node.config().await, peers);
    background::broadcast_clipboard(&sender.node.inner, &mut sends, receivers, text(), false).await;
    for _ in 0..2 {
        let retried = tokio::time::timeout(WAIT, listener.accept()).await;
        drop(retried.expect("polling tries twice").unwrap());
    }
    while sends.join_next().await.is_some() {}
    let guard = sender.node.inner.clipboard_guard.lock().await;
    assert!(guard.is_latest(&text().sha256_hex()));
}

#[tokio::test]
async fn slow_folder_scan_drops_idle_connection_and_reconnects() {
    let (sender, receiver) = paired("slow-scan").await;
    let (_, tls, link) = sender.node.connect_verified(&receiver.fp()).await.unwrap();
    let sample = sender.file("out", "slow.txt", b"hello");
    let slow = async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        Ok((
            vec![(
                sample,
                FileMeta {
                    rel_path: "slow.txt".to_string(),
                    size: 5,
                    sha256: String::new(),
                },
            )],
            5u64,
        ))
    };
    let (mut fresh_tls, _, entries, total) = sender
        .node
        .scan_future_with_connection(&receiver.fp(), tls, link, slow, Duration::from_millis(30))
        .await
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(total, 5);
    write_envelope(&mut fresh_tls, &Envelope::Ping)
        .await
        .unwrap();
    assert_eq!(read_envelope(&mut fresh_tls).await.unwrap(), Envelope::Pong);
}

#[tokio::test]
async fn cancelling_file_offer_before_approval_clears_prompt_and_allows_resending() {
    let (sender, receiver) = paired("cancel-offer").await;
    let mut cfg = receiver.node.config().await;
    cfg.auto_accept_paired = false;
    receiver.node.update_config(cfg).await.unwrap();
    let mut events = receiver.node.subscribe();

    let first = sender.file("out", "wrong.txt", b"wrong");
    let node = sender.node.clone();
    let fp = receiver.fp();
    let attempt = tokio::spawn(async move { node.send_files(&fp, vec![first]).await });

    let request = tokio::time::timeout(WAIT, next_request(&mut events))
        .await
        .expect("receiver never showed the file offer prompt");
    assert!(matches!(request.kind, PendingKind::FileOffer { .. }));

    attempt.abort();
    tokio::time::timeout(WAIT, async {
        while !matches!(events.recv().await.unwrap(), NodeEvent::RequestResolved(id) if id == request.id)
        {}
    })
    .await
    .expect("file offer prompt stayed up after sender cancelled");
    assert!(receiver.node.inner.pending.lock().await.is_empty());

    // Immediately sending a second file must succeed without waiting 2 minutes.
    let recv_node = receiver.node.clone();
    let accept = tokio::spawn(async move {
        let req = next_request(&mut events).await;
        recv_node.respond_request(req.id, true).await;
    });
    let second = sender.file("out", "right.txt", b"right");
    let saved = sender
        .node
        .send_files(&receiver.fp(), vec![second])
        .await
        .unwrap();
    tokio::time::timeout(WAIT, accept).await.unwrap().unwrap();
    assert_eq!(std::fs::read(&saved[0]).unwrap(), b"right");
}

#[tokio::test]
async fn cancelling_on_receiver_removes_staged_part_files_immediately() {
    let (sender, receiver) = paired("recv-cancel").await;
    let mut events = receiver.node.subscribe();
    let (_, mut tls, _) = sender.node.connect_verified(&receiver.fp()).await.unwrap();
    let first = pattern(256 * 1024);
    let second = pattern(512 * 1024);
    let offer = Envelope::FileOffer {
        transfer_id: "recv-cancel-tx".to_string(),
        files: vec![
            FileMeta {
                rel_path: "a.bin".to_string(),
                size: first.len() as u64,
                sha256: String::new(),
            },
            FileMeta {
                rel_path: "b.bin".to_string(),
                size: second.len() as u64,
                sha256: String::new(),
            },
        ],
        total_bytes: (first.len() + second.len()) as u64,
        backup: false,
        batch: None,
        streamed_hashes: true,
    };
    write_envelope(&mut tls, &offer).await.unwrap();
    let reply = read_envelope(&mut tls).await.unwrap();
    assert!(matches!(
        reply,
        Envelope::FileAccept {
            accepted: true,
            streamed_hashes: true,
            ..
        }
    ));

    // Finish the first file and half of the second so both finished and in-progress .part files exist.
    tls.write_all(&first).await.unwrap();
    tls.write_all(&second[..second.len() / 2]).await.unwrap();
    tls.flush().await.unwrap();

    tokio::time::timeout(WAIT, async {
        while names_in(&receiver.downloads())
            .iter()
            .filter(|n| n.ends_with(".part"))
            .count()
            < 2
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("receiver never wrote both .part files");

    assert!(receiver.node.cancel_transfer("recv-cancel-tx").await);
    let err = transfer_error(&mut events).await;
    assert!(err.contains("cancelled"), "{err}");
    assert_eq!(names_in(&receiver.downloads()), [""; 0]);
}

#[tokio::test]
async fn long_cyrillic_filename_and_collision_are_saved_without_failing_folder() {
    let (sender, receiver) = paired("long-cyrillic").await;
    let long_name = format!("{}.txt", "ж".repeat(135));
    assert!(long_name.len() > 255);

    for round in 0..2 {
        let (_, mut tls, _) = sender.node.connect_verified(&receiver.fp()).await.unwrap();
        let a = b"alpha";
        let b = format!("beta-{round}").into_bytes();
        let offer = Envelope::FileOffer {
            transfer_id: format!("long-{round}"),
            files: vec![
                FileMeta {
                    rel_path: "first.txt".to_string(),
                    size: a.len() as u64,
                    sha256: String::new(),
                },
                FileMeta {
                    rel_path: long_name.clone(),
                    size: b.len() as u64,
                    sha256: String::new(),
                },
            ],
            total_bytes: (a.len() + b.len()) as u64,
            backup: false,
            batch: None,
            streamed_hashes: true,
        };
        write_envelope(&mut tls, &offer).await.unwrap();
        let reply = read_envelope(&mut tls).await.unwrap();
        assert!(matches!(reply, Envelope::FileAccept { accepted: true, .. }));
        tls.write_all(a).await.unwrap();
        tls.write_all(&b).await.unwrap();
        tls.flush().await.unwrap();
        write_envelope(
            &mut tls,
            &Envelope::FileDigests {
                transfer_id: format!("long-{round}"),
                hashes: vec![sha256_hex(a), sha256_hex(&b)],
            },
        )
        .await
        .unwrap();
        let done = read_envelope(&mut tls).await.unwrap();
        let Envelope::FileComplete {
            ok: true,
            saved_paths,
            ..
        } = done
        else {
            panic!("long filename transfer failed: {done:?}");
        };
        assert_eq!(saved_paths.len(), 2);
        assert_eq!(std::fs::read(&saved_paths[1]).unwrap(), b);
    }
    assert_eq!(names_in(&receiver.downloads()).len(), 4);
}

#[tokio::test]
async fn turning_off_clipboard_sync_refuses_incoming_clipboard_pushes() {
    let (sender, receiver) = paired("clip-off").await;
    let mut cfg = receiver.node.config().await;
    cfg.sync_clipboard = false;
    receiver.node.update_config(cfg).await.unwrap();
    let mut events = receiver.node.subscribe();

    let payload = crate::clipboard::ClipboardPayload::Text("should not overwrite".to_string());
    let err = sender
        .node
        .send_clipboard(&receiver.fp(), &payload)
        .await
        .unwrap_err();
    assert!(err.contains("turned off"), "{err}");
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn long_running_transfer_parts_survive_abandoned_cleanup() {
    let (sender, receiver) = paired("long-part").await;
    let downloads = receiver.downloads();
    std::fs::create_dir_all(&downloads).unwrap();
    let lock = crate::protocol::TransferPartLock::acquire(&downloads, "live-42")
        .await
        .expect("acquire part lock");
    let part = receiver.file("downloads", ".dropline-live-42-0.part", b"first file");
    let two_hours_ago = std::time::SystemTime::now() - Duration::from_secs(2 * 60 * 60);
    std::fs::File::options()
        .write(true)
        .open(&part)
        .unwrap()
        .set_modified(two_hours_ago)
        .unwrap();

    // Another transfer into the same folder must not delete the locked 2-hour-old .part file.
    let note = sender.file("out", "note.txt", b"hi");
    sender
        .node
        .send_files(&receiver.fp(), vec![note])
        .await
        .unwrap();
    assert!(part.exists(), "active transfer's .part file was deleted");

    // Once the transfer lock is gone, abandoned cleanup removes it.
    drop(lock);
    crate::protocol::remove_abandoned_parts(&downloads).await;
    assert!(!part.exists(), "abandoned .part file was not removed");
}

#[test]
fn oversized_file_complete_falls_back_to_empty_saved_paths() {
    let long_prefix = PathBuf::from("/home/user/very-long-download-directory/".repeat(4));
    let saved: Vec<PathBuf> = (0..30_000)
        .map(|i| long_prefix.join(format!("folder/item-{i:06}.bin")))
        .collect();
    let envelope = server::build_file_complete_envelope("tx-big".to_string(), &saved);
    let Envelope::FileComplete {
        ok, saved_paths, ..
    } = &envelope
    else {
        panic!("expected FileComplete");
    };
    assert!(*ok);
    assert!(saved_paths.is_empty());
    let encoded = serde_json::to_vec(&envelope).unwrap();
    assert!(encoded.len() <= crate::MAX_TRUSTED_ENVELOPE_BYTES);
}

#[tokio::test]
async fn startup_cleanup_scans_photo_and_recent_dirs_and_stop_cleans_active_parts() {
    let dir = temp_dir("startup-cleanup");
    let downloads = dir.join("downloads");
    let photos = dir.join("photos");
    let save_to = dir.join("videos");
    for folder in [&downloads, &photos, &save_to] {
        std::fs::create_dir_all(folder).unwrap();
        // Simulate a crashed process whose lock file is unlocked even though the part is fresh.
        std::fs::write(folder.join(".dropline-77-1.lock"), b"").unwrap();
        std::fs::write(folder.join(".dropline-77-1-0.part"), b"partial").unwrap();
    }
    let mut cfg = Config {
        download_dir: downloads.clone(),
        photo_dir: Some(photos.clone()),
        ..Config::default()
    };
    cfg.record_recent_save_dir(save_to.clone());
    crate::config::save_config_to(&dir, &cfg).unwrap();

    let node = DroplineNode::start(
        dir.clone(),
        Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        false,
        false,
    )
    .await
    .unwrap();

    tokio::time::timeout(WAIT, async {
        while [&downloads, &photos, &save_to]
            .iter()
            .any(|folder| !names_in(folder).is_empty())
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("crashed .part/.lock files were not cleaned across all dirs");
    node.stop().await;
    let _ = std::fs::remove_dir_all(&dir);

    // Clean shutdown during an active receive into a custom Save-to folder removes its .part file.
    let (sender, receiver) = paired("stop-cleanup").await;
    let custom_dir = receiver.dir.join("save-here");
    std::fs::create_dir_all(&custom_dir).unwrap();
    let mut cfg = receiver.node.config().await;
    cfg.auto_accept_paired = false;
    receiver.node.update_config(cfg).await.unwrap();
    let mut events = receiver.node.subscribe();
    let recv_node = receiver.node.clone();
    let dest = custom_dir.clone();
    let accept = tokio::spawn(async move {
        let req = next_request(&mut events).await;
        recv_node.respond_request_to(req.id, dest).await;
    });

    let (_, mut tls, _) = sender.node.connect_verified(&receiver.fp()).await.unwrap();
    let chunk = pattern(128 * 1024);
    write_envelope(
        &mut tls,
        &Envelope::FileOffer {
            transfer_id: "stop-tx".to_string(),
            files: vec![FileMeta {
                rel_path: "video.mkv".to_string(),
                size: (chunk.len() * 4) as u64,
                sha256: String::new(),
            }],
            total_bytes: (chunk.len() * 4) as u64,
            backup: false,
            batch: None,
            streamed_hashes: true,
        },
    )
    .await
    .unwrap();
    tokio::time::timeout(WAIT, accept).await.unwrap().unwrap();
    let reply = read_envelope(&mut tls).await.unwrap();
    assert!(matches!(reply, Envelope::FileAccept { accepted: true, .. }));
    tls.write_all(&chunk).await.unwrap();
    tls.flush().await.unwrap();

    tokio::time::timeout(WAIT, async {
        while !names_in(&custom_dir).iter().any(|n| n.ends_with(".part")) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("custom dir never received .part file");

    receiver.node.stop().await;
    assert_eq!(names_in(&custom_dir), [""; 0]);
}

#[tokio::test]
async fn pairing_over_tailscale_without_lan_ip_does_not_save_lan_ip() {
    let initiator = TestNode::start("ts-pair-init").await;
    let responder = TestNode::start("ts-pair-resp").await;
    let mut events = responder.node.subscribe();
    let resp_node = responder.node.clone();
    let accept = tokio::spawn(async move {
        let req = next_request(&mut events).await;
        resp_node.respond_request(req.id, true).await;
    });

    let (mut tls, _, _) = connect_to_endpoints(
        &[PeerEndpoint {
            host: "127.0.0.1".to_string(),
            port: responder.node.local_addr().port(),
            kind: LinkKind::Direct,
        }],
        initiator.node.inner.client_cfg.clone(),
        None,
    )
    .await
    .unwrap();
    let nonce = crate::identity::random_nonce().unwrap();
    let commit = crate::identity::pair_commitment(&initiator.fp(), &responder.fp(), &nonce);
    write_envelope(
        &mut tls,
        &Envelope::PairRequest {
            name: "Road Laptop".to_string(),
            os: OsKind::Linux,
            port: initiator.node.local_addr().port(),
            lan_ip: None,
            tailscale_ip: Some("100.64.0.42".to_string()),
            magic_dns: None,
            commitment: Some(commit),
        },
    )
    .await
    .unwrap();
    let Envelope::PairNonce { .. } = read_envelope(&mut tls).await.unwrap() else {
        panic!("expected PairNonce");
    };
    write_envelope(&mut tls, &Envelope::PairNonce { nonce })
        .await
        .unwrap();
    tokio::time::timeout(WAIT, accept).await.unwrap().unwrap();
    let Envelope::PairResponse { accepted: true, .. } = read_envelope(&mut tls).await.unwrap()
    else {
        panic!("expected accepted PairResponse");
    };

    let saved = load_peers_from(&responder.dir).unwrap().peers.remove(0);
    assert_eq!(saved.lan_ip, None);
    assert_eq!(saved.tailscale_ip.as_deref(), Some("100.64.0.42"));
}

#[tokio::test]
async fn failed_peer_save_rejects_pairing_and_keeps_peer_untrusted() {
    let initiator = TestNode::start("savefail-init").await;
    let responder = TestNode::start("savefail-resp").await;
    // Block writing peers.json by placing a directory at its path.
    std::fs::create_dir(responder.dir.join("peers.json")).unwrap();

    let mut resp_events = responder.node.subscribe();
    let resp_node = responder.node.clone();
    let accept = tokio::spawn(async move {
        let mut saw_paired_activity = false;
        while let Ok(ev) = resp_events.recv().await {
            match ev {
                NodeEvent::IncomingRequest(req) => {
                    resp_node.respond_request(req.id, true).await;
                }
                NodeEvent::ActivityAdded(item) if item.kind == ActivityKind::Paired => {
                    saw_paired_activity = true;
                }
                _ => {}
            }
        }
        saw_paired_activity
    });

    let target = format!("127.0.0.1:{}", responder.node.local_addr().port());
    let err = initiator.node.pair_target(&target).await.unwrap_err();
    assert!(err.contains("could not save pairing"), "{err}");
    assert!(responder.node.inner.peers.read().await.peers.is_empty());
    accept.abort();
}

#[tokio::test]
async fn reserved_windows_name_in_folder_is_rejected_upfront_before_transfer() {
    let (sender, receiver) = paired("reserved-name").await;
    let folder = sender.dir.join("src");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("a.txt"), b"ok").unwrap();
    std::fs::write(folder.join("aux.c"), b"int main() {}").unwrap();

    let err = sender
        .node
        .send_files(&receiver.fp(), vec![folder])
        .await
        .unwrap_err();
    assert!(err.contains("rejected unsafe path"), "{err}");
    assert_eq!(names_in(&receiver.downloads()), [""; 0]);

    // Receiver also rejects an offer containing a reserved name upfront before any bytes are sent.
    let (_, mut tls, _) = sender.node.connect_verified(&receiver.fp()).await.unwrap();
    write_envelope(
        &mut tls,
        &Envelope::FileOffer {
            transfer_id: "bad-offer".to_string(),
            files: vec![meta("good.bin", b"12345"), meta("src/aux.c", b"bad")],
            total_bytes: 8,
            backup: false,
            batch: None,
            streamed_hashes: true,
        },
    )
    .await
    .unwrap();
    let reply = read_envelope(&mut tls).await.unwrap();
    assert!(
        matches!(&reply, Envelope::FileAccept { accepted: false, reason: Some(r), .. } if r.contains("rejected unsafe path")),
        "{reply:?}"
    );
    assert_eq!(names_in(&receiver.downloads()), [""; 0]);
}

#[tokio::test]
async fn instance_lock_blocks_second_instance_and_show_window_uses_live_port() {
    let receiver = TestNode::start("instance-lock").await;
    receiver.node.allow_showing_window();
    let mut lock = InstanceLock::try_acquire(&receiver.dir)
        .unwrap()
        .expect("first instance lock should succeed");
    lock.record_port(receiver.node.local_addr().port()).unwrap();

    // A second instance must not acquire the lock even after config.json's port changes.
    let mut cfg = receiver.node.config().await;
    cfg.port = 1;
    receiver.node.update_config(cfg).await.unwrap();
    assert!(InstanceLock::try_acquire(&receiver.dir).unwrap().is_none());

    // show_running_window must reach the live port recorded by the running instance.
    let mut events = receiver.node.subscribe();
    show_running_window(&receiver.dir).await.unwrap();
    assert!(matches!(events.try_recv(), Ok(NodeEvent::ShowWindow)));

    drop(lock);
    assert!(InstanceLock::try_acquire(&receiver.dir).unwrap().is_some());
}

#[tokio::test]
async fn large_clipboard_is_refused_with_the_reason_when_sync_is_off() {
    let (sender, receiver) = paired("clip-off-large").await;
    let mut cfg = receiver.node.config().await;
    cfg.sync_clipboard = false;
    receiver.node.update_config(cfg).await.unwrap();

    let payload = crate::clipboard::ClipboardPayload::Text("x".repeat(8 * 1024 * 1024));
    let sent = sender.node.send_clipboard(&receiver.fp(), &payload).await;
    let err = sent.unwrap_err();
    assert!(err.contains("turned off"), "{err}");
}

#[tokio::test]
async fn failed_backup_keeps_a_copy_the_user_already_had() {
    let (sender, receiver) = paired("backup-rollback").await;
    let old = receiver.file("downloads", "old.jpg", b"old photo");
    let files: [(&str, &[u8]); 2] = [("old.jpg", b"old photo"), ("old.jpg/new.jpg", b"new")];

    let (_, mut tls, _) = sender.node.connect_verified(&receiver.fp()).await.unwrap();
    let offer = Envelope::FileOffer {
        transfer_id: "backup".to_string(),
        files: files.map(|(name, bytes)| meta(name, bytes)).to_vec(),
        total_bytes: 12,
        backup: true,
        batch: None,
        streamed_hashes: true,
    };
    write_envelope(&mut tls, &offer).await.unwrap();
    let reply = read_envelope(&mut tls).await.unwrap();
    assert!(matches!(reply, Envelope::FileAccept { accepted: true, .. }));
    tls.write_all(b"old photonew").await.unwrap();
    let digests = Envelope::FileDigests {
        transfer_id: "backup".to_string(),
        hashes: files.map(|(_, bytes)| sha256_hex(bytes)).to_vec(),
    };
    write_envelope(&mut tls, &digests).await.unwrap();
    let done = read_envelope(&mut tls).await.unwrap();

    assert!(
        matches!(done, Envelope::FileComplete { ok: false, .. }),
        "{done:?}"
    );
    assert_eq!(std::fs::read(old).unwrap(), b"old photo");
    assert_eq!(names_in(&receiver.downloads()), ["old.jpg"]);
}

#[tokio::test]
async fn polling_sends_failed_text_once_more_when_the_device_answers_again() {
    let (sender, receiver) = paired("resend-later").await;
    let state = &sender.node.inner;
    let port = receiver.node.local_addr().port();
    let set_port = async |port| {
        let change = |store: &mut PeerStore| store.peers[0].port = port;
        state.update_peers(change).await.unwrap();
    };
    let text = crate::clipboard::ClipboardPayload::Text("again".to_string());
    let read = || std::future::ready(Some(text.clone()));
    let mut sends = tokio::task::JoinSet::new();
    let mut stale = false;

    set_port(1).await;
    let receivers = (sender.node.config().await, sender.node.list_peers().await);
    background::broadcast_clipboard(state, &mut sends, receivers, text.clone(), false).await;
    while sends.join_next().await.is_some() {}
    background::poll_clipboard(state, &mut sends, &mut stale, read()).await;
    assert!(stale, "the device went offline in between");

    set_port(port).await;
    background::probe_trusted(state, &state.our_hello().await).await;
    background::poll_clipboard(state, &mut sends, &mut stale, read()).await;
    assert_eq!(sends.len(), 1);
    while sends.join_next().await.is_some() {}
    let guard = receiver.node.inner.clipboard_guard.lock().await;
    assert!(guard.is_latest(&text.sha256_hex()), "the text arrived");
    drop(guard);

    background::probe_trusted(state, &state.our_hello().await).await;
    background::poll_clipboard(state, &mut sends, &mut stale, read()).await;
    assert!(sends.is_empty(), "sent only once more");
}
