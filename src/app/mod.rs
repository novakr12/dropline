mod handlers;
mod transfers;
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
use dropline_core::notify::{
    open_file, open_folder_of, open_url_safely, send_notification, validate_open_url,
};
use dropline_core::updates::{self, UpdateCheck};
use dropline_core::{
    ActivityItem, DiscoveredPeer, TransferDirection, TransferProgress, detect_local_ipv4,
};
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
    NodeEventsLost,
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
    PickFolderToSend,
    FilesPicked(Vec<PathBuf>),
    CancelTransfer(String),
    ClearSendQueue,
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
    PickRequestSaveDir(u64),
    RequestSaveDirPicked(u64, Option<PathBuf>),
    DismissTransfer,
    CopyPairingUri,
    CopyText(String),
    ToggleActivityExpand(u64),
    OpenFile(PathBuf),
    OpenFolder(PathBuf),
    DismissToast,
    ActionDone(Result<String, String>),
    SendFinished {
        generation: u64,
        result: Result<String, String>,
    },
    QuickSent {
        typed: String,
        result: Result<String, String>,
    },
    PairSubmitted {
        typed: String,
        result: Result<String, String>,
    },
    InitLoaded {
        peers: Vec<DiscoveredPeer>,
        uri: String,
        lan_ip: Option<String>,
        ts: Option<TailscaleSelf>,
    },
    PairingUriUpdated {
        uri: String,
        lan_ip: Option<String>,
    },
    SetDeviceName(String),
    SetPort(String),
    SetDownloadDir(String),
    SetPhotoDir(String),
    ToggleAutoAccept(bool),
    ToggleSyncClipboard(bool),
    ToggleSyncImagesTs(bool),
    ToggleNotifications(bool),
    ToggleUpdateCheck(bool),
    SetThemeMode(ThemeMode),
    SetAccent(String),
    SaveSettings,
    ConfigSaved(Result<bool, String>),
    CheckForUpdates,
    UpdateChecked(UpdateCheck),
    NewVersionFound(Option<String>),
    OpenDownloads,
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
    selected_by_user: bool,
    pub(super) pending: Vec<PendingRequest>,
    pub(super) active_pair: Option<PairProgress>,
    pub(super) active_transfer: Option<TransferProgress>,
    pub(super) active_sends: std::collections::HashSet<String>,
    pub(super) in_flight_send_gen: Option<u64>,
    pub(super) next_send_gen: u64,
    pub(super) transfer_started: Option<(String, Instant)>,
    pub(super) send_queue: std::collections::VecDeque<(String, Vec<PathBuf>)>,
    pub(super) activity: Vec<ActivityItem>,
    pub(super) expanded_activity: std::collections::HashSet<u64>,
    pub(super) tailscale_self: Option<TailscaleSelf>,
    pub(super) pairing_uri: String,
    pub(super) qr_image: Option<image::Handle>,
    pub(super) lan_ip: Option<String>,
    pub(super) manual_pair_input: String,
    pub(super) quick_text: String,
    pub(super) drag_active: bool,
    pub(super) file_drop_supported: bool,
    drop_batch: DropBatch,
    pub(super) toast: Option<(String, bool)>,
    pub(super) cfg: Config,
    saved_cfg: Config,
    saving_cfg: Option<Config>,
    save_notice: Option<&'static str>,
    pub(super) device_name_input: String,
    pub(super) port_input: String,
    pub(super) download_dir_input: String,
    pub(super) photo_dir_input: String,
    cached_theme: Theme,
    pub(super) cached_palette: Palette,
    pub(super) update_check: UpdateCheck,
}

impl DroplineApp {
    pub fn boot(node: DroplineNode, initial_cfg: Config, hidden: bool) -> (Self, Task<Message>) {
        let device_name_input = initial_cfg.device_name.clone();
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
            selected_by_user: false,
            pending: Vec::new(),
            active_pair: None,
            active_transfer: None,
            active_sends: std::collections::HashSet::new(),
            in_flight_send_gen: None,
            next_send_gen: 0,
            transfer_started: None,
            send_queue: std::collections::VecDeque::new(),
            activity: Vec::new(),
            expanded_activity: std::collections::HashSet::new(),
            tailscale_self: None,
            pairing_uri: String::new(),
            qr_image: None,
            lan_ip: detect_local_ipv4(),
            manual_pair_input: String::new(),
            quick_text: String::new(),
            drag_active: false,
            file_drop_supported: !is_wayland_session(),
            drop_batch: DropBatch::default(),
            toast: None,
            saved_cfg: initial_cfg.clone(),
            saving_cfg: None,
            save_notice: None,
            cfg: initial_cfg,
            device_name_input,
            port_input,
            download_dir_input,
            photo_dir_input,
            cached_theme,
            cached_palette,
            update_check: UpdateCheck::default(),
        };

