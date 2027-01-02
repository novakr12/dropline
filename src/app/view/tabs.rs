use super::*;
use crate::theme::ACCENT_PRESETS;
use dropline_core::config::ThemeMode;
use dropline_core::{ActivityKind, LinkKind, short_fingerprint};
use iced::ContentFit;
use iced::widget::column;
use iced::widget::{checkbox, image, scrollable};

pub(in crate::app) fn drop_zone_label(
    file_drop_supported: bool,
    drag_active: bool,
    peer_name: Option<&str>,
) -> String {
    if !file_drop_supported {
        return match peer_name {
            Some(name) => format!("Send files to {name}"),
            None => "Select a device to send files".to_string(),
        };
    }
    if drag_active {
        "Release to send files".to_string()
    } else if let Some(name) = peer_name {
        format!("Drop files for {name}")
    } else {
        "Drop files to send".to_string()
    }
}

impl DroplineApp {
    pub(super) fn view_devices(&self, palette: Palette) -> Element<'_, Message> {
        let drop_text = drop_zone_label(
            self.file_drop_supported,
            self.drag_active,
            self.selected_peer().map(|p| p.name.as_str()),
        );

        let dropzone = container(
            row![
                text(drop_text).size(13).color(palette.text),
                Space::new().width(Length::Fill),
                button(text("Send Folder").size(12))
                    .padding([6, 12])
                    .style(theme::subtle_button(palette))
                    .on_press(Message::PickFolderToSend),
                button(text("Send Files").size(12))
                    .padding([6, 12])
                    .style(theme::primary_button(palette))
                    .on_press(Message::PickFiles),
            ]
            .align_y(Alignment::Center)
            .spacing(12),
        )
        .padding([10, 14])
        .width(Length::Fill)
        .style(theme::dropzone_box(palette, self.drag_active));

        let mut list_col = column![].spacing(8);
        if self.peers.is_empty() {
            list_col = list_col.push(
                container(text("No devices found").size(13).color(palette.muted))
                    .padding([16, 14])
                    .width(Length::Fill)
                    .style(theme::card_box(palette)),
            );
        } else {
            for peer in &self.peers {
                let selected = self
                    .selected_fp
                    .as_deref()
                    .is_some_and(|fp| fp.eq_ignore_ascii_case(&peer.fingerprint));
                let link_badge = match peer.primary_link() {
                    Some(LinkKind::Lan) => ("LAN", palette.success),
                    Some(LinkKind::Tailscale) => ("Tailscale", palette.accent),
                    _ => ("Direct", palette.muted),
                };
                let status_label = if peer.online { "Online" } else { "Offline" };
                let status_color = if peer.online {
                    palette.success
                } else {
                    palette.muted
                };
                let fp = peer.fingerprint.clone();

                let mut actions = row![].spacing(6).align_y(Alignment::Center);
                if peer.paired {
                    actions = actions
                        .push(
                            button(text("Clip").size(11))
                                .padding([4, 9])
                                .style(theme::subtle_button(palette))
                                .on_press(Message::SendClipboard(fp.clone())),
                        )
                        .push(
                            button(text("Unpair").size(11))
                                .padding([4, 9])
                                .style(theme::danger_button(palette))
                                .on_press(Message::UnpairPeer(fp.clone())),
                        );
                } else {
                    let pairing_this = self.active_pair.as_ref().is_some_and(|p| {
                        p.peer_fp
                            .as_deref()
                            .is_some_and(|pfp| pfp.eq_ignore_ascii_case(&peer.fingerprint))
                    });
                    let btn = if pairing_this {
                        button(text("Pairing…").size(11))
                            .padding([4, 10])
                            .style(theme::subtle_button(palette))
                    } else if self.active_pair.is_some() {
                        button(text("Pair").size(11))
                            .padding([4, 10])
                            .style(theme::subtle_button(palette))
                    } else {
                        button(text("Pair").size(11))
                            .padding([4, 10])
                            .style(theme::primary_button(palette))
                            .on_press(Message::PairWithPeer(fp.clone()))
                    };
                    actions = actions.push(btn);
                }

                let card = button(
                    row![
                        column![
                            row![
                                text(&peer.name)
                                    .size(13)
                                    .font(semibold())
                                    .color(palette.text),
                                container(text(peer.os.label()).size(10))
                                    .padding([2, 6])
                                    .style(theme::badge_chip(palette)),
                                container(text(link_badge.0).size(10).color(link_badge.1))
                                    .padding([2, 6])
                                    .style(theme::status_chip(palette, link_badge.1)),
                                container(text(status_label).size(10).color(status_color))
                                    .padding([2, 6])
                                    .style(theme::status_chip(palette, status_color)),
                            ]
                            .spacing(6)
                            .align_y(Alignment::Center),
                            text(format!(
                                "{}{}",
                                short_fingerprint(&peer.fingerprint),
                                peer.primary_host()
                                    .map(|h| format!("  ·  {h}"))
                                    .unwrap_or_default()
                            ))
                            .size(11)
                            .color(palette.muted),
                        ]
                        .width(Length::Fill)
                        .spacing(3),
                        actions,
                    ]
                    .align_y(Alignment::Center)
                    .spacing(10),
                )
                .width(Length::Fill)
                .padding([10, 12])
                .style(move |t, _| {
                    let s = if selected {
                        theme::selected_card_box(palette)(t)
                    } else {
                        theme::card_box(palette)(t)
                    };
                    button::Style {
                        background: s.background,
                        border: s.border,
                        text_color: palette.text,
                        shadow: s.shadow,
                        snap: true,
                    }
                })
                .on_press(Message::SelectPeer(fp));

                list_col = list_col.push(card);
            }
        }

