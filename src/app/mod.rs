mod view;

use crate::dialogs::{pick_files_dialog, pick_folder_dialog};
use crate::icons::load_window_icon;
use crate::qr_widget::render_qr_handle;
use crate::theme::{self, Palette};
use crate::tray::{self, TrayEvent};
use dropline_core::clipboard::{ClipboardPayload, read_clipboard, write_clipboard};
use dropline_core::config::{Config, ThemeMode};
use dropline_core::discovery::TailscaleSelf;
use dropline_core::identity::qr_matrix;
use dropline_core::node::{
    DroplineNode, NodeEvent, PairProgress, PairStage, PendingKind, PendingRequest,
};
use dropline_core::notify::{open_path_in_file_manager, send_notification, validate_open_url};
use dropline_core::{ActivityItem, DiscoveredPeer, TransferProgress, detect_local_ipv4};
use iced::event::{self, Event, Status};
use iced::futures::{SinkExt, Stream};
use iced::keyboard::{self, Key, Modifiers};
use iced::widget::image;
use iced::{Size, Subscription, Task, Theme, window};
use std::path::PathBuf;
use std::time::Instant;
use tokio::sync::broadcast::error::RecvError;

pub(super) const TAB_BAR_WIDTH: f32 = 336.0;
pub(super) const TAB_WIDTH: f32 = 112.0;
pub(super) const TAB_BAR_HEIGHT: f32 = 32.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Devices,
    Activity,
    Pair,
}

