mod app;
mod dialogs;
mod icons;
mod qr_widget;
mod theme;
mod tray;

use dropline_core::clipboard::{ClipboardPayload, read_clipboard};
use dropline_core::config::default_config_dir;
use dropline_core::identity::render_qr_terminal;
use dropline_core::node::{DroplineNode, NodeEvent, PendingKind, show_running_window};
use dropline_core::notify::send_notification;
use dropline_core::{detect_local_ipv4, short_fingerprint};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn print_help() {
    println!(
        "dropline {} - Local-first LAN and Tailscale file drop & clipboard sync

USAGE:
    dropline                                Launch desktop GUI
    dropline --daemon                       Start in the tray, or headless without a desktop
    dropline qr                             Print pairing URI and terminal QR code
    dropline peers                          Discover and list peers (LAN + Tailscale)
    dropline pair <uri|host[:port]>         Pair with a remote device
    dropline send <file>... [--to <peer>]   Send one or more files
    dropline clip [text] [--to <peer>]      Push text or local clipboard
    dropline open <url> [--to <peer>]       Open http(s) URL on remote device
    dropline note <text> [--to <peer>]      Push a text note to remote device
    dropline -h, --help                     Show this help
    dropline -V, --version                  Show version",
        env!("CARGO_PKG_VERSION")
    );
}

fn split_to_flag(args: &[String]) -> (Vec<String>, Option<String>) {
    let mut rest = Vec::new();
    let mut to = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--to" {
            to = Some(args.get(i + 1).cloned().unwrap_or_default());
            i += 2;
        } else if let Some(val) = args[i].strip_prefix("--to=") {
            to = Some(val.to_string());
            i += 1;
        } else {
            rest.push(args[i].clone());
            i += 1;
        }
    }
    (rest, to)
}

async fn resolve_cli_peer(node: &DroplineNode, target: Option<&str>) -> Result<String, String> {
    node.refresh_discovery();
    tokio::time::sleep(Duration::from_millis(800)).await;
    if let Some(q) = target {
        if let Some(p) = node.find_peer(q).await {
            return Ok(p.fingerprint);
        }
        return Err(format!("peer '{q}' not found"));
    }
    let peers = node.list_peers().await;
    if let Some(p) = peers
        .iter()
        .find(|p| p.paired && p.online)
        .or_else(|| peers.iter().find(|p| p.paired))
    {
        Ok(p.fingerprint.clone())
    } else {
        Err("no paired peer available (use --to <peer> or pair first)".to_string())
    }
}

