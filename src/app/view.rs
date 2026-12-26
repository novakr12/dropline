use super::{DroplineApp, Message, TAB_BAR_HEIGHT, TAB_BAR_WIDTH, TAB_WIDTH, Tab};
use crate::theme::{self, ACCENT_PRESETS, Palette};
use dropline_core::config::ThemeMode;
use dropline_core::node::{PairStage, PendingKind};
use dropline_core::updates::{self, UpdateCheck};
use dropline_core::{
    ActivityKind, LinkKind, TransferDirection, TransferProgress, format_bytes, short_fingerprint,
};
use iced::font::{self, Font};
use iced::widget::{
    Space, button, checkbox, column, container, image, row, scrollable, stack, text, text_input,
};
use iced::window;
use iced::{Alignment, ContentFit, Element, Length, Padding};
use std::path::PathBuf;

fn semibold() -> Font {
    Font {
        weight: font::Weight::Semibold,
        ..Font::DEFAULT
    }
}

fn medium() -> Font {
    Font {
        weight: font::Weight::Medium,
        ..Font::DEFAULT
    }
}

fn folder_field<'a>(
    palette: Palette,
    label: &'a str,
    placeholder: &str,
    value: &str,
    on_input: fn(String) -> Message,
    on_pick: Message,
) -> Element<'a, Message> {
    column![
        text(label).size(11).color(palette.muted),
        row![
            text_input(placeholder, value)
                .width(Length::Fill)
                .size(12)
                .padding([6, 9])
                .style(theme::text_input_style(palette))
                .on_input(on_input),
            button(text("Choose…").size(12))
                .padding([6, 12])
                .style(theme::subtle_button(palette))
                .on_press(on_pick),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    ]
    .spacing(3)
    .into()
}

fn open_buttons<'a>(paths: &[PathBuf], can_open: bool, palette: Palette) -> Element<'a, Message> {
    let mut buttons = row![].spacing(6);
    if can_open && paths.len() == 1 {
        buttons = buttons.push(
            button(text("Open").size(11))
                .padding([3, 8])
                .style(theme::subtle_button(palette))
                .on_press(Message::OpenFile(paths[0].clone())),
        );
    }
    if let Some(first) = paths.first() {
        buttons = buttons.push(
            button(text("Open Folder").size(11))
                .padding([3, 8])
                .style(theme::subtle_button(palette))
                .on_press(Message::OpenFolder(first.clone())),
        );
    }
    buttons.into()
}

fn rule<'a>(palette: Palette) -> Element<'a, Message> {
    container(Space::new().height(1))
        .width(Length::Fill)
        .style(theme::divider_bar(palette))
        .into()
}

fn progress_bar<'a>(
    ratio: f32,
    height: f32,
    error: bool,
    palette: Palette,
) -> Element<'a, Message> {
    let fill_units = (ratio * 1000.0).round() as u16;
    let bar_row = if fill_units == 0 {
        row![container(Space::new().height(Length::Fixed(height))).width(Length::Fill)]
    } else if fill_units >= 1000 {
        row![
            container(Space::new().height(Length::Fixed(height)))
                .width(Length::Fill)
                .style(theme::progress_bar_fill(palette, error)),
        ]
    } else {
        row![
            container(Space::new().height(Length::Fixed(height)))
                .width(Length::FillPortion(fill_units))
                .style(theme::progress_bar_fill(palette, error)),
            container(Space::new().height(Length::Fixed(height)))
                .width(Length::FillPortion(1000 - fill_units)),
        ]
    };

    container(bar_row)
        .width(Length::Fill)
        .style(theme::progress_bar_bg(palette))
        .into()
}