        let mut col = column![dropzone].spacing(10).height(Length::Fill);
        col = col.push(
            scrollable(list_col)
                .height(Length::Fill)
                .style(theme::scrollable_style(palette)),
        );

        if let Some(ref prog) = self.active_transfer {
            let started = self
                .transfer_started
                .as_ref()
                .filter(|(id, _)| id == &prog.transfer_id)
                .map(|(_, t)| *t);
            col = col.push(transfer_card(prog, started, self.send_queue.len(), palette));
        }

        let quick_bar = container(
            row![
                text_input("Note or https:// link…", &self.quick_text)
                    .size(12)
                    .padding([7, 10])
                    .style(theme::text_input_style(palette))
                    .on_input(Message::QuickTextChanged)
                    .on_submit(Message::SendNote),
                button(text("Note").size(12))
                    .padding([6, 12])
                    .style(theme::subtle_button(palette))
                    .on_press(Message::SendNote),
                button(text("Open Link").size(12))
                    .padding([6, 12])
                    .style(theme::primary_button(palette))
                    .on_press(Message::SendUrl),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([8, 10])
        .width(Length::Fill)
        .style(theme::card_box(palette));

        col.push(quick_bar).into()
    }

    pub(super) fn view_activity(&self, palette: Palette) -> Element<'_, Message> {
        if self.activity.is_empty() {
            return scrollable(
                container(text("No activity yet").size(13).color(palette.muted))
                    .padding([16, 14])
                    .width(Length::Fill)
                    .style(theme::card_box(palette)),
            )
            .height(Length::Fill)
            .style(theme::scrollable_style(palette))
            .into();
        }

        let mut list = column![].spacing(6);
        for item in &self.activity {
            let mut actions = row![].spacing(6);
            let copy_text = item.full_text.as_deref().or_else(|| {
                matches!(
                    item.kind,
                    ActivityKind::NoteReceived
                        | ActivityKind::NoteSent
                        | ActivityKind::UrlReceived
                        | ActivityKind::UrlSent
                )
                .then_some(item.summary.as_str())
            });
            if let Some(full) = copy_text {
                actions = actions.push(
                    button(text("Copy").size(11))
                        .padding([3, 8])
                        .style(theme::subtle_button(palette))
                        .on_press(Message::CopyText(full.to_string())),
                );
            }
            let expanded_full = item
                .full_text
                .as_deref()
                .filter(|f| *f != item.summary.as_str());
            let expanded = self.expanded_activity.contains(&item.id);
            if expanded_full.is_some() {
                actions = actions.push(
                    button(text(if expanded { "Hide" } else { "Show" }).size(11))
                        .padding([3, 8])
                        .style(theme::subtle_button(palette))
                        .on_press(Message::ToggleActivityExpand(item.id)),
                );
            }
            if !item.paths.is_empty() {
                let can_open = item.kind == ActivityKind::FileReceived;
                actions = actions.push(open_buttons(&item.paths, can_open, palette));
            }

            let body_text = match expanded_full {
                Some(full) if expanded => full,
                _ => item.summary.as_str(),
            };

            list = list.push(
                container(
                    row![
                        column![
                            row![
                                container(text(item.kind.label()).size(10))
                                    .padding([2, 6])
                                    .style(theme::badge_chip(palette)),
                                text(&item.peer_name).size(12).color(palette.text),
                                text(&item.detail).size(11).color(palette.muted),
                            ]
                            .spacing(6)
                            .align_y(Alignment::Center),
                            text(body_text).size(12).color(palette.text),
                        ]
                        .width(Length::Fill)
                        .spacing(3),
                        actions,
                    ]
                    .align_y(Alignment::Center)
                    .spacing(8),
                )
                .padding([9, 12])
                .width(Length::Fill)
                .style(theme::card_box(palette)),
            );
        }

        scrollable(list)
            .height(Length::Fill)
            .style(theme::scrollable_style(palette))
            .into()
    }