fn has_desktop() -> bool {
    !cfg!(target_os = "linux")
        || ["WAYLAND_DISPLAY", "DISPLAY"]
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

#[cfg(target_os = "windows")]
fn close_own_console() {
    use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
    let mut process = 0u32;
    unsafe {
        if GetConsoleProcessList(&mut process, 1) == 1 {
            FreeConsole();
        }
    }
}

fn run_desktop(
    rt: &tokio::runtime::Runtime,
    config_dir: &Path,
    hidden: bool,
) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    close_own_console();

    let started = rt.block_on(async {
        match DroplineNode::start(config_dir.to_path_buf(), None, true, true).await {
            Ok(node) => {
                let cfg = node.config().await;
                Ok(Some((node, cfg)))
            }
            Err(_) if !hidden && show_running_window(config_dir).await.is_ok() => Ok(None),
            Err(e) => Err(e),
        }
    });
    let Some((node, cfg)) = started.map_err(|e| {
        let hint = "If Dropline is already running in the background, stop it first \
                    (systemctl --user stop dropline).";
        if !hidden {
            send_notification("Dropline could not start", &format!("{e}. {hint}"));
        }
        format!("{e}\n{hint}")
    })?
    else {
        return Ok(());
    };
    let result = app::run_gui(node.clone(), cfg, hidden);
    rt.block_on(node.stop());
    result.map_err(|e| format!("GUI exited: {e}"))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = args.first().map(String::as_str) {
        match first {
            "-h" | "--help" | "help" => {
                print_help();
                return;
            }
            "-V" | "--version" | "version" => {
                println!("dropline {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            _ => {}
        }
    }

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: failed to start runtime: {e}");
            std::process::exit(1);
        }
    };

    let config_dir = default_config_dir();

    let command = args.first().map(String::as_str);
    let daemon = matches!(command, Some("--daemon" | "daemon"));
    let result = match command {
        Some(_) if daemon && !has_desktop() => rt.block_on(run_daemon(config_dir)),
        Some(cmd) if !daemon => rt.block_on(run_cli(config_dir, cmd, &args[1..])),
        _ => run_desktop(&rt, &config_dir, daemon),
    };
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

async fn run_daemon(config_dir: PathBuf) -> Result<(), String> {
    let node = DroplineNode::start(config_dir, None, true, true).await?;
    println!(
        "Dropline daemon listening on {} (fp {})",
        node.local_addr(),
        short_fingerprint(&node.identity().fingerprint)
    );
    let mut rx = node.subscribe();
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!("Shutting down…");
                node.stop().await;
                break;
            }
            ev = rx.recv() => {
                match ev {
                    Ok(NodeEvent::IncomingRequest(req)) => {
                        let known = is_paired(&node, &req.peer_fp).await;
                        let again = known && matches!(req.kind, PendingKind::Pair);
                        match req.kind {
                            PendingKind::Pair if again => {
                                println!("Pairing again with {} (SAS {})", req.peer_name, req.sas_code);
                            }
                            PendingKind::Pair => {
                                println!("Declined pair request from {}. To pair, run `dropline pair <its address>` on this machine.", req.peer_name);
                            }
                            PendingKind::ConfirmPair => {}
                            PendingKind::FileOffer { files, .. } => {
                                println!("Declined file offer from {} ({} files): nobody can approve it here.", req.peer_name, files.len());
                            }
                        }
                        node.respond_request(req.id, again).await;
                    }
                    Ok(NodeEvent::ActivityAdded(item)) => {
                        println!("[{}] {} — {}", item.kind.label(), item.peer_name, item.summary);
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

async fn is_paired(node: &DroplineNode, fingerprint: &str) -> bool {
    node.list_peers()
        .await
        .iter()
        .any(|p| p.paired && p.fingerprint.eq_ignore_ascii_case(fingerprint))
}

async fn confirm_pairing_on_terminal(
    node: DroplineNode,
    mut rx: tokio::sync::broadcast::Receiver<NodeEvent>,
) {
    while let Ok(ev) = rx.recv().await {
        match ev {
            NodeEvent::PairProgress(Some(p)) => {
                if let Some(sas) = p.sas_code {
                    println!("SAS {sas} - approve on the other device if it shows the same code.");
                }
            }
            NodeEvent::IncomingRequest(req) if matches!(req.kind, PendingKind::ConfirmPair) => {
                println!("Does {} show SAS {}? [y/N]", req.peer_name, req.sas_code);
                let answer = tokio::task::spawn_blocking(|| {
                    let mut line = String::new();
                    let _ = std::io::stdin().read_line(&mut line);
                    line
                })
                .await
                .unwrap_or_default();
                let yes = matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes");
                node.respond_request(req.id, yes).await;
            }
            _ => {}
        }
    }
}

async fn run_cli(config_dir: PathBuf, cmd: &str, args: &[String]) -> Result<(), String> {
    // CLI commands bind ephemeral port 0 so they can run alongside a running GUI/daemon.
    let ephemeral = Some(SocketAddr::from(([0, 0, 0, 0], 0)));

    match cmd {
        "qr" => {
            let node = DroplineNode::start(config_dir, ephemeral, false, false).await?;
            let cfg = node.config().await;
            let ts = dropline_core::discovery::query_tailscale_status()
                .await
                .map(|(s, _)| s);
            let uri = dropline_core::identity::PairingInfo {
                name: cfg.device_name.clone(),
                fingerprint: node.identity().fingerprint.clone(),
                port: cfg.port,
                lan_ip: detect_local_ipv4(),
                tailscale_ip: ts.as_ref().and_then(|t| t.ip.clone()),
                magic_dns: ts.as_ref().and_then(|t| t.magic_dns.clone()),
            }
            .to_uri();
            let qr = render_qr_terminal(&uri)?;
            println!("Device:      {}", cfg.device_name);
            println!(
                "Fingerprint: {}",
                short_fingerprint(&node.identity().fingerprint)
            );
            if let Some(ip) = detect_local_ipv4() {
                println!("LAN:         {ip}:{}", cfg.port);
            }
            if let Some(ip) = ts.as_ref().and_then(|t| t.ip.as_deref()) {
                println!("Tailscale:   {ip}:{}", cfg.port);
            }
            println!("Pair URI:    {uri}\n");
            print!("{qr}");
            node.shutdown();
            Ok(())
        }
        "peers" => {
            let node = DroplineNode::start(config_dir, ephemeral, true, false).await?;
            node.refresh_discovery();
            tokio::time::sleep(Duration::from_millis(1200)).await;
            let peers = node.list_peers().await;
            if peers.is_empty() {
                println!("No peers discovered or paired yet.");
            } else {
                for p in peers {
                    let link = p.primary_link().map(|l| l.label()).unwrap_or("-");
                    let state = if p.online { "online" } else { "offline" };
                    let pair = if p.paired { "paired" } else { "nearby" };
                    println!(
                        "{:<24} {:<8} {:<9} {:<7} {:<7} {}",
                        p.name,
                        p.os.label(),
                        link,
                        state,
                        pair,
                        short_fingerprint(&p.fingerprint)
                    );
                }
            }
            node.shutdown();
            Ok(())
        }
        "pair" => {
            let Some(target) = args.first() else {
                return Err("usage: dropline pair <uri|host[:port]>".to_string());
            };
            let node = DroplineNode::start(config_dir, ephemeral, false, false).await?;
            tokio::spawn(confirm_pairing_on_terminal(node.clone(), node.subscribe()));
            let (peer, sas) = node.pair_target(target).await?;
            println!("Paired with {} (SAS {sas})", peer.name);
            node.shutdown();
            Ok(())
        }
        "send" => {
            let (rest, to) = split_to_flag(args);
            if rest.is_empty() {
                return Err("usage: dropline send <file>... [--to <peer>]".to_string());
            }
            let paths: Vec<PathBuf> = rest.into_iter().map(PathBuf::from).collect();
            let node = DroplineNode::start(config_dir, ephemeral, true, false).await?;
            let fp = resolve_cli_peer(&node, to.as_deref()).await?;
            let saved = node.send_files(&fp, paths).await?;
            println!("Sent {} file(s).", saved.len());
            node.shutdown();
            Ok(())
        }
        "clip" => {
            let (rest, to) = split_to_flag(args);
            let payload = if rest.is_empty() {
                read_clipboard().ok_or_else(|| "clipboard is empty".to_string())?
            } else {
                ClipboardPayload::Text(rest.join(" "))
            };
            let node = DroplineNode::start(config_dir, ephemeral, true, false).await?;
            let fp = resolve_cli_peer(&node, to.as_deref()).await?;
            let link = node.send_clipboard(&fp, &payload).await?;
            println!("Clipboard pushed via {}.", link.label());
            node.shutdown();
            Ok(())
        }
        "open" => {
            let (rest, to) = split_to_flag(args);
            let Some(url) = rest.first() else {
                return Err("usage: dropline open <url> [--to <peer>]".to_string());
            };
            let node = DroplineNode::start(config_dir, ephemeral, true, false).await?;
            let fp = resolve_cli_peer(&node, to.as_deref()).await?;
            let link = node.send_url(&fp, url).await?;
            println!("URL opened on peer via {}.", link.label());
            node.shutdown();
            Ok(())
        }
        "note" => {
            let (rest, to) = split_to_flag(args);
            if rest.is_empty() {
                return Err("usage: dropline note <text> [--to <peer>]".to_string());
            }
            let node = DroplineNode::start(config_dir, ephemeral, true, false).await?;
            let fp = resolve_cli_peer(&node, to.as_deref()).await?;
            let link = node.send_note(&fp, &rest.join(" ")).await?;
            println!("Note pushed via {}.", link.label());
            node.shutdown();
            Ok(())
        }
        other => Err(format!("unknown command '{other}' (try --help)")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dropline_core::OsKind;
    use dropline_core::config::{Config, PeerStore, TrustedPeer, save_config_to, save_peers_to};

    fn parse(args: &[&str]) -> (Vec<String>, Option<String>) {
        let owned: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        split_to_flag(&owned)
    }

    #[test]
    fn the_receiver_can_be_named_anywhere_in_a_command() {
        let expected = (
            vec!["a b.txt".to_string(), "c.txt".to_string()],
            Some("laptop".to_string()),
        );
        for args in [
            &["a b.txt", "--to", "laptop", "c.txt"][..],
            &["--to", "laptop", "a b.txt", "c.txt"][..],
            &["a b.txt", "c.txt", "--to=laptop"][..],
        ] {
            assert_eq!(parse(args), expected, "{args:?}");
        }
        assert_eq!(
            parse(&["a b.txt", "c.txt"]),
            (vec!["a b.txt".to_string(), "c.txt".to_string()], None)
        );
    }

    #[tokio::test]
    async fn a_command_never_picks_another_device_than_the_one_named() {
        let dir = std::env::temp_dir().join(format!("dropline-cli-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let desktop_fp = "aa".repeat(32);
        let laptop_fp = "bb".repeat(32);
        let trusted = |name: &str, fingerprint: &str| TrustedPeer {
            device_id: fingerprint[..16].to_string(),
            name: name.to_string(),
            os: OsKind::Linux,
            fingerprint: fingerprint.to_string(),
            lan_ip: Some("192.0.2.1".to_string()),
            direct_ip: None,
            tailscale_ip: None,
            magic_dns: None,
            port: 9,
            paired_at_ms: 0,
        };
        let store = PeerStore {
            peers: vec![
                trusted("Desktop", &desktop_fp),
                trusted("Laptop", &laptop_fp),
            ],
        };
        save_peers_to(&dir, &store).unwrap();
        let cfg = Config {
            download_dir: dir.join("downloads"),
            ..Config::default()
        };
        save_config_to(&dir, &cfg).unwrap();

        let node = DroplineNode::start(
            dir.clone(),
            Some(SocketAddr::from(([127, 0, 0, 1], 0))),
            false,
            false,
        )
        .await
        .unwrap();

        for args in [&["hi", "--to", "laptop"][..], &["hi", "--to=LAPTOP"][..]] {
            let to = parse(args).1;
            assert_eq!(
                resolve_cli_peer(&node, to.as_deref()).await,
                Ok(laptop_fp.clone()),
                "{args:?}"
            );
        }
        for args in [
            &["hi", "--to", "tablet"][..],
            &["hi", "--to", ""][..],
            &["hi", "--to="][..],
            &["hi", "--to"][..],
        ] {
            let to = parse(args).1;
            let result = resolve_cli_peer(&node, to.as_deref()).await;
            assert!(result.is_err(), "{args:?}");
        }
        assert!(resolve_cli_peer(&node, None).await.is_ok());

        node.unpair(&desktop_fp).await.unwrap();
        node.unpair(&laptop_fp).await.unwrap();
        assert!(resolve_cli_peer(&node, None).await.is_err());

        node.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