        let init = Task::perform(
            async move {
                let peers = node.list_peers().await;
                let (uri, lan_ip) = node.pairing_uri_and_lan().await;
                let ts = node.tailscale_self().await;
                (peers, uri, lan_ip, ts)
            },
            |(peers, uri, lan_ip, ts)| Message::InitLoaded {
                peers,
                uri,
                lan_ip,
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
        let cannot_raise = is_wayland_session();
        if let Some(id) = self.window_id
            && !cannot_raise
        {
            return Task::batch([
                window::minimize(id, false),
                window::gain_focus(id),
                self.refresh_uri_task(),
                self.daily_update_check(),
            ]);
        }
        let (id, opened) = window::open(window_settings());
        let close_old = self.window_id.replace(id).map(window::close);
        Task::batch([
            opened.map(Message::WindowOpened),
            close_old.unwrap_or_else(Task::none),
            self.refresh_uri_task(),
            self.daily_update_check(),
        ])
    }

    fn daily_update_check(&self) -> Task<Message> {
        if !updates::CHECKS_DAILY || !self.cfg.check_for_updates {
            return Task::none();
        }
        let node = self.node.clone();
        Task::perform(
            async move { updates::daily_check(node.config_dir(), env!("CARGO_PKG_VERSION")).await },
            Message::NewVersionFound,
        )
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
            async move { node.pairing_uri_and_lan().await },
            |(uri, lan_ip)| Message::PairingUriUpdated { uri, lan_ip },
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
                peers,
                uri,
                lan_ip,
                ts,
            } => self.on_init_loaded(peers, uri, lan_ip, ts),
            Message::PairingUriUpdated { uri, lan_ip } => {
                self.lan_ip = lan_ip;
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
            Message::Node(ev) => self.on_node_event(ev),
            Message::NodeEventsLost => self.on_node_events_lost(),
            Message::SelectTab(tab) | Message::ShortcutTab(tab) => self.on_tab_selected(tab),
            Message::Frame(now) => self.on_frame(now),
            Message::WindowEvent(ev) => self.on_window_event(ev),
            Message::Refresh => {
                self.node.refresh_discovery();
                self.set_toast("Scanning LAN & Tailscale…", false);
                self.refresh_uri_task()
            }
            Message::SelectPeer(fp) => {
                self.selected_fp = Some(fp);
                self.selected_by_user = true;
                Task::none()
            }
            Message::PickFiles => {
                self.selected_by_user = self.selected_fp.is_some();
                Task::perform(pick_files_dialog(), Message::FilesPicked)
            }
            Message::PickFolderToSend => {
                self.selected_by_user = self.selected_fp.is_some();
                let initial = self.cfg.download_dir.clone();
                Task::perform(pick_folder_dialog(initial), |picked| {
                    Message::FilesPicked(picked.into_iter().collect())
                })
            }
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
                self.save_config(Some("Download folder updated"))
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
                self.save_config(Some("Photo backup folder updated"))
            }
            Message::DownloadDirPicked(None) | Message::PhotoDirPicked(None) => Task::none(),
            Message::SendClipboard(fp) => self.on_send_clipboard(fp),
            Message::PairWithPeer(fp) => self.on_pair_with_peer(fp),
            Message::UnpairPeer(fp) => self.on_unpair_peer(fp),
            Message::ManualPairChanged(v) => {
                self.manual_pair_input = v;
                Task::none()
            }
            Message::SubmitManualPair => self.on_submit_manual_pair(),
            Message::QuickTextChanged(v) => {
                self.quick_text = v;
                Task::none()
            }
            Message::SendNote => self.on_send_note(),
            Message::SendUrl => self.on_send_url(),
            Message::RespondRequest(id, accept) => self.on_respond_request(id, accept),
            Message::PickRequestSaveDir(id) => self.on_pick_request_save_dir(id),
            Message::RequestSaveDirPicked(id, dir) => self.on_request_save_dir_picked(id, dir),
            Message::DismissTransfer => {
                self.active_transfer = None;
                self.transfer_started = None;
                Task::none()
            }
            Message::CancelTransfer(id) => self.on_cancel_transfer(id),
            Message::ClearSendQueue => self.on_clear_send_queue(),
            Message::CopyPairingUri => self.on_copy_pairing_uri(),
            Message::CopyText(s) => Task::perform(
                tokio::task::spawn_blocking(move || {
                    write_clipboard(&ClipboardPayload::Text(s)).map(|_| "Copied".to_string())
                }),
                |r| Message::ActionDone(r.unwrap_or_else(|e| Err(e.to_string()))),
            ),
            Message::ToggleActivityExpand(id) => {
                if !self.expanded_activity.remove(&id) {
                    self.expanded_activity.insert(id);
                }
                Task::none()
            }
            Message::OpenFile(path) => self.on_open_file(path),
            Message::OpenFolder(path) => self.on_open_folder(path),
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
            Message::SendFinished { generation, result } => {
                self.on_send_finished(generation, result)
            }
            Message::QuickSent { typed, result } => {
                if result.is_err() && self.quick_text.is_empty() {
                    self.quick_text = typed;
                }
                self.update(Message::ActionDone(result))
            }
            Message::PairSubmitted { typed, result } => {
                if result.is_err() && self.manual_pair_input.is_empty() {
                    self.manual_pair_input = typed;
                }
                self.update(Message::ActionDone(result))
            }
            Message::SetDeviceName(v) => {
                self.device_name_input = v;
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
                self.save_config(None)
            }
            Message::ToggleSyncClipboard(v) => {
                self.cfg.sync_clipboard = v;
                self.save_config(None)
            }
            Message::ToggleSyncImagesTs(v) => {
                self.cfg.sync_clipboard_images_over_tailscale = v;
                self.save_config(None)
            }
            Message::ToggleNotifications(v) => {
                self.cfg.notifications = v;
                self.save_config(None)
            }
            Message::ToggleUpdateCheck(v) => {
                self.cfg.check_for_updates = v;
                self.save_config(None)
            }
            Message::SetThemeMode(mode) => {
                self.cfg.theme = mode;
                self.refresh_theme_cache();
                self.save_config(None)
            }
            Message::SetAccent(hex) => {
                self.cfg.accent_hex = hex;
                self.refresh_theme_cache();
                self.save_config(None)
            }
            Message::SaveSettings => self.on_save_settings(),
            Message::ConfigSaved(result) => self.on_config_saved(result),
            Message::CheckForUpdates => {
                self.update_check = UpdateCheck::Checking;
                Task::perform(
                    updates::check(env!("CARGO_PKG_VERSION")),
                    Message::UpdateChecked,
                )
            }
            Message::UpdateChecked(result) => {
                self.update_check = result;
                Task::none()
            }
            Message::NewVersionFound(version) => {
                if let Some(version) = version {
                    self.update_check = UpdateCheck::Available(version);
                }
                Task::none()
            }
            Message::OpenDownloads => Task::perform(
                tokio::task::spawn_blocking(|| {
                    open_url_safely(updates::DOWNLOADS)
                        .map(|()| "Opened the download page".to_string())
                }),
                |r| Message::ActionDone(r.unwrap_or_else(|e| Err(e.to_string()))),
            ),
        }
    }

    fn save_config(&mut self, notice: Option<&'static str>) -> Task<Message> {
        self.save_notice = notice.or(self.save_notice);
        if self.saving_cfg.is_some() {
            return Task::none();
        }
        let cfg = self.cfg.clone();
        self.saving_cfg = Some(cfg.clone());
        let node = self.node.clone();
        Task::perform(
            tokio::spawn(async move { node.update_config(cfg).await }),
            |r| Message::ConfigSaved(r.unwrap_or_else(|e| Err(e.to_string()))),
        )
    }

    fn on_config_saved(&mut self, result: Result<bool, String>) -> Task<Message> {
        let Some(sent) = self.saving_cfg.take() else {
            return Task::none();
        };
        let changed_since = self.cfg != sent;
        if result.is_ok() {
            self.saved_cfg = sent;
        }
        if changed_since {
            return self.save_config(None);
        }
        let notice = self.save_notice.take();
        match (result, notice) {
            (Ok(true), Some(done)) => self.set_toast(
                format!(
                    "{done} (quit Dropline from the tray and start it again to apply the port change)"
                ),
                false,
            ),
            (Ok(false), Some(done)) => self.set_toast(done, false),
            (Ok(_), None) => {}
            (Err(err), _) => {
                self.cfg = self.saved_cfg.clone();
                self.refresh_theme_cache();
                self.set_toast(err, true);
            }
        }
        Task::none()
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            Subscription::run_with(NodeSub(self.node.clone()), node_event_stream),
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

fn node_event_stream(sub: &NodeSub) -> impl Stream<Item = Message> + use<> {
    let mut rx = sub.0.subscribe();
    iced::stream::channel(64, async move |mut output| {
        loop {
            let msg = match rx.recv().await {
                Ok(ev) => Message::Node(ev),
                Err(RecvError::Lagged(_)) => Message::NodeEventsLost,
                Err(RecvError::Closed) => break,
            };
            let _ = output.send(msg).await;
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

fn choose_peer(peers: &[DiscoveredPeer], selected: Option<&str>, by_user: bool) -> Option<String> {
    peers
        .iter()
        .find(|p| Some(p.fingerprint.as_str()) == selected && (by_user || (p.paired && p.online)))
        .or_else(|| peers.iter().find(|p| p.paired && p.online))
        .or_else(|| peers.iter().find(|p| p.paired))
        .map(|p| p.fingerprint.clone())
}

fn is_wayland_session() -> bool {
    cfg!(target_os = "linux")
        && (std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var_os("WAYLAND_SOCKET").is_some_and(|v| !v.is_empty()))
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
    use dropline_core::config::save_config_to;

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

    fn peer(fp: &str, paired: bool, online: bool) -> DiscoveredPeer {
        DiscoveredPeer {
            device_id: fp.to_string(),
            name: fp.to_string(),
            os: Default::default(),
            fingerprint: fp.to_string(),
            endpoints: Vec::new(),
            paired,
            online,
            last_seen_ms: 0,
            link: None,
        }
    }

    async fn hidden_app(label: &str) -> (DroplineApp, DroplineNode, PathBuf) {
        let dir = std::env::temp_dir().join(format!("dropline-app-{label}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = Config {
            download_dir: dir.join("downloads"),
            ..Config::default()
        };
        save_config_to(&dir, &cfg).unwrap();
        let loopback = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
        let node = DroplineNode::start(dir.clone(), Some(loopback), false, false)
            .await
            .unwrap();
        let (app, _) = DroplineApp::boot(node.clone(), cfg, true);
        (app, node, dir)
    }

    fn clean_up(node: &DroplineNode, dir: PathBuf) {
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    async fn wait_until_saved(app: &DroplineApp, node: &DroplineNode) {
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if node.config().await == app.cfg {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the config was not written within 10 seconds"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn picked_files_go_to_the_device_that_was_shown() {
        let (mut app, node, dir) = hidden_app("pick").await;
        let peers = |online| {
            let list = vec![peer("desktop", true, online), peer("laptop", true, true)];
            Message::Node(NodeEvent::PeersUpdated(list))
        };

        let _ = app.update(peers(true));
        let _ = app.update(Message::PickFiles);
        let _ = app.update(peers(false));

        assert_eq!(app.selected_fp.as_deref(), Some("desktop"));
        clean_up(&node, dir);
    }

    #[tokio::test]
    async fn text_that_could_not_be_sent_comes_back_unless_something_new_was_typed() {
        let (mut app, node, dir) = hidden_app("quick-text").await;
        app.quick_text = "call mum ".into();
        app.selected_fp = Some("desktop".into());

        let task = app.update(Message::SendNote);
        assert_eq!(task.units(), 1);
        assert_eq!(app.quick_text, "");

        let failed = || Message::QuickSent {
            typed: "call mum ".into(),
            result: Err("unreachable".into()),
        };
        let _ = app.update(failed());
        assert_eq!(app.quick_text, "call mum ");
        assert_eq!(app.toast, Some(("unreachable".to_string(), true)));

        let _ = app.update(Message::QuickTextChanged("newer".into()));
        let _ = app.update(failed());
        assert_eq!(app.quick_text, "newer");

        app.quick_text = String::new();
        let _ = app.update(Message::QuickSent {
            typed: "newer".into(),
            result: Ok("Note sent via LAN".into()),
        });
        assert_eq!(app.quick_text, "");
        assert_eq!(app.toast, Some(("Note sent via LAN".to_string(), false)));

        clean_up(&node, dir);
    }

    #[tokio::test]
    async fn a_pairing_address_comes_back_when_pairing_fails() {
        let (mut app, node, dir) = hidden_app("manual-pair").await;
        app.manual_pair_input = "192.168.1.50:42420".into();

        let _ = app.update(Message::SubmitManualPair);
        assert_eq!(app.manual_pair_input, "");

        let failed = || Message::PairSubmitted {
            typed: "192.168.1.50:42420".into(),
            result: Err("no answer".into()),
        };
        let _ = app.update(failed());
        assert_eq!(app.manual_pair_input, "192.168.1.50:42420");

        app.manual_pair_input = "10.0.0.9".into();
        let _ = app.update(failed());
        assert_eq!(app.manual_pair_input, "10.0.0.9");

        app.manual_pair_input = String::new();
        let _ = app.update(Message::PairSubmitted {
            typed: "192.168.1.50:42420".into(),
            result: Ok("Paired".into()),
        });
        assert_eq!(app.manual_pair_input, "");

        clean_up(&node, dir);
    }

    #[tokio::test]
    async fn an_invalid_port_is_refused_and_nothing_is_saved() {
        let (mut app, node, dir) = hidden_app("invalid-port").await;
        let before = app.cfg.clone();

        for port in ["", "0", "65536", "-1", "42 420", "port"] {
            app.toast = None;
            let _ = app.update(Message::SetPort(port.into()));
            let _ = app.update(Message::SetDownloadDir("/elsewhere".into()));
            let _ = app.update(Message::SetPhotoDir("/photos".into()));
            let task = app.update(Message::SaveSettings);
            assert_eq!(task.units(), 0, "{port}");
            assert_eq!(app.cfg, before, "{port}");
            assert_eq!(
                app.toast,
                Some(("Enter a port between 1 and 65535".to_string(), true)),
                "{port}"
            );
            assert_eq!(app.port_input, port);
        }

        let _ = app.update(Message::SetPort(" 5000 ".into()));
        let task = app.update(Message::SaveSettings);
        assert_eq!(task.units(), 1);
        assert_eq!(app.cfg.port, 5000);
        assert_eq!(app.cfg.download_dir, PathBuf::from("/elsewhere"));
        assert_eq!(app.cfg.photo_dir, Some(PathBuf::from("/photos")));

        clean_up(&node, dir);
    }

    #[tokio::test]
    async fn typed_text_stays_when_it_cannot_be_sent() {
        let (mut app, node, dir) = hidden_app("typed-text").await;
        app.quick_text = "hello".into();

        for message in [Message::SendNote, Message::SendUrl] {
            app.toast = None;
            let task = app.update(message);
            assert_eq!(task.units(), 0);
            assert_eq!(app.quick_text, "hello");
            assert_eq!(
                app.toast,
                Some(("Select a paired device first".to_string(), true))
            );
        }

        app.selected_fp = Some("desktop".into());
        for text in ["not a link", "ftp://example.com", "file:///etc/passwd"] {
            app.quick_text = text.into();
            app.toast = None;
            let task = app.update(Message::SendUrl);
            assert_eq!(task.units(), 0);
            assert_eq!(app.quick_text, text);
            assert!(matches!(app.toast, Some((_, true))));
        }

        app.quick_text = "example.com".into();
        let task = app.update(Message::SendUrl);
        assert_eq!(task.units(), 1);
        assert_eq!(app.quick_text, "");

        app.active_pair = Some(PairProgress {
            target: "laptop".into(),
            peer_fp: None,
            stage: PairStage::Connecting,
            sas_code: None,
        });
        app.manual_pair_input = "192.0.2.1".into();
        let task = app.update(Message::SubmitManualPair);
        assert_eq!(task.units(), 0);
        assert_eq!(app.manual_pair_input, "192.0.2.1");

        clean_up(&node, dir);
    }

    fn transfer_progress(transfer_id: &str, finished: bool) -> TransferProgress {
        TransferProgress {
            transfer_id: transfer_id.to_string(),
            peer_name: "desktop".to_string(),
            direction: dropline_core::TransferDirection::Send,
            current_file: "photo.jpg".to_string(),
            files_done: 0,
            files_total: 1,
            bytes_done: 0,
            bytes_total: 1024,
            file_bytes_done: 0,
            file_bytes_total: 1024,
            finished,
            error: None,
            saved: Vec::new(),
            backup: false,
        }
    }

    #[tokio::test]
    async fn a_second_drop_waits_for_the_running_transfer_and_then_starts() {
        let (mut app, node, dir) = hidden_app("send-queue").await;
        app.selected_fp = Some("desktop".into());

        // With nothing in flight the drop starts straight away and nothing is queued.
        let task = app.send_files_task(vec![PathBuf::from("/tmp/first.bin")]);
        assert_eq!(task.units(), 1);
        assert!(app.send_queue.is_empty(), "{:?}", app.send_queue);

        // While a transfer is running, a second drop is queued behind it instead.
        app.active_transfer = Some(transfer_progress("running", false));
        let queued = vec![PathBuf::from("/tmp/second.bin")];
        let task = app.send_files_task(queued.clone());
        assert_eq!(task.units(), 0);
        assert_eq!(
            app.send_queue,
            std::collections::VecDeque::from([("desktop".to_string(), queued)])
        );
        assert_eq!(
            app.toast,
            Some(("Queued transfer (1 waiting)".to_string(), false))
        );

        // Progress on the running transfer leaves the queue untouched.
        let mut running = transfer_progress("running", false);
        running.bytes_done = 512;
        running.file_bytes_done = 512;
        assert_eq!(app.on_transfer_updated(running).units(), 0);
        assert_eq!(app.send_queue.len(), 1);

        // Finishing it pops the queued drop and starts it.
        let task = app.on_transfer_updated(transfer_progress("running", true));
        assert_eq!(task.units(), 1);
        assert!(app.send_queue.is_empty(), "{:?}", app.send_queue);
        assert_eq!(
            app.active_transfer.as_ref().map(|t| t.transfer_id.as_str()),
            Some("running")
        );

        clean_up(&node, dir);
    }

    #[test]
    fn only_paired_devices_are_chosen_automatically() {
        assert_eq!(
            choose_peer(&[peer("stranger", false, true)], None, false).as_deref(),
            None
        );
        let mixed = [peer("stranger", false, true), peer("mine", true, false)];
        assert_eq!(choose_peer(&mixed, None, false).as_deref(), Some("mine"));
        assert_eq!(
            choose_peer(&mixed, Some("stranger"), true).as_deref(),
            Some("stranger")
        );
        assert_eq!(
            choose_peer(&mixed, Some("stranger"), false).as_deref(),
            Some("mine")
        );
        let both_online = [peer("mine", true, true), peer("other", true, true)];
        assert_eq!(
            choose_peer(&both_online, Some("other"), false).as_deref(),
            Some("other")
        );
        let other_offline = [peer("mine", true, true), peer("other", true, false)];
        assert_eq!(
            choose_peer(&other_offline, Some("other"), false).as_deref(),
            Some("mine")
        );
        assert_eq!(
            choose_peer(&other_offline, Some("other"), true).as_deref(),
            Some("other")
        );
        assert_eq!(
            choose_peer(&[peer("mine", true, true)], Some("gone"), true).as_deref(),
            Some("mine")
        );
    }

    #[tokio::test]
    async fn each_switch_is_saved_at_once_without_a_message() {
        let (mut app, node, dir) = hidden_app("switches").await;

        for message in [
            Message::ToggleAutoAccept(false),
            Message::ToggleSyncClipboard(false),
            Message::ToggleSyncImagesTs(true),
            Message::ToggleNotifications(false),
            Message::ToggleUpdateCheck(false),
            Message::SetThemeMode(ThemeMode::Light),
            Message::SetAccent("#3B82F6".into()),
        ] {
            let before = app.cfg.clone();
            let task = app.update(message);
            assert_eq!(task.units(), 1);
            assert_ne!(app.cfg, before);
            wait_until_saved(&app, &node).await;
            let _ = app.update(Message::ConfigSaved(Ok(false)));
            assert_eq!(app.toast, None);
        }

        assert_eq!(dropline_core::config::load_config_from(&dir), app.cfg);
        clean_up(&node, dir);
    }

    #[tokio::test]
    async fn the_last_click_wins_and_later_clicks_wait_for_the_first_save() {
        let (mut app, node, dir) = hidden_app("last-click").await;

        assert_eq!(app.update(Message::ToggleSyncClipboard(false)).units(), 1);
        assert_eq!(app.update(Message::ToggleSyncClipboard(true)).units(), 0);
        assert_eq!(app.update(Message::ToggleNotifications(false)).units(), 0);
        assert_eq!(app.update(Message::ToggleSyncClipboard(false)).units(), 0);
        assert_eq!(app.update(Message::ToggleSyncClipboard(true)).units(), 0);

        let task = app.update(Message::ConfigSaved(Ok(false)));
        assert_eq!(task.units(), 1);
        wait_until_saved(&app, &node).await;
        assert_eq!(app.update(Message::ConfigSaved(Ok(false))).units(), 0);

        let saved = node.config().await;
        assert!(saved.sync_clipboard);
        assert!(!saved.notifications);
        assert_eq!(dropline_core::config::load_config_from(&dir), app.cfg);
        clean_up(&node, dir);
    }

    #[tokio::test]
    async fn a_half_typed_name_is_only_saved_by_the_save_button() {
        let (mut app, node, dir) = hidden_app("typed-name").await;
        let before_name = app.cfg.device_name.clone();
        let before_port = app.cfg.port;

        let _ = app.update(Message::SetDeviceName("Off".into()));
        let _ = app.update(Message::SetPort("50".into()));
        for message in [
            Message::ToggleNotifications(false),
            Message::DownloadDirPicked(Some(dir.join("new"))),
            Message::PhotoDirPicked(Some(dir.join("photos"))),
        ] {
            let _ = app.update(message);
            wait_until_saved(&app, &node).await;
            let _ = app.update(Message::ConfigSaved(Ok(false)));
            let saved = node.config().await;
            assert_eq!(saved.device_name, before_name);
            assert_eq!(saved.port, before_port);
        }

        assert_eq!(app.device_name_input, "Off");
        let _ = app.update(Message::SetDeviceName("Office".into()));
        let task = app.update(Message::SaveSettings);
        assert_eq!(task.units(), 1);
        wait_until_saved(&app, &node).await;
        let _ = app.update(Message::ConfigSaved(Ok(true)));

        assert_eq!(node.config().await.device_name, "Office");
        let (msg, is_error) = app.toast.clone().expect("a toast after saving");
        assert!(!is_error);
        assert!(msg.starts_with("Settings saved (quit Dropline"), "{msg}");
        clean_up(&node, dir);
    }

    #[tokio::test]
    async fn a_switch_goes_back_when_it_could_not_be_saved() {
        let (mut app, node, dir) = hidden_app("save-error").await;
        std::fs::remove_file(dir.join("config.json")).unwrap();
        std::fs::create_dir(dir.join("config.json")).unwrap();
        let before = app.cfg.clone();

        let _ = app.update(Message::SetThemeMode(ThemeMode::Light));
        let _ = app.update(Message::ToggleSyncClipboard(false));
        assert_ne!(app.cfg, before);

        let task = app.update(Message::ConfigSaved(Err("disk full".into())));
        assert_eq!(task.units(), 1);
        assert_eq!(app.toast, None);

        let _ = app.update(Message::ConfigSaved(Err("disk full".into())));
        assert_eq!(app.cfg, before);
        assert_eq!(app.cfg, node.config().await);
        assert_eq!(app.toast, Some(("disk full".to_string(), true)));
        assert_eq!(
            app.cached_palette,
            theme::resolve_theme(before.theme, &before.accent_hex).1
        );
        clean_up(&node, dir);
    }

    #[tokio::test]
    async fn opening_pair_tab_always_refreshes_uri_and_lan_ip() {
        let (mut app, node, dir) = hidden_app("pair-refresh").await;
        app.pairing_uri = "dropline://pair?v=1&name=Old&fp=aa&port=42420".into();
        app.lan_ip = None;

        let task = app.update(Message::SelectTab(Tab::Pair));
        assert_eq!(task.units(), 1);

        let _ = app.update(Message::PairingUriUpdated {
            uri: "dropline://pair?v=1&name=New&fp=aa&port=42420&lan=192.168.1.9".into(),
            lan_ip: Some("192.168.1.9".into()),
        });
        assert_eq!(app.lan_ip.as_deref(), Some("192.168.1.9"));
        assert!(app.pairing_uri.contains("192.168.1.9"));
        clean_up(&node, dir);
    }

    #[test]
    fn wayland_drop_zone_label_prompts_to_use_send_buttons() {
        assert_eq!(
            view::tabs::drop_zone_label(false, false, Some("Laptop")),
            "Send files to Laptop"
        );
        assert_eq!(
            view::tabs::drop_zone_label(false, false, None),
            "Select a device to send files"
        );
        assert_eq!(
            view::tabs::drop_zone_label(true, false, Some("Laptop")),
            "Drop files for Laptop"
        );
    }

    #[tokio::test]
    async fn settings_validate_device_name_and_expand_tilde_paths() {
        let (mut app, node, dir) = hidden_app("settings-val").await;
        let before = app.cfg.clone();

        // Blank device name is rejected.
        let _ = app.update(Message::SetDeviceName("   ".into()));
        let task = app.update(Message::SaveSettings);
        assert_eq!(task.units(), 0);
        assert_eq!(app.cfg, before);
        assert_eq!(
            app.toast,
            Some(("Device name cannot be empty".to_string(), true))
        );

        // Relative download/photo paths are rejected.
        let _ = app.update(Message::SetDeviceName("Workstation".into()));
        let _ = app.update(Message::SetDownloadDir("relative/downloads".into()));
        let task = app.update(Message::SaveSettings);
        assert_eq!(task.units(), 0);
        assert_eq!(app.cfg, before);
        assert!(matches!(app.toast, Some((_, true))));

        let _ = app.update(Message::SetDownloadDir("~/Downloads/Inbox".into()));
        let _ = app.update(Message::SetPhotoDir("relative/photos".into()));
        let task = app.update(Message::SaveSettings);
        assert_eq!(task.units(), 0);
        assert_eq!(app.cfg, before);

        // Valid tilde paths expand to absolute paths under home.
        let _ = app.update(Message::SetPhotoDir("~/Pictures/Dropline".into()));
        let task = app.update(Message::SaveSettings);
        assert_eq!(task.units(), 1);
        assert_eq!(app.cfg.device_name, "Workstation");
        assert!(app.cfg.download_dir.is_absolute());
        assert!(app.cfg.download_dir.ends_with("Downloads/Inbox"));
        assert!(
            app.cfg
                .photo_dir
                .as_ref()
                .is_some_and(|p| p.is_absolute() && p.ends_with("Pictures/Dropline"))
        );
        clean_up(&node, dir);
    }

    #[tokio::test]
    async fn incoming_transfer_completion_does_not_release_queued_send() {
        let (mut app, node, dir) = hidden_app("recv-queue").await;
        app.selected_fp = Some("desktop".into());

        // Start Send A and queue Send B.
        assert_eq!(
            app.send_files_task(vec![PathBuf::from("/tmp/a.bin")])
                .units(),
            1
        );
        let _ = app.on_transfer_updated(transfer_progress("send-a", false));
        assert_eq!(
            app.send_files_task(vec![PathBuf::from("/tmp/b.bin")])
                .units(),
            0
        );
        assert_eq!(app.send_queue.len(), 1);

        // An incoming receive finishes while Send A is still running.
        let mut incoming = transfer_progress("recv-1", true);
        incoming.direction = TransferDirection::Receive;
        let task = app.on_transfer_updated(incoming);
        assert_eq!(task.units(), 0);
        assert_eq!(app.send_queue.len(), 1);

        // Finishing Send A releases Send B.
        let task = app.on_transfer_updated(transfer_progress("send-a", true));
        assert_eq!(task.units(), 1);
        assert!(app.send_queue.is_empty());
        clean_up(&node, dir);
    }

    #[tokio::test]
    async fn the_shown_transfer_stays_until_it_is_over() {
        let (mut app, node, dir) = hidden_app("interleaved").await;
        let photo = |number: usize, finished| TransferProgress {
            peer_name: "phone".to_string(),
            direction: TransferDirection::Receive,
            files_done: number - usize::from(!finished),
            files_total: 3,
            bytes_done: 512,
            backup: true,
            ..transfer_progress(&format!("photo-{number}"), finished)
        };
        let sending = |finished| TransferProgress {
            bytes_done: 100,
            ..transfer_progress("send", finished)
        };
        let shown = |app: &DroplineApp| app.active_transfer.as_ref().unwrap().transfer_id.clone();

        for event in [photo(1, false), sending(false), photo(1, true)] {
            let _ = app.on_transfer_updated(event);
            assert_eq!(shown(&app), "photo-1");
            assert_eq!(app.transfer_started.as_ref().unwrap().0, "photo-1");
        }
        assert!(app.active_sends.contains("send"));

        // The next photo belongs to the same backup, although it is a transfer of its own.
        for event in [photo(2, false), sending(false), photo(2, true)] {
            let _ = app.on_transfer_updated(event);
            assert_eq!(shown(&app), "photo-2");
        }

        let _ = app.on_transfer_updated(photo(3, true));
        assert_eq!(shown(&app), "photo-3");
        for event in [sending(false), photo(1, false), sending(true)] {
            let _ = app.on_transfer_updated(event);
            assert_eq!(shown(&app), "send");
        }
        assert!(app.active_sends.is_empty());
        clean_up(&node, dir);
    }

    #[tokio::test]
    async fn transfers_whose_final_event_was_lost_do_not_block_later_ones() {
        use iced::futures::StreamExt;

        let (mut app, node, dir) = hidden_app("lost-events").await;
        let receiving = |id: &str| TransferProgress {
            direction: TransferDirection::Receive,
            ..transfer_progress(id, false)
        };
        let _ = app.on_transfer_updated(receiving("silent"));
        let _ = app.on_transfer_updated(transfer_progress("silent-send", false));
        app.selected_fp = Some("desktop".into());
        let _ = app.send_files_task(vec![PathBuf::from("/tmp/queued.bin")]);
        assert_eq!(app.send_queue.len(), 1);

        // Each failed send emits an event, more than the channel holds while nobody reads it.
        let mut events = Box::pin(node_event_stream(&NodeSub(node.clone())));
        for _ in 0..200 {
            let _ = node.send_files("nobody", vec![PathBuf::from("/x")]).await;
        }
        let first = events.next().await.unwrap();
        assert!(matches!(first, Message::NodeEventsLost), "{first:?}");
        let _ = app.update(first);
        assert!(app.active_transfer.is_none());
        assert!(app.send_queue.is_empty(), "{:?}", app.send_queue);
        assert!(app.in_flight_send_gen.is_some());

        let _ = app.on_transfer_updated(receiving("later"));
        assert_eq!(app.active_transfer.as_ref().unwrap().transfer_id, "later");

        // A result that is already on screen stays there.
        let _ = app.on_transfer_updated(transfer_progress("later", true));
        let _ = app.update(Message::NodeEventsLost);
        assert_eq!(app.active_transfer.as_ref().unwrap().transfer_id, "later");
        clean_up(&node, dir);
    }
}
