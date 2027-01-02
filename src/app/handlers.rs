use super::*;

impl DroplineApp {
    pub(super) fn on_init_loaded(
        &mut self,
        peers: Vec<DiscoveredPeer>,
        uri: String,
        lan_ip: Option<String>,
        ts: Option<TailscaleSelf>,
    ) -> Task<Message> {
        self.peers = peers;
        self.lan_ip = lan_ip;
        self.tailscale_self = ts;
        self.set_pairing_uri(uri);
        self.update_selection();
        Task::none()
    }

    fn update_selection(&mut self) {
        let chosen = choose_peer(
            &self.peers,
            self.selected_fp.as_deref(),
            self.selected_by_user,
        );
        self.selected_by_user &= chosen == self.selected_fp;
        self.selected_fp = chosen;
    }

    pub(super) fn on_node_event(&mut self, ev: NodeEvent) -> Task<Message> {
        match ev {
            NodeEvent::ShowWindow => Task::none(),
            NodeEvent::PeersUpdated(list) => {
                self.peers = list;
                self.update_selection();
                Task::none()
            }
            NodeEvent::IncomingRequest(req) => {
                if self.cfg.notifications && !matches!(req.kind, PendingKind::ConfirmPair) {
                    let wants = match req.kind {
                        PendingKind::Pair | PendingKind::ConfirmPair => "wants to pair",
                        PendingKind::FileOffer { .. } => "wants to send you files",
                    };
                    send_notification("Dropline", &format!("{} {wants}", req.peer_name));
                }
                let show = if self.window_id.is_none() {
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
            NodeEvent::TransferUpdated(prog) => self.on_transfer_updated(prog),
            NodeEvent::ActivityAdded(item) => {
                self.activity.insert(0, item);
                self.activity.truncate(120);
                Task::none()
            }
            NodeEvent::TailscaleUpdated(ts) => {
                self.tailscale_self = ts;
                self.refresh_uri_task()
            }
        }
    }

    pub(super) fn on_tab_selected(&mut self, tab: Tab) -> Task<Message> {
        if self.tab == tab {
            return Task::none();
        }
        self.tab = tab;
        self.tab_target = tab.index() as f32;
        self.last_frame = Some(Instant::now());
        if tab == Tab::Pair {
            return self.refresh_uri_task();
        }
        Task::none()
    }

    pub(super) fn on_frame(&mut self, now: Instant) -> Task<Message> {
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

    pub(super) fn on_window_event(&mut self, ev: Event) -> Task<Message> {
        match ev {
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
        }
    }

    pub(super) fn on_send_clipboard(&mut self, fp: String) -> Task<Message> {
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

    pub(super) fn on_pair_with_peer(&mut self, fp: String) -> Task<Message> {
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
                let (trusted, code) = node.pair_target_named(&target, Some(&peer_name)).await?;
                Ok(format!("Paired with {} (SAS {code})", trusted.name))
            },
            Message::ActionDone,
        )
    }

    pub(super) fn on_unpair_peer(&mut self, fp: String) -> Task<Message> {
        let node = self.node.clone();
        Task::perform(
            async move {
                node.unpair(&fp).await?;
                Ok("Device unpaired".to_string())
            },
            Message::ActionDone,
        )
    }

    pub(super) fn on_submit_manual_pair(&mut self) -> Task<Message> {
        if self.active_pair.is_some() {
            return Task::none();
        }
        let target = self.manual_pair_input.trim().to_string();
        if target.is_empty() {
            return Task::none();
        }
        let typed = self.manual_pair_input.clone();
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
            move |result| Message::PairSubmitted {
                typed: typed.clone(),
                result,
            },
        )
    }

    pub(super) fn on_send_note(&mut self) -> Task<Message> {
        let Some(fp) = self.selected_fp.clone() else {
            self.set_toast("Select a paired device first", true);
            return Task::none();
        };
        let text = self.quick_text.trim().to_string();
        if text.is_empty() {
            return Task::none();
        }
        let typed = self.quick_text.clone();
        self.quick_text.clear();
        let node = self.node.clone();
        Task::perform(
            async move {
                let link = node.send_note(&fp, &text).await?;
                Ok(format!("Note sent via {}", link.label()))
            },
            move |result| Message::QuickSent {
                typed: typed.clone(),
                result,
            },
        )
    }

    pub(super) fn on_send_url(&mut self) -> Task<Message> {
        let Some(fp) = self.selected_fp.clone() else {
            self.set_toast("Select a paired device first", true);
            return Task::none();
        };
        let raw = self.quick_text.trim().to_string();
        if raw.is_empty() {
            return Task::none();
        }
        // Auto-prefix https:// when the user types a bare domain like example.com.
        let candidate =
            if !raw.contains("://") && !raw.contains(char::is_whitespace) && raw.contains('.') {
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
        let typed = self.quick_text.clone();
        self.quick_text.clear();
        let node = self.node.clone();
        Task::perform(
            async move {
                let link = node.send_url(&fp, &url).await?;
                Ok(format!("Link opened on peer via {}", link.label()))
            },
            move |result| Message::QuickSent {
                typed: typed.clone(),
                result,
            },
        )
    }

    pub(super) fn on_respond_request(&mut self, id: u64, accept: bool) -> Task<Message> {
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

    /// Let the user pick the folder an incoming transfer should land in, instead of the default
    /// download folder the Accept button would use.
    pub(super) fn on_pick_request_save_dir(&mut self, id: u64) -> Task<Message> {
        let initial = self.cfg.download_dir.clone();
        Task::perform(pick_folder_dialog(initial), move |picked| {
            Message::RequestSaveDirPicked(id, picked)
        })
    }

    pub(super) fn on_request_save_dir_picked(
        &mut self,
        id: u64,
        dir: Option<PathBuf>,
    ) -> Task<Message> {
        let Some(dir) = dir else {
            // Closing the picker leaves the prompt up, so the user can still answer it.
            return Task::none();
        };
        if !self.pending.iter().any(|r| r.id == id) {
            self.set_toast("Transfer request expired", true);
            return Task::none();
        }
        self.pending.retain(|r| r.id != id);
        self.cfg.record_recent_save_dir(dir.clone());
        let save_task = self.save_config(None);
        let node = self.node.clone();
        let respond_task = Task::perform(
            async move {
                node.respond_request_to(id, dir.clone()).await;
                Ok(format!("Saving to {}", dir.display()))
            },
            Message::ActionDone,
        );
        Task::batch([save_task, respond_task])
    }

    pub(super) fn on_copy_pairing_uri(&mut self) -> Task<Message> {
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

    pub(super) fn on_open_file(&mut self, path: PathBuf) -> Task<Message> {
        Task::perform(
            tokio::task::spawn_blocking(move || open_file(&path).map(ToString::to_string)),
            |r| Message::ActionDone(r.unwrap_or_else(|e| Err(e.to_string()))),
        )
    }

    pub(super) fn on_open_folder(&mut self, path: PathBuf) -> Task<Message> {
        Task::perform(
            tokio::task::spawn_blocking(move || {
                open_folder_of(&path).map(|_| "Opened folder".to_string())
            }),
            |r| Message::ActionDone(r.unwrap_or_else(|e| Err(e.to_string()))),
        )
    }

    pub(super) fn on_save_settings(&mut self) -> Task<Message> {
        let port = match self.port_input.trim().parse::<u16>() {
            Ok(port) if port > 0 => port,
            _ => {
                self.set_toast("Enter a port between 1 and 65535", true);
                return Task::none();
            }
        };
        let device_name = self.device_name_input.trim();
        if device_name.is_empty() {
            self.set_toast("Device name cannot be empty", true);
            return Task::none();
        }
        let download_dir_raw = self.download_dir_input.trim();
        let download_dir = if download_dir_raw.is_empty() {
            None
        } else {
            match dropline_core::config::resolve_user_dir(download_dir_raw) {
                Ok(path) => Some(path),
                Err(err) => {
                    self.set_toast(err, true);
                    return Task::none();
                }
            }
        };
        let photo_dir_raw = self.photo_dir_input.trim();
        let photo_dir = if photo_dir_raw.is_empty() {
            None
        } else {
            match dropline_core::config::resolve_user_dir(photo_dir_raw) {
                Ok(path) => Some(path),
                Err(err) => {
                    self.set_toast(err, true);
                    return Task::none();
                }
            }
        };
        self.cfg.port = port;
        self.cfg.device_name = device_name.to_string();
        self.device_name_input = self.cfg.device_name.clone();
        if let Some(dir) = download_dir {
            self.download_dir_input = dir.to_string_lossy().into_owned();
            self.cfg.download_dir = dir;
        }
        self.photo_dir_input = photo_dir
            .as_ref()
            .map(|dir| dir.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.cfg.photo_dir = photo_dir;
        self.save_config(Some("Settings saved"))
    }
}
