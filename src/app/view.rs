use super::{DroplineApp, Message, TAB_BAR_HEIGHT, TAB_BAR_WIDTH, TAB_WIDTH, Tab};
use crate::theme::{self, Palette};
use dropline_core::node::{PairStage, PendingKind};
use dropline_core::updates::{self, UpdateCheck};
use dropline_core::{TransferDirection, TransferProgress, format_bytes};
use iced::font::{self, Font};
use iced::widget::{Space, button, column, container, row, stack, text, text_input};
use iced::window;
use iced::{Alignment, Element, Length, Padding};
use std::path::PathBuf;
use std::time::Instant;

pub(super) mod tabs;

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

fn format_speed_eta(bytes_done: u64, bytes_total: u64, started: Instant) -> Option<String> {
    let elapsed = started.elapsed().as_secs_f64();
    if elapsed < 0.35 || bytes_done == 0 {
        return None;
    }
    let rate = bytes_done as f64 / elapsed;
    if rate < 1.0 {
        return None;
    }
    let speed = format!("{}/s", format_bytes(rate as u64));
    if bytes_total > bytes_done {
        let eta_secs = ((bytes_total - bytes_done) as f64 / rate).ceil() as u64;
        let eta = if eta_secs >= 3600 {
            format!("{}h {}m", eta_secs / 3600, (eta_secs % 3600) / 60)
        } else if eta_secs >= 60 {
            format!("{}m {}s", eta_secs / 60, eta_secs % 60)
        } else {
            format!("{eta_secs}s")
        };
        Some(format!("{speed} · {eta} left"))
    } else {
        Some(speed)
    }
}

fn transfer_card<'a>(
    prog: &'a TransferProgress,
    started: Option<Instant>,
    queued: usize,
    palette: Palette,
) -> Element<'a, Message> {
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

    let speed_eta = if !prog.is_over() {
        started.and_then(|s| format_speed_eta(prog.bytes_done, prog.bytes_total, s))
    } else {
        None
    };

    let mut header_row = row![
        text(title).size(12).color(palette.text),
        Space::new().width(Length::Fill),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    if let Some(meta) = speed_eta {
        header_row = header_row.push(text(meta).size(11).color(palette.muted));
    }
    header_row = header_row.push(text(size_text).size(11).color(palette.muted));

    if queued > 0 {
        header_row = header_row.push(
            container(
                text(format!("+{queued} queued"))
                    .size(10)
                    .line_height(1.0)
                    .color(palette.muted),
            )
            .padding([2, 6])
            .style(theme::badge_chip(palette)),
        );
        header_row = header_row.push(
            button(text("Clear").size(10))
                .padding([1, 6])
                .style(theme::subtle_button(palette))
                .on_press(Message::ClearSendQueue),
        );
    }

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
    } else {
        header_row = header_row.push(
            button(text("Cancel").size(11))
                .padding([2, 8])
                .style(theme::danger_button(palette))
                .on_press(Message::CancelTransfer(prog.transfer_id.clone())),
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
            let mut actions = row![
                button(text("Decline").size(12))
                    .padding([5, 10])
                    .style(theme::danger_button(palette))
                    .on_press(Message::RespondRequest(id, false))
            ]
            .spacing(8)
            .align_y(Alignment::Center);
            if matches!(req.kind, PendingKind::FileOffer { .. }) {
                actions = actions.push(
                    button(text("Save to…").size(12))
                        .padding([5, 10])
                        .style(theme::subtle_button(palette))
                        .on_press(Message::PickRequestSaveDir(id)),
                );
            }
            actions = actions.push(
                button(text("Accept").size(12))
                    .padding([5, 12])
                    .style(theme::primary_button(palette))
                    .on_press(Message::RespondRequest(id, true)),
            );
            let mut banner_body = column![
                row![
                    column![
                        text(&req.peer_name).size(13).color(palette.text),
                        text(detail).size(11).color(palette.muted),
                    ]
                    .width(Length::Fill)
                    .spacing(2),
                    actions,
                ]
                .spacing(8)
                .align_y(Alignment::Center)
            ]
            .spacing(6);

            if matches!(req.kind, PendingKind::FileOffer { .. })
                && !self.cfg.recent_save_dirs.is_empty()
            {
                let mut recent_row = row![text("Recent:").size(10).color(palette.muted)]
                    .spacing(6)
                    .align_y(Alignment::Center);
                for dir in &self.cfg.recent_save_dirs {
                    let label = dir
                        .file_name()
                        .and_then(|n| n.to_str())
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| dir.display().to_string());
                    recent_row = recent_row.push(
                        button(text(label).size(10))
                            .padding([2, 7])
                            .style(theme::subtle_button(palette))
                            .on_press(Message::RequestSaveDirPicked(id, Some(dir.clone()))),
                    );
                }
                banner_body = banner_body.push(recent_row);
            }

            col = col.push(
                container(banner_body)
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