impl Tab {
    fn index(self) -> usize {
        match self {
            Self::Devices => 0,
            Self::Activity => 1,
            Self::Pair => 2,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Node(NodeEvent),
    Tray(TrayEvent),
    WindowOpened(window::Id),
    CloseRequested(window::Id),
    WindowClosed(window::Id),
    SelectTab(Tab),
    Frame(Instant),
    WindowEvent(Event),
    ShortcutTab(Tab),
    Refresh,
    SelectPeer(String),
    PickFiles,
    FilesPicked(Vec<PathBuf>),
    PickDownloadDir,
    DownloadDirPicked(Option<PathBuf>),
    PickPhotoDir,
    PhotoDirPicked(Option<PathBuf>),
    SendClipboard(String),
    PairWithPeer(String),
    UnpairPeer(String),
    ManualPairChanged(String),
    SubmitManualPair,
    QuickTextChanged(String),
    SendNote,
    SendUrl,
    RespondRequest(u64, bool),
    DismissTransfer,
    CopyPairingUri,
    CopyText(String),
    OpenPath(PathBuf),
    DismissToast,
    ActionDone(Result<String, String>),
    InitLoaded {
        cfg: Config,
        peers: Vec<DiscoveredPeer>,
        uri: String,
        ts: Option<TailscaleSelf>,
    },
    PairingUriUpdated(String),
    SetDeviceName(String),
    SetPort(String),
    SetDownloadDir(String),
    SetPhotoDir(String),
    ToggleAutoAccept(bool),
    ToggleSyncClipboard(bool),
    ToggleSyncImagesTs(bool),
    ToggleNotifications(bool),
    SetThemeMode(ThemeMode),
    SetAccent(String),
    SaveSettings,
    FlushDroppedFiles(u64),
}

#[derive(Default)]
struct DropBatch {
    paths: Vec<PathBuf>,
    generation: u64,
}

impl DropBatch {
    fn push(&mut self, path: PathBuf) -> u64 {
        if !self.paths.contains(&path) {
            self.paths.push(path);
        }
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    fn take_if_current(&mut self, generation: u64) -> Option<Vec<PathBuf>> {
        if generation != self.generation || self.paths.is_empty() {
            return None;
        }
        Some(std::mem::take(&mut self.paths))
    }
}

pub struct DroplineApp {
    pub(super) node: DroplineNode,
    window_id: Option<window::Id>,
    pub(super) tab: Tab,
    pub(super) tab_pos: f32,
    tab_target: f32,
    last_frame: Option<Instant>,
    pub(super) peers: Vec<DiscoveredPeer>,
    pub(super) selected_fp: Option<String>,
    pub(super) pending: Vec<PendingRequest>,
    pub(super) active_pair: Option<PairProgress>,
    pub(super) active_transfer: Option<TransferProgress>,
    pub(super) activity: Vec<ActivityItem>,
    pub(super) tailscale_self: Option<TailscaleSelf>,
    pub(super) pairing_uri: String,
    pub(super) qr_image: Option<image::Handle>,
    pub(super) lan_ip: Option<String>,
    pub(super) manual_pair_input: String,
    pub(super) quick_text: String,
    pub(super) drag_active: bool,
    drop_batch: DropBatch,
    pub(super) toast: Option<(String, bool)>,
    pub(super) cfg: Config,
    pub(super) port_input: String,
    pub(super) download_dir_input: String,
    pub(super) photo_dir_input: String,
    cached_theme: Theme,
    pub(super) cached_palette: Palette,
}

impl DroplineApp {
    pub fn boot(node: DroplineNode, initial_cfg: Config, hidden: bool) -> (Self, Task<Message>) {
        let port_input = initial_cfg.port.to_string();
        let download_dir_input = initial_cfg.download_dir.to_string_lossy().into_owned();
        let photo_dir_input = photo_dir_text(&initial_cfg);
        let (cached_theme, cached_palette) =
            theme::resolve_theme(initial_cfg.theme, &initial_cfg.accent_hex);
        let mut app = Self {
            node: node.clone(),
            window_id: None,
            tab: Tab::Devices,
            tab_pos: 0.0,
            tab_target: 0.0,
            last_frame: None,
            peers: Vec::new(),
            selected_fp: None,
            pending: Vec::new(),
            active_pair: None,
            active_transfer: None,
            activity: Vec::new(),
            tailscale_self: None,
            pairing_uri: String::new(),
            qr_image: None,
            lan_ip: detect_local_ipv4(),
            manual_pair_input: String::new(),
            quick_text: String::new(),
            drag_active: false,
            drop_batch: DropBatch::default(),
            toast: None,
            cfg: initial_cfg,
            port_input,
            download_dir_input,
            photo_dir_input,
            cached_theme,
            cached_palette,
        };

        let init = Task::perform(
            async move {
                let cfg = node.config().await;
                let peers = node.list_peers().await;
                let uri = node.pairing_uri().await;
                let ts = node.tailscale_self().await;
                (cfg, peers, uri, ts)
            },
            |(cfg, peers, uri, ts)| Message::InitLoaded {
                cfg,
                peers,
                uri,
                ts,
            },
        );

        if hidden {
            return (app, init);
        }
        let open = app.show_window();
        (app, Task::batch([open, init]))
    }

    fn show_window(&mut self) -> Task<Message> {
        let cannot_raise =
            cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some();
        if let Some(id) = self.window_id
            && !cannot_raise
        {
            return Task::batch([window::minimize(id, false), window::gain_focus(id)]);
        }
        let (id, opened) = window::open(window_settings());
        let close_old = self.window_id.replace(id).map(window::close);
        Task::batch([
            opened.map(Message::WindowOpened),
            close_old.unwrap_or_else(Task::none),
        ])
    }

    fn hide_window(&mut self) -> Task<Message> {
        self.drag_active = false;
        self.window_id.take().map_or_else(Task::none, window::close)
    }

    fn refresh_theme_cache(&mut self) {
        let (t, p) = theme::resolve_theme(self.cfg.theme, &self.cfg.accent_hex);
        self.cached_theme = t;
        self.cached_palette = p;
    }

    fn is_animating(&self) -> bool {
        (self.tab_pos - self.tab_target).abs() * TAB_WIDTH > 0.5
    }

    fn set_toast(&mut self, msg: impl Into<String>, is_error: bool) {
        self.toast = Some((msg.into(), is_error));
    }

    fn refresh_uri_task(&self) -> Task<Message> {
        let node = self.node.clone();
        Task::perform(
            async move { node.pairing_uri().await },
            Message::PairingUriUpdated,
        )
    }

    fn set_pairing_uri(&mut self, uri: String) {
        if self.pairing_uri == uri {
            return;
        }
        self.pairing_uri = uri;
        self.qr_image = if self.pairing_uri.is_empty() {
            None
        } else {
            qr_matrix(&self.pairing_uri)
                .ok()
                .and_then(|(w, bits)| render_qr_handle(w, &bits, 256))
        };
    }

    pub(super) fn selected_peer(&self) -> Option<&DiscoveredPeer> {
        let fp = self.selected_fp.as_deref()?;
        self.peers
            .iter()
            .find(|p| p.fingerprint.eq_ignore_ascii_case(fp))
    }

    pub fn update(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::InitLoaded {
                cfg,
                peers,
                uri,
                ts,
            } => {
                self.port_input = cfg.port.to_string();
                self.download_dir_input = cfg.download_dir.to_string_lossy().into_owned();
                self.photo_dir_input = photo_dir_text(&cfg);
                self.cfg = cfg;
                self.refresh_theme_cache();
                self.peers = peers;
                self.tailscale_self = ts;
                self.set_pairing_uri(uri);
                if self.selected_fp.is_none() {
                    self.selected_fp = self
                        .peers
                        .iter()
                        .find(|p| p.paired && p.online)
                        .or_else(|| self.peers.first())
                        .map(|p| p.fingerprint.clone());
                }
                Task::none()
            }
            Message::PairingUriUpdated(uri) => {
                self.set_pairing_uri(uri);
                Task::none()
            }
            Message::Tray(TrayEvent::Open) | Message::Node(NodeEvent::ShowWindow) => {
                self.show_window()
            }
            Message::Tray(TrayEvent::Quit) => iced::exit(),
            Message::WindowOpened(id) => window::gain_focus(id),
            Message::CloseRequested(id) if self.window_id == Some(id) => {
                if tray::is_ready() {
                    self.hide_window()
                } else {
                    iced::exit()
                }
            }
            Message::CloseRequested(id) => window::close(id),
            Message::WindowClosed(id) => {
                if self.window_id == Some(id) {
                    self.window_id = None;
                    if !tray::is_ready() {
                        return iced::exit();
                    }
                }
                Task::none()
            }
            Message::Node(ev) => match ev {
                NodeEvent::ShowWindow => Task::none(),
                NodeEvent::PeersUpdated(list) => {
                    self.peers = list;
                    if self
                        .selected_fp
                        .as_deref()
                        .is_none_or(|fp| !self.peers.iter().any(|p| p.fingerprint == fp))
                    {
                        self.selected_fp = self
                            .peers
                            .iter()
                            .find(|p| p.paired && p.online)
                            .or_else(|| self.peers.first())
                            .map(|p| p.fingerprint.clone());
                    }
                    Task::none()
                }
                NodeEvent::IncomingRequest(req) => {
                    let show = if self.window_id.is_none() {
                        if self.cfg.notifications {
                            let wants = match req.kind {
                                PendingKind::Pair | PendingKind::ConfirmPair => "wants to pair",
                                PendingKind::FileOffer { .. } => "wants to send you files",
                            };
                            send_notification("Dropline", &format!("{} {wants}", req.peer_name));
                        }
                        self.show_window()
                    } else {
                        Task::none()
                    };
                    self.pending.push(req);
                    show
                }
                NodeEvent::RequestResolved(id) => {
                    self.pending.retain(|r| r.id != id);
                    Task::none()
                }
                NodeEvent::PairProgress(progress) => {
                    self.active_pair = progress;
                    Task::none()
                }
                NodeEvent::TransferUpdated(prog) => {
                    self.active_transfer = Some(prog);
                    Task::none()
                }
                NodeEvent::ActivityAdded(item) => {
                    self.activity.insert(0, item);
                    self.activity.truncate(120);
                    Task::none()
                }
                NodeEvent::TailscaleUpdated(ts) => {
                    self.tailscale_self = ts;
                    self.refresh_uri_task()
                }
                NodeEvent::StatusNotice(text) => {
                    self.set_toast(text, false);
                    Task::none()
                }
            },
            Message::SelectTab(tab) | Message::ShortcutTab(tab) => {
                if self.tab == tab {
                    return Task::none();
                }
                self.tab = tab;
                self.tab_target = tab.index() as f32;
                self.last_frame = Some(Instant::now());
                if tab == Tab::Pair && self.pairing_uri.is_empty() {
                    return self.refresh_uri_task();
                }
                Task::none()
            }
            Message::Frame(now) => {
                let dt = self
                    .last_frame
                    .map(|prev| (now - prev).as_secs_f32().clamp(0.0, 0.05))
                    .unwrap_or(1.0 / 60.0);
                self.last_frame = Some(now);
                let alpha = 1.0 - (-dt * 32.0).exp();
                self.tab_pos += (self.tab_target - self.tab_pos) * alpha;
                if (self.tab_pos - self.tab_target).abs() * TAB_WIDTH <= 0.5 {
                    self.tab_pos = self.tab_target;
                    self.last_frame = None;
                }
                Task::none()
            }
            Message::WindowEvent(ev) => match ev {
                Event::Window(window::Event::FileHovered(_)) => {
                    self.drag_active = true;
                    Task::none()
                }
                Event::Window(window::Event::FilesHoveredLeft) => {
                    self.drag_active = false;
                    Task::none()
                }
                Event::Window(window::Event::FileDropped(path)) => {
                    self.drag_active = false;
                    let generation = self.drop_batch.push(path);
                    Task::perform(
                        async move {
                            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                            generation
                        },
                        Message::FlushDroppedFiles,
                    )
                }
                Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) => {
                    if key == Key::Named(keyboard::key::Named::Escape) {
                        self.toast = None;
                        return Task::none();
                    }
                    if modifiers.contains(Modifiers::CTRL)
                        && matches!(&key, Key::Character(c) if c.eq_ignore_ascii_case("r"))
                    {
                        self.node.refresh_discovery();
                        self.set_toast("Refreshing LAN & Tailscale peers…", false);
                        return self.refresh_uri_task();
                    }
                    Task::none()
                }
                _ => Task::none(),
            },
            Message::Refresh => {
                self.node.refresh_discovery();
                self.lan_ip = detect_local_ipv4();
                self.set_toast("Scanning LAN & Tailscale…", false);
                self.refresh_uri_task()
            }
            Message::SelectPeer(fp) => {
                self.selected_fp = Some(fp);
                Task::none()
            }
            Message::PickFiles => Task::perform(pick_files_dialog(), Message::FilesPicked),
            Message::FlushDroppedFiles(generation) => {
                if let Some(paths) = self.drop_batch.take_if_current(generation) {
                    self.send_files_task(paths)
                } else {
                    Task::none()
                }
            }
            Message::FilesPicked(paths) => {
                if paths.is_empty() {
                    return Task::none();
                }
                self.send_files_task(paths)
            }
            Message::PickDownloadDir => {
                let initial = self.cfg.download_dir.clone();
                Task::perform(pick_folder_dialog(initial), Message::DownloadDirPicked)
            }
            Message::DownloadDirPicked(Some(dir)) => {
                self.download_dir_input = dir.to_string_lossy().into_owned();
                self.cfg.download_dir = dir;
                self.save_config_task("Download folder updated")
            }
            Message::PickPhotoDir => {
                let initial = self
                    .cfg
                    .photo_dir
                    .as_ref()
                    .unwrap_or(&self.cfg.download_dir);
                Task::perform(pick_folder_dialog(initial.clone()), Message::PhotoDirPicked)
            }
            Message::PhotoDirPicked(Some(dir)) => {
                self.photo_dir_input = dir.to_string_lossy().into_owned();
                self.cfg.photo_dir = Some(dir);
                self.save_config_task("Photo backup folder updated")
            }
            Message::DownloadDirPicked(None) | Message::PhotoDirPicked(None) => Task::none(),
            Message::SendClipboard(fp) => {
                let node = self.node.clone();
                Task::perform(
                    async move {
                        let payload = tokio::task::spawn_blocking(read_clipboard)
                            .await
                            .ok()
                            .flatten()
                            .ok_or_else(|| "Clipboard is empty".to_string())?;
                        let link = node.send_clipboard(&fp, &payload).await?;
                        Ok(format!("Clipboard sent via {}", link.label()))
                    },
                    Message::ActionDone,
                )
            }
            Message::PairWithPeer(fp) => {
                if self.active_pair.is_some() {
                    return Task::none();
                }
                let Some(peer) = self
                    .peers
                    .iter()
                    .find(|p| p.fingerprint.eq_ignore_ascii_case(&fp))
                else {
                    return Task::none();
                };
                let Some(target) = peer.primary_host() else {
                    self.set_toast("Peer has no reachable address", true);
                    return Task::none();
                };
                let peer_name = peer.name.clone();
                self.active_pair = Some(PairProgress {
                    target: peer_name.clone(),
                    peer_fp: Some(fp),
                    stage: PairStage::Connecting,
                    sas_code: None,
                });
                let node = self.node.clone();
                Task::perform(
                    async move {
                        let (trusted, code) =
                            node.pair_target_named(&target, Some(&peer_name)).await?;
                        Ok(format!("Paired with {} (SAS {code})", trusted.name))
                    },
                    Message::ActionDone,
                )
            }
            Message::UnpairPeer(fp) => {
                let node = self.node.clone();
                Task::perform(
                    async move {
                        node.unpair(&fp).await?;
                        Ok("Device unpaired".to_string())
                    },
                    Message::ActionDone,
                )
            }
            Message::ManualPairChanged(v) => {
                self.manual_pair_input = v;
                Task::none()
            }
            Message::SubmitManualPair => {
                if self.active_pair.is_some() {
                    return Task::none();
                }
                let target = self.manual_pair_input.trim().to_string();
                if target.is_empty() {
                    return Task::none();
                }
                self.manual_pair_input.clear();
                self.active_pair = Some(PairProgress {
                    target: target.clone(),
                    peer_fp: None,
                    stage: PairStage::Connecting,
                    sas_code: None,
                });
                let node = self.node.clone();
                Task::perform(
                    async move {
                        let (trusted, code) = node.pair_target(&target).await?;
                        Ok(format!("Paired with {} (SAS {code})", trusted.name))
                    },
                    Message::ActionDone,
                )
            }
            Message::QuickTextChanged(v) => {
                self.quick_text = v;
                Task::none()
            }
            Message::SendNote => {
                let Some(fp) = self.selected_fp.clone() else {
                    self.set_toast("Select a paired device first", true);
                    return Task::none();
                };
                let text = self.quick_text.trim().to_string();
                if text.is_empty() {
                    return Task::none();
                }
                self.quick_text.clear();
                let node = self.node.clone();
                Task::perform(
                    async move {
                        let link = node.send_note(&fp, &text).await?;
                        Ok(format!("Note sent via {}", link.label()))
                    },
                    Message::ActionDone,
                )
            }
            Message::SendUrl => {
                let Some(fp) = self.selected_fp.clone() else {
                    self.set_toast("Select a paired device first", true);
                    return Task::none();
                };
                let raw = self.quick_text.trim().to_string();
                if raw.is_empty() {
                    return Task::none();
                }
                // Auto-prefix https:// when the user types a bare domain like example.com.
                let candidate = if !raw.contains("://")
                    && !raw.contains(char::is_whitespace)
                    && raw.contains('.')
                {
                    format!("https://{raw}")
                } else {
                    raw
                };
                let url = match validate_open_url(&candidate) {
                    Ok(valid) => valid,
                    Err(err) => {
                        self.set_toast(err, true);
                        return Task::none();
                    }
                };
                self.quick_text.clear();
                let node = self.node.clone();
                Task::perform(
                    async move {
                        let link = node.send_url(&fp, &url).await?;
                        Ok(format!("Link opened on peer via {}", link.label()))
                    },
                    Message::ActionDone,
                )
            }
            Message::RespondRequest(id, accept) => {
                let node = self.node.clone();
                self.pending.retain(|r| r.id != id);
                Task::perform(
                    async move {
                        node.respond_request(id, accept).await;
                        Ok(if accept {
                            "Accepted".to_string()
                        } else {
                            "Declined".to_string()
                        })
                    },
                    Message::ActionDone,
                )
            }
            Message::DismissTransfer => {
                self.active_transfer = None;
                Task::none()
            }
            Message::CopyPairingUri => {
                let uri = self.pairing_uri.clone();
                if uri.is_empty() {
                    return Task::none();
                }
                Task::perform(
                    tokio::task::spawn_blocking(move || {
                        write_clipboard(&ClipboardPayload::Text(uri))
                            .map(|_| "Pairing URI copied".to_string())
                    }),
                    |r| Message::ActionDone(r.unwrap_or_else(|e| Err(e.to_string()))),
                )
            }
            Message::CopyText(s) => Task::perform(
                tokio::task::spawn_blocking(move || {
                    write_clipboard(&ClipboardPayload::Text(s)).map(|_| "Copied".to_string())
                }),
                |r| Message::ActionDone(r.unwrap_or_else(|e| Err(e.to_string()))),
            ),
            Message::OpenPath(path) => {
                let target = if path.is_file() {
                    path.parent().map(PathBuf::from).unwrap_or(path)
                } else {
                    path
                };
                Task::perform(
                    tokio::task::spawn_blocking(move || {
                        open_path_in_file_manager(&target).map(|_| "Opened folder".to_string())
                    }),
                    |r| Message::ActionDone(r.unwrap_or_else(|e| Err(e.to_string()))),
                )
            }
            Message::DismissToast => {
                self.toast = None;
                Task::none()
            }
            Message::ActionDone(res) => {
                match res {
                    Ok(msg) => self.set_toast(msg, false),
                    Err(err) => self.set_toast(err, true),
                }
                Task::none()
            }
            Message::SetDeviceName(v) => {
                self.cfg.device_name = v;
                Task::none()
            }
            Message::SetPort(v) => {
                self.port_input = v;
                Task::none()
            }
            Message::SetDownloadDir(v) => {
                self.download_dir_input = v;
                Task::none()
            }
            Message::SetPhotoDir(v) => {
                self.photo_dir_input = v;
                Task::none()
            }
            Message::ToggleAutoAccept(v) => {
                self.cfg.auto_accept_paired = v;
                Task::none()
            }
            Message::ToggleSyncClipboard(v) => {
                self.cfg.sync_clipboard = v;
                Task::none()
            }
            Message::ToggleSyncImagesTs(v) => {
                self.cfg.sync_clipboard_images_over_tailscale = v;
                Task::none()
            }
            Message::ToggleNotifications(v) => {
                self.cfg.notifications = v;
                Task::none()
            }
            Message::SetThemeMode(mode) => {
                self.cfg.theme = mode;
                self.refresh_theme_cache();
                Task::none()
            }
            Message::SetAccent(hex) => {
                self.cfg.accent_hex = hex;
                self.refresh_theme_cache();
                Task::none()
            }
            Message::SaveSettings => {
                if let Ok(port) = self.port_input.trim().parse::<u16>()
                    && port > 0
                {
                    self.cfg.port = port;
                }
                let dir = self.download_dir_input.trim();
                if !dir.is_empty() {
                    self.cfg.download_dir = PathBuf::from(dir);
                }
                let photo_dir = self.photo_dir_input.trim();
                self.cfg.photo_dir = (!photo_dir.is_empty()).then(|| PathBuf::from(photo_dir));
                self.save_config_task("Settings saved")
            }
        }
    }

    fn save_config_task(&self, done: &'static str) -> Task<Message> {
        let cfg = self.cfg.clone();
        let node = self.node.clone();
        Task::perform(
            async move {
                node.update_config(cfg).await?;
                Ok(done.to_string())
            },
            Message::ActionDone,
        )
    }

    fn send_files_task(&mut self, paths: Vec<PathBuf>) -> Task<Message> {
        let Some(fp) = self.selected_fp.clone() else {
            self.set_toast("Select a device before sending files", true);
            return Task::none();
        };
        let count = paths.len();
        let node = self.node.clone();
        Task::perform(
            async move {
                node.send_files(&fp, paths).await?;
                Ok(if count == 1 {
                    "Sent 1 file".to_string()
                } else {
                    format!("Sent {count} files")
                })
            },
            Message::ActionDone,
        )
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            Subscription::run_with(NodeSub(self.node.clone()), node_event_stream)
                .map(Message::Node),
            Subscription::run(tray_event_stream).map(Message::Tray),
            window::close_requests().map(Message::CloseRequested),
            window::close_events().map(Message::WindowClosed),
            event::listen_with(|ev, status, _| match ev {
                Event::Window(
                    window::Event::FileHovered(_)
                    | window::Event::FilesHoveredLeft
                    | window::Event::FileDropped(_),
                ) => Some(Message::WindowEvent(ev)),
                Event::Keyboard(keyboard::Event::KeyPressed {
                    ref key, modifiers, ..
                }) => {
                    if *key == Key::Named(keyboard::key::Named::Escape)
                        || (modifiers.contains(Modifiers::CTRL)
                            && matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("r")))
                    {
                        return Some(Message::WindowEvent(ev));
                    }
                    // Only handle bare 1/2/3 tab shortcuts when no text input consumed the key.
                    if status == Status::Ignored && !modifiers.contains(Modifiers::CTRL) {
                        match key {
                            Key::Character(c) if c.as_str() == "1" => {
                                Some(Message::ShortcutTab(Tab::Devices))
                            }
                            Key::Character(c) if c.as_str() == "2" => {
                                Some(Message::ShortcutTab(Tab::Activity))
                            }
                            Key::Character(c) if c.as_str() == "3" => {
                                Some(Message::ShortcutTab(Tab::Pair))
                            }
                            _ => None,
                        }
                    } else {
                        None
                    }
                }
                _ => None,
            }),
        ];
        if self.is_animating() {
            subs.push(window::frames().map(Message::Frame));
        }
        Subscription::batch(subs)
    }

    pub fn title(&self, _id: window::Id) -> String {
        "Dropline".to_string()
    }

    pub fn theme(&self, _id: window::Id) -> Theme {
        self.cached_theme.clone()
    }
}

