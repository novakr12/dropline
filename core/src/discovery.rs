use crate::protocol::{Envelope, read_envelope, write_envelope};
use crate::tls::peer_cert_fingerprint;
use crate::{LinkKind, MDNS_SERVICE_TYPE, OsKind, PeerEndpoint, is_tailscale_ip};
use mdns_sd::{Receiver, ServiceDaemon, ServiceEvent, ServiceInfo};
use rustls::ClientConfig;
use rustls_pki_types::ServerName;
use serde::Deserialize;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailscaleSelf {
    pub ip: Option<String>,
    pub magic_dns: Option<String>,
    pub online: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailscalePeer {
    pub hostname: String,
    pub dns_name: Option<String>,
    pub ip: String,
    pub os: OsKind,
    pub online: bool,
}

#[derive(Debug, Deserialize)]
struct TsStatus {
    #[serde(rename = "BackendState")]
    backend_state: Option<String>,
    #[serde(rename = "Self")]
    self_node: Option<TsNode>,
    #[serde(rename = "Peer")]
    peers: Option<HashMap<String, TsNode>>,
}

#[derive(Debug, Deserialize)]
struct TsNode {
    #[serde(rename = "HostName")]
    host_name: Option<String>,
    #[serde(rename = "DNSName")]
    dns_name: Option<String>,
    #[serde(rename = "OS")]
    os: Option<String>,
    #[serde(rename = "TailscaleIPs")]
    tailscale_ips: Option<Vec<String>>,
    #[serde(rename = "Online")]
    online: Option<bool>,
}

// Prefer Tailscale IPv4 over IPv6 when both are present, falling back to the first address.
fn pick_ipv4(ips: Option<&[String]>) -> Option<String> {
    let list = ips?;
    list.iter()
        .find(|ip| ip.parse::<IpAddr>().is_ok_and(|a| a.is_ipv4()))
        .cloned()
        .or_else(|| list.first().cloned())
}

fn trim_dns_dot(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim_end_matches('.').to_string())
        .filter(|s| !s.is_empty())
}