    pub(super) fn view_pair_and_settings(&self, palette: Palette) -> Element<'_, Message> {
        let qr_widget: Element<'_, Message> = if let Some(ref handle) = self.qr_image {
            container(
                image(handle.clone())
                    .width(Length::Fixed(126.0))
                    .height(Length::Fixed(126.0))
                    .content_fit(ContentFit::Contain)
                    .filter_method(image::FilterMethod::Nearest),
            )
            .width(Length::Fixed(138.0))
            .height(Length::Fixed(138.0))
            .center_x(Length::Fixed(138.0))
            .center_y(Length::Fixed(138.0))
            .style(theme::qr_card_box())
            .into()
        } else {
            container(text("QR unavailable").size(11).color(palette.muted))
                .width(Length::Fixed(138.0))
                .height(Length::Fixed(138.0))
                .center_x(Length::Fixed(138.0))
                .center_y(Length::Fixed(138.0))
                .style(theme::badge_chip(palette))
                .into()
        };

        let lan_str = self.lan_ip.as_deref().unwrap_or("Unavailable");
        let ts_str = self
            .tailscale_self
            .as_ref()
            .and_then(|t| t.ip.as_deref())
            .unwrap_or("Not connected");

        let pair_card = container(
            column![
                row![
                    qr_widget,
                    column![
                        text("Pair this device")
                            .size(14)
                            .font(semibold())
                            .color(palette.text),
                        text(format!(
                            "Fingerprint: {}",
                            short_fingerprint(&self.node.identity().fingerprint)
                        ))
                        .size(11)
                        .color(palette.muted),
                        text(format!("LAN: {lan_str}:{}", self.node.local_addr().port()))
                            .size(11)
                            .color(palette.muted),
                        text(format!("Tailscale: {ts_str}"))
                            .size(11)
                            .color(palette.muted),
                        Space::new().height(Length::Fixed(4.0)),
                        button(text("Copy Pair URI").size(12))
                            .padding([6, 12])
                            .style(theme::primary_button(palette))
                            .on_press(Message::CopyPairingUri),
                    ]
                    .spacing(4),
                ]
                .spacing(16)
                .align_y(Alignment::Center),
                row![
                    text_input("dropline://pair?... or host:port", &self.manual_pair_input)
                        .size(12)
                        .padding([7, 10])
                        .style(theme::text_input_style(palette))
                        .on_input(Message::ManualPairChanged)
                        .on_submit(Message::SubmitManualPair),
                    if self.active_pair.is_some() {
                        button(text("Pairing…").size(12))
                            .padding([6, 12])
                            .style(theme::subtle_button(palette))
                    } else {
                        button(text("Connect & Pair").size(12))
                            .padding([6, 12])
                            .style(theme::subtle_button(palette))
                            .on_press(Message::SubmitManualPair)
                    },
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(12),
        )
        .padding([14, 14])
        .width(Length::Fill)
        .style(theme::card_box(palette));

        let mut swatches = row![].spacing(6).align_y(Alignment::Center);
        for (_, hex) in ACCENT_PRESETS {
            let selected = self.cfg.accent_hex.eq_ignore_ascii_case(hex);
            swatches = swatches.push(
                button(
                    Space::new()
                        .width(Length::Fixed(18.0))
                        .height(Length::Fixed(18.0)),
                )
                .padding(0)
                .width(Length::Fixed(20.0))
                .height(Length::Fixed(20.0))
                .style(theme::swatch_button(hex, selected, palette))
                .on_press(Message::SetAccent((*hex).to_string())),
            );
        }

        let is_dark = self.cfg.theme == ThemeMode::Dark;
        let is_light = self.cfg.theme == ThemeMode::Light;

        let settings_card = container(
            column![
                text("Settings")
                    .size(14)
                    .font(semibold())
                    .color(palette.text),
                row![
                    column![
                        text("Device Name").size(11).color(palette.muted),
                        text_input("Device name", &self.device_name_input)
                            .size(12)
                            .padding([6, 9])
                            .style(theme::text_input_style(palette))
                            .on_input(Message::SetDeviceName),
                    ]
                    .width(Length::FillPortion(3))
                    .spacing(3),
                    column![
                        text("Port").size(11).color(palette.muted),
                        text_input("42420", &self.port_input)
                            .size(12)
                            .padding([6, 9])
                            .style(theme::text_input_style(palette))
                            .on_input(Message::SetPort),
                    ]
                    .width(Length::FillPortion(1))
                    .spacing(3),
                ]
                .spacing(10),
                folder_field(
                    palette,
                    "Download Directory",
                    "~/Downloads/Dropline",
                    &self.download_dir_input,
                    Message::SetDownloadDir,
                    Message::PickDownloadDir,
                ),
                folder_field(
                    palette,
                    "Photo Backup Folder",
                    &self.cfg.download_dir.join("Photos").to_string_lossy(),
                    &self.photo_dir_input,
                    Message::SetPhotoDir,
                    Message::PickPhotoDir,
                ),
                checkbox(self.cfg.auto_accept_paired)
                    .label("Auto-accept files from paired devices")
                    .size(15)
                    .text_size(12)
                    .on_toggle(Message::ToggleAutoAccept),
                text(
                    "When off, incoming transfers pause so you can accept to the default folder \
                     or pick another folder with Save to…."
                )
                .size(11)
                .color(palette.muted),
                checkbox(self.cfg.sync_clipboard)
                    .label("Sync clipboard with online paired devices")
                    .size(15)
                    .text_size(12)
                    .on_toggle(Message::ToggleSyncClipboard),
                checkbox(self.cfg.sync_clipboard_images_over_tailscale)
                    .label("Sync clipboard images over Tailscale")
                    .size(15)
                    .text_size(12)
                    .on_toggle(Message::ToggleSyncImagesTs),
                checkbox(self.cfg.notifications)
                    .label("Desktop notifications")
                    .size(15)
                    .text_size(12)
                    .on_toggle(Message::ToggleNotifications),
                updates::CHECKS_DAILY.then(|| {
                    checkbox(self.cfg.check_for_updates)
                        .label("Check for updates once a day")
                        .size(15)
                        .text_size(12)
                        .on_toggle(Message::ToggleUpdateCheck)
                }),
                row![
                    text("Theme").size(11).color(palette.muted),
                    button(text("Dark").size(11))
                        .padding([4, 10])
                        .style(move |t, s| {
                            if is_dark {
                                theme::primary_button(palette)(t, s)
                            } else {
                                theme::subtle_button(palette)(t, s)
                            }
                        })
                        .on_press(Message::SetThemeMode(ThemeMode::Dark)),
                    button(text("Light").size(11))
                        .padding([4, 10])
                        .style(move |t, s| {
                            if is_light {
                                theme::primary_button(palette)(t, s)
                            } else {
                                theme::subtle_button(palette)(t, s)
                            }
                        })
                        .on_press(Message::SetThemeMode(ThemeMode::Light)),
                    Space::new().width(Length::Fill),
                    swatches,
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                row![
                    Space::new().width(Length::Fill),
                    button(text("Save Settings").size(12))
                        .padding([6, 14])
                        .style(theme::primary_button(palette))
                        .on_press(Message::SaveSettings),
                ],
            ]
            .spacing(10),
        )
        .padding([14, 14])
        .width(Length::Fill)
        .style(theme::card_box(palette));

        scrollable(column![pair_card, settings_card, self.view_version_card(palette)].spacing(12))
            .height(Length::Fill)
            .style(theme::scrollable_style(palette))
            .into()
    }

    pub(super) fn view_version_card(&self, palette: Palette) -> Element<'_, Message> {
        let mut label = format!("Dropline v{}", env!("CARGO_PKG_VERSION"));
        match &self.update_check {
            UpdateCheck::Idle => {}
            UpdateCheck::Checking => label.push_str(" · Checking for updates…"),
            UpdateCheck::UpToDate => label.push_str(" · You're up to date."),
            UpdateCheck::Available(version) => {
                label.push_str(&format!(" · Version {version} is out."));
            }
            UpdateCheck::Failed(err) => label.push_str(&format!(" · {err}")),
        }
        let color = match self.update_check {
            UpdateCheck::Failed(_) => palette.danger,
            _ => palette.muted,
        };

        let mut actions = row![].spacing(8).align_y(Alignment::Center);
        if let UpdateCheck::Available(_) = self.update_check {
            actions = actions.push(
                button(text("Download").size(12))
                    .padding([6, 14])
                    .style(theme::primary_button(palette))
                    .on_press(Message::OpenDownloads),
            );
        }
        actions = actions.push(if self.update_check == UpdateCheck::Checking {
            button(text("Checking…").size(12))
                .padding([6, 12])
                .style(theme::subtle_button(palette))
        } else {
            button(text("Check for updates").size(12))
                .padding([6, 12])
                .style(theme::subtle_button(palette))
                .on_press(Message::CheckForUpdates)
        });

        container(
            row![
                text(label).size(12).color(color).width(Length::Fill),
                actions
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([10, 14])
        .width(Length::Fill)
        .style(theme::card_box(palette))
        .into()
    }
}