fn transfer_card<'a>(prog: &'a TransferProgress, palette: Palette) -> Element<'a, Message> {
    let several = prog.files_total > 1;
    let ratio = prog.fraction();
    let sending = prog.direction == TransferDirection::Send;
    let dir_label = match prog.direction {
        TransferDirection::Send => "Sending",
        TransferDirection::Receive => "Receiving",
    };
    let title = if let Some(ref err) = prog.error {
        format!("Failed: {err}")
    } else if prog.is_over() {
        if prog.backup {
            format!("Photo backup complete · {}", prog.peer_name)
        } else {
            format!("{dir_label} complete · {}", prog.peer_name)
        }
    } else if prog.current_file == "Preparing…" {
        format!("Preparing transfer to {}…", prog.peer_name)
    } else if prog.backup {
        format!("Backing up photos from {}", prog.peer_name)
    } else if several {
        if sending {
            format!("Sending {} files to {}", prog.files_total, prog.peer_name)
        } else {
            format!(
                "Receiving {} files from {}",
                prog.files_total, prog.peer_name
            )
        }
    } else if sending {
        format!("Sending {} to {}", prog.file_label(), prog.peer_name)
    } else {
        format!("Receiving {} from {}", prog.file_label(), prog.peer_name)
    };

    let size_text = if several {
        format!("{}%", (ratio * 100.0).floor() as u32)
    } else {
        format!(
            "{} / {}",
            format_bytes(prog.bytes_done),
            format_bytes(prog.bytes_total)
        )
    };

    let mut header_row = row![
        text(title).size(12).color(palette.text),
        Space::new().width(Length::Fill),
        text(size_text).size(11).color(palette.muted),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    if prog.is_over() {
        if !prog.saved.is_empty() {
            header_row = header_row.push(open_buttons(&prog.saved, true, palette));
        }
        header_row = header_row.push(
            button(text("×").size(12))
                .padding([1, 6])
                .style(theme::subtle_button(palette))
                .on_press(Message::DismissTransfer),
        );
    }

    let mut body = column![
        header_row,
        progress_bar(ratio, 6.0, prog.error.is_some(), palette),
    ]
    .spacing(6);

    if several && !prog.is_over() && prog.file_bytes_total > 0 {
        body = body
            .push(
                row![
                    container(
                        text(prog.file_label())
                            .size(11)
                            .color(palette.muted)
                            .wrapping(text::Wrapping::None)
                    )
                    .width(Length::Fill)
                    .clip(true),
                    text(format!(
                        "{} / {}",
                        format_bytes(prog.file_bytes_done),
                        format_bytes(prog.file_bytes_total)
                    ))
                    .size(11)
                    .color(palette.muted),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .push(progress_bar(prog.file_fraction(), 4.0, false, palette));
    }

    container(body)
        .padding([10, 12])
        .width(Length::Fill)
        .style(theme::card_box(palette))
        .into()
}

impl DroplineApp {
    pub fn view(&self, _id: window::Id) -> Element<'_, Message> {
        let palette = self.cached_palette;

        let header = self.view_header(palette);
        let tab_bar = self.view_tab_bar(palette);
        let pending_banners = self.view_pending(palette);

        let body: Element<'_, Message> = match self.tab {
            Tab::Devices => self.view_devices(palette),
            Tab::Activity => self.view_activity(palette),
            Tab::Pair => self.view_pair_and_settings(palette),
        };

        let mut content = column![header, tab_bar].spacing(12);
        if let Some(banners) = pending_banners {
            content = content.push(banners);
        }
        if let Some(pair_banner) = self.view_outgoing_pair(palette) {
            content = content.push(pair_banner);
        }
        content = content.push(body);
        if let Some((ref msg, is_err)) = self.toast {
            let color = if is_err {
                palette.danger
            } else {
                palette.success
            };
            let toast_bar = container(
                row![
                    text(msg).size(12).color(color),
                    Space::new().width(Length::Fill),
                    button(text("Dismiss").size(11))
                        .padding([3, 8])
                        .style(theme::subtle_button(palette))
                        .on_press(Message::DismissToast),
                ]
                .align_y(Alignment::Center)
                .spacing(8),
            )
            .padding([8, 12])
            .width(Length::Fill)
            .style(theme::status_chip(palette, color));
            content = content.push(toast_bar);
        }

        content = content.push(rule(palette));
        content = content.push(self.view_footer(palette));

        container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding([16, 20])
            .style(theme::window_frame(palette))
            .into()
    }

    fn view_header(&self, palette: Palette) -> Element<'_, Message> {
        let ts_chip: Element<'_, Message> = match &self.tailscale_self {
            Some(ts) if ts.online && ts.ip.is_some() => container(
                text(format!("Tailscale {}", ts.ip.as_deref().unwrap_or("")))
                    .size(11)
                    .color(palette.success),
            )
            .padding([4, 9])
            .style(theme::status_chip(palette, palette.success))
            .into(),
            _ => container(text("LAN Only").size(11).color(palette.muted))
                .padding([4, 9])
                .style(theme::badge_chip(palette))
                .into(),
        };

        let version_badge = container(
            container(
                text(format!("v{}", env!("CARGO_PKG_VERSION")))
                    .size(10)
                    .line_height(1.0),
            )
            .padding([2, 6])
            .style(theme::badge_chip(palette)),
        )
        .padding(Padding {
            top: 1.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        });

        let update_chip = match &self.update_check {
            UpdateCheck::Available(version) if updates::CHECKS_DAILY => Some(
                button(text(format!("v{version} is out")).size(10).line_height(1.0))
                    .padding([3, 7])
                    .style(theme::primary_button(palette))
                    .on_press(Message::OpenDownloads),
            ),
            _ => None,
        };

        row![
            column![
                row![
                    text("Dropline")
                        .size(18)
                        .line_height(1.0)
                        .font(semibold())
                        .color(palette.text),
                    version_badge,
                    update_chip,
                ]
                .spacing(7)
                .align_y(Alignment::Center),
                text(&self.cfg.device_name).size(11).color(palette.muted),
            ]
            .spacing(3),
            Space::new().width(Length::Fill),
            ts_chip,
            button(text("Refresh").size(12))
                .padding([5, 11])
                .style(theme::subtle_button(palette))
                .on_press(Message::Refresh),
        ]
        .align_y(Alignment::Center)
        .spacing(8)
        .into()
    }

    fn view_tab_bar(&self, palette: Palette) -> Element<'_, Message> {
        let labels = [
            (Tab::Devices, "Devices"),
            (Tab::Activity, "Activity"),
            (Tab::Pair, "Pair & Settings"),
        ];
        let mut btn_row = row![]
            .width(Length::Fixed(TAB_BAR_WIDTH))
            .height(Length::Fixed(TAB_BAR_HEIGHT));
        for (tab, label) in labels {
            let active = self.tab == tab;
            btn_row = btn_row.push(
                button(
                    container(text(label).size(12).font(if active {
                        medium()
                    } else {
                        Font::DEFAULT
                    }))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .center_x(Length::Fill)
                    .center_y(Length::Fill),
                )
                .width(Length::Fixed(TAB_WIDTH))
                .height(Length::Fixed(TAB_BAR_HEIGHT))
                .padding(0)
                .style(theme::ghost_tab_button(palette, active))
                .on_press(Message::SelectTab(tab)),
            );
        }

        let pill_x = (self.tab_pos * TAB_WIDTH + 3.0).round().max(3.0);
        let pill_layer = row![
            Space::new().width(Length::Fixed(pill_x)),
            container(Space::new())
                .width(Length::Fixed(TAB_WIDTH - 6.0))
                .height(Length::Fixed(TAB_BAR_HEIGHT - 6.0))
                .style(theme::tab_pill_box(palette)),
        ]
        .width(Length::Fixed(TAB_BAR_WIDTH))
        .height(Length::Fixed(TAB_BAR_HEIGHT))
        .align_y(Alignment::Center);

        let bar = container(stack![pill_layer, btn_row].clip(true))
            .width(Length::Fixed(TAB_BAR_WIDTH))
            .height(Length::Fixed(TAB_BAR_HEIGHT))
            .style(theme::tab_bar_box(palette));

        let online_count = self.peers.iter().filter(|p| p.online).count();
        row![
            bar,
            Space::new().width(Length::Fill),
            text(format!("{online_count} online"))
                .size(11)
                .color(palette.muted),
        ]
        .align_y(Alignment::Center)
        .into()
    }

    fn view_pending(&self, palette: Palette) -> Option<Element<'_, Message>> {
        if self.pending.is_empty() {
            return None;
        }
        let mut col = column![].spacing(8);
        for req in &self.pending {
            let detail = match &req.kind {
                PendingKind::Pair => format!("Wants to pair  ·  SAS {}", req.sas_code),
                PendingKind::ConfirmPair => {
                    format!("Accept only if the other device shows SAS {}", req.sas_code)
                }
                PendingKind::FileOffer {
                    files, total_bytes, ..
                } => {
                    if files.len() == 1 {
                        format!(
                            "Sending {} ({})",
                            files[0].rel_path,
                            format_bytes(*total_bytes)
                        )
                    } else {
                        format!(
                            "Sending {} files ({})",
                            files.len(),
                            format_bytes(*total_bytes)
                        )
                    }
                }
            };
            let id = req.id;
            col = col.push(
                container(
                    row![
                        column![
                            text(&req.peer_name).size(13).color(palette.text),
                            text(detail).size(11).color(palette.muted),
                        ]
                        .width(Length::Fill)
                        .spacing(2),
                        button(text("Decline").size(12))
                            .padding([5, 10])
                            .style(theme::danger_button(palette))
                            .on_press(Message::RespondRequest(id, false)),
                        button(text("Accept").size(12))
                            .padding([5, 12])
                            .style(theme::primary_button(palette))
                            .on_press(Message::RespondRequest(id, true)),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .padding([10, 12])
                .width(Length::Fill)
                .style(theme::banner_box(palette)),
            );
        }
        Some(col.into())
    }

    fn view_outgoing_pair(&self, palette: Palette) -> Option<Element<'_, Message>> {
        let p = self.active_pair.as_ref()?;
        let detail = match p.stage {
            PairStage::Connecting => "Connecting…",
            PairStage::WaitingForApproval => "Waiting for approval on the other device",
        };
        let badge: Element<'_, Message> = if let Some(ref sas) = p.sas_code {
            container(text(format!("SAS {sas}")).size(11).color(palette.accent))
                .padding([4, 8])
                .style(theme::status_chip(palette, palette.accent))
                .into()
        } else {
            container(text("Connecting…").size(11).color(palette.muted))
                .padding([4, 8])
                .style(theme::badge_chip(palette))
                .into()
        };
        Some(
            container(
                row![
                    column![
                        text(format!("Pairing with {}", p.target))
                            .size(13)
                            .color(palette.text),
                        text(detail).size(11).color(palette.muted),
                    ]
                    .width(Length::Fill)
                    .spacing(2),
                    badge,
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            )
            .padding([10, 12])
            .width(Length::Fill)
            .style(theme::banner_box(palette))
            .into(),
        )
    }

    fn view_devices(&self, palette: Palette) -> Element<'_, Message> {
        let drop_text = if self.drag_active {
            "Release to send files".to_string()
        } else if let Some(p) = self.selected_peer() {
            format!("Drop files for {}", p.name)
        } else {
            "Drop files to send".to_string()
        };

        let dropzone = container(
            row![
                text(drop_text).size(13).color(palette.text),
                Space::new().width(Length::Fill),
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
            col = col.push(transfer_card(prog, palette));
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

    fn view_activity(&self, palette: Palette) -> Element<'_, Message> {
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
            if matches!(
                item.kind,
                ActivityKind::NoteReceived
                    | ActivityKind::NoteSent
                    | ActivityKind::UrlReceived
                    | ActivityKind::UrlSent
            ) {
                actions = actions.push(
                    button(text("Copy").size(11))
                        .padding([3, 8])
                        .style(theme::subtle_button(palette))
                        .on_press(Message::CopyText(item.summary.clone())),
                );
            }
            if !item.paths.is_empty() {
                let can_open = item.kind == ActivityKind::FileReceived;
                actions = actions.push(open_buttons(&item.paths, can_open, palette));
            }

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
                            text(&item.summary).size(12).color(palette.text),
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

    fn view_pair_and_settings(&self, palette: Palette) -> Element<'_, Message> {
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

    fn view_version_card(&self, palette: Palette) -> Element<'_, Message> {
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

    fn view_footer(&self, palette: Palette) -> Element<'_, Message> {
        let chip = |k: &'static str, label: &'static str| {
            row![
                container(text(k).size(10).color(palette.muted))
                    .padding([1, 5])
                    .style(theme::kbd_chip(palette)),
                text(label).size(11).color(palette.muted),
            ]
            .spacing(5)
            .align_y(Alignment::Center)
        };
        row![
            chip("1-3", "Tabs"),
            chip("Ctrl+R", "Refresh"),
            chip("Esc", "Dismiss"),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .into()
    }
}