// Query `tailscale status --json` with a short timeout so a stopped daemon never stalls discovery.
pub async fn query_tailscale_status() -> Option<(TailscaleSelf, Vec<TailscalePeer>)> {
    let mut cmd =
        tokio::process::Command::new(crate::own_folder::installed_program("tailscale").ok()?);
    cmd.args(["status", "--json"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(target_os = "windows")]
    cmd.creation_flags(crate::CREATE_NO_WINDOW);

    let output = tokio::time::timeout(Duration::from_millis(1500), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let parsed: TsStatus = serde_json::from_slice(&output.stdout).ok()?;
    if parsed.backend_state.is_some_and(|s| s != "Running") {
        return None;
    }
    let self_node = parsed.self_node?;
    let self_ip = pick_ipv4(self_node.tailscale_ips.as_deref());
    let ts_self = TailscaleSelf {
        ip: self_ip.clone(),
        magic_dns: trim_dns_dot(self_node.dns_name),
        online: self_node.online.unwrap_or(true),
    };

    let mut peers = Vec::new();
    if let Some(map) = parsed.peers {
        for node in map.into_values() {
            if !node.online.unwrap_or(false) {
                continue;
            }
            let Some(ip) = pick_ipv4(node.tailscale_ips.as_deref()) else {
                continue;
            };
            if self_ip.as_deref() == Some(ip.as_str()) {
                continue;
            }
            peers.push(TailscalePeer {
                hostname: node.host_name.unwrap_or_else(|| ip.clone()),
                dns_name: trim_dns_dot(node.dns_name),
                ip,
                os: node.os.as_deref().map(OsKind::parse).unwrap_or_default(),
                online: true,
            });
        }
    }

    Some((ts_self, peers))
}

#[derive(Debug, Clone)]
pub struct MdnsPeerRecord {
    pub fullname: String,
    pub device_id: String,
    pub name: String,
    pub os: OsKind,
    pub fingerprint: String,
    pub ip: String,
    pub port: u16,
}

pub struct MdnsService {
    daemon: ServiceDaemon,
    fullname: String,
}

impl MdnsService {
    pub fn start(
        device_id: &str,
        device_name: &str,
        os: OsKind,
        fingerprint: &str,
        port: u16,
        lan_ip: Option<&str>,
    ) -> Result<(Self, Receiver<ServiceEvent>), String> {
        let daemon = ServiceDaemon::new().map_err(|e| format!("mdns daemon: {e}"))?;
        let mut props = HashMap::new();
        props.insert("id".to_string(), device_id.to_string());
        props.insert("name".to_string(), device_name.to_string());
        props.insert("os".to_string(), os.as_str().to_string());
        props.insert("fp".to_string(), fingerprint.to_string());
        props.insert("v".to_string(), crate::PROTOCOL_VERSION.to_string());

        let short_id = &device_id[..device_id.len().min(8)];
        let instance_name = format!("dropline-{short_id}");
        let host_name = format!("{instance_name}.local.");
        let ip_addr = lan_ip.unwrap_or("0.0.0.0");

        let info = ServiceInfo::new(
            MDNS_SERVICE_TYPE,
            &instance_name,
            &host_name,
            ip_addr,
            port,
            Some(props),
        )
        .map_err(|e| format!("mdns service info: {e}"))?
        .enable_addr_auto();

        let fullname = info.get_fullname().to_string();
        daemon
            .register(info)
            .map_err(|e| format!("mdns register: {e}"))?;
        let rx = daemon
            .browse(MDNS_SERVICE_TYPE)
            .map_err(|e| format!("mdns browse: {e}"))?;

        Ok((Self { daemon, fullname }, rx))
    }

    pub fn parse_resolved(
        resolved: &mdns_sd::ResolvedService,
        own_device_id: &str,
    ) -> Option<MdnsPeerRecord> {
        let device_id = resolved.txt_properties.get_property_val_str("id")?;
        if device_id.is_empty() || device_id == own_device_id {
            return None;
        }
        let fingerprint = resolved
            .txt_properties
            .get_property_val_str("fp")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let name = resolved
            .txt_properties
            .get_property_val_str("name")
            .map(ToString::to_string)
            .unwrap_or_else(|| resolved.host.trim_end_matches('.').to_string());
        let os = resolved
            .txt_properties
            .get_property_val_str("os")
            .map(OsKind::parse)
            .unwrap_or_default();

        let ip = resolved
            .addresses
            .iter()
            .find(|a| {
                let addr = a.to_ip_addr();
                addr.is_ipv4() && !addr.is_loopback()
            })
            .or_else(|| {
                resolved
                    .addresses
                    .iter()
                    .find(|a| !a.to_ip_addr().is_loopback())
            })
            .map(|a| a.to_ip_addr().to_string())?;

        Some(MdnsPeerRecord {
            fullname: resolved.fullname.clone(),
            device_id: device_id.to_string(),
            name,
            os,
            fingerprint,
            ip,
            port: resolved.port,
        })
    }

    pub fn shutdown(self) {
        let _ = self.daemon.unregister(&self.fullname);
        let _ = self.daemon.shutdown();
    }
}

pub async fn connect_to_endpoints(
    endpoints: &[PeerEndpoint],
    client_cfg: Arc<ClientConfig>,
    expected_fp: Option<&str>,
) -> Result<(TlsStream<TcpStream>, LinkKind, String), String> {
    if endpoints.is_empty() {
        return Err("no reachable endpoints for peer".to_string());
    }
    let mut sorted = endpoints.to_vec();
    sorted.sort_by_key(|e| e.kind.priority());

    let connector = TlsConnector::from(client_cfg);
    let server_name =
        ServerName::try_from("dropline.local").map_err(|e| format!("server name: {e}"))?;

    let mut last_err = String::from("connection failed");

    for (idx, ep) in sorted.iter().enumerate() {
        let timeout_ms = if ep.kind == LinkKind::Lan && idx + 1 < sorted.len() {
            400
        } else {
            3000
        };
        let addr = format!("{}:{}", ep.host, ep.port);
        let tcp = match tokio::time::timeout(
            Duration::from_millis(timeout_ms),
            TcpStream::connect(&addr),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(e)) => {
                last_err = format!("{addr}: {e}");
                continue;
            }
            Err(_) => {
                last_err = format!("{addr}: timed out");
                continue;
            }
        };
        let _ = tcp.set_nodelay(true);
        let link = match tcp.peer_addr() {
            Ok(peer) if is_tailscale_ip(peer.ip()) => LinkKind::Tailscale,
            _ => ep.kind,
        };

        let tls = match tokio::time::timeout(
            Duration::from_secs(3),
            connector.connect(server_name.clone(), tcp),
        )
        .await
        {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                last_err = format!("{addr} TLS: {e}");
                continue;
            }
            Err(_) => {
                last_err = format!("{addr} TLS: timed out");
                continue;
            }
        };

        let (_, conn) = tls.get_ref();
        match peer_cert_fingerprint(conn.peer_certificates()) {
            Ok(fp) if expected_fp.is_some_and(|want| !fp.eq_ignore_ascii_case(want)) => {
                last_err = format!("{addr}: a different device answered");
            }
            Ok(fp) => return Ok((tls, link, fp)),
            Err(e) => {
                last_err = e;
            }
        }
    }

    Err(last_err)
}

pub async fn probe_endpoint(
    host: &str,
    port: u16,
    link: LinkKind,
    client_cfg: Arc<ClientConfig>,
    our_hello: &Envelope,
) -> Result<(Envelope, String), String> {
    let ep = PeerEndpoint {
        host: host.to_string(),
        port,
        kind: link,
    };
    let timeout = Duration::from_millis(700);
    let fut = async {
        let (mut tls, _, fp) = connect_to_endpoints(&[ep], client_cfg, None).await?;
        write_envelope(&mut tls, our_hello).await?;
        let reply = read_envelope(&mut tls).await?;
        Ok::<_, String>((reply, fp))
    };
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| "probe timed out".to_string())?
}