fn tray_event_stream() -> impl Stream<Item = TrayEvent> + use<> {
    iced::stream::channel(8, async move |mut output| {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tray::start(tx).await;
        while let Some(event) = rx.recv().await {
            let _ = output.send(event).await;
        }
    })
}

#[derive(Clone)]
struct NodeSub(DroplineNode);

impl std::hash::Hash for NodeSub {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.identity().fingerprint.hash(state);
        self.0.local_addr().hash(state);
    }
}

fn node_event_stream(sub: &NodeSub) -> impl Stream<Item = NodeEvent> + use<> {
    let mut rx = sub.0.subscribe();
    iced::stream::channel(64, async move |mut output| {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    let _ = output.send(ev).await;
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    })
}

fn window_settings() -> window::Settings {
    window::Settings {
        size: Size::new(720.0, 560.0),
        min_size: Some(Size::new(620.0, 480.0)),
        position: window::Position::Centered,
        resizable: true,
        icon: load_window_icon(),
        exit_on_close_request: false,
        #[cfg(target_os = "linux")]
        platform_specific: window::settings::PlatformSpecific {
            application_id: "io.github.novakr12.Dropline".to_string(),
            ..Default::default()
        },
        ..window::Settings::default()
    }
}

pub fn run_gui(node: DroplineNode, cfg: Config, hidden: bool) -> iced::Result {
    node.allow_showing_window();
    let result = iced::daemon(
        move || DroplineApp::boot(node.clone(), cfg.clone(), hidden),
        DroplineApp::update,
        DroplineApp::view,
    )
    .title(DroplineApp::title)
    .theme(DroplineApp::theme)
    .subscription(DroplineApp::subscription)
    .run();
    tray::shutdown();
    result
}

fn photo_dir_text(cfg: &Config) -> String {
    cfg.photo_dir
        .as_ref()
        .map(|dir| dir.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_batch_coalesces_dedups_and_ignores_stale_flushes() {
        let mut batch = DropBatch::default();
        let g1 = batch.push(PathBuf::from("/tmp/a.txt"));
        let g2 = batch.push(PathBuf::from("/tmp/b.txt"));
        let g3 = batch.push(PathBuf::from("/tmp/a.txt"));
        assert_ne!(g1, g2);
        assert_ne!(g2, g3);

        // Stale flushes are ignored and leave all queued paths intact.
        assert_eq!(batch.take_if_current(g1), None);
        assert_eq!(batch.take_if_current(g2), None);

        // Current flush returns deduplicated paths in order and clears the batch.
        assert_eq!(
            batch.take_if_current(g3),
            Some(vec![
                PathBuf::from("/tmp/a.txt"),
                PathBuf::from("/tmp/b.txt"),
            ])
        );
        assert_eq!(batch.take_if_current(g3), None);
    }
}
