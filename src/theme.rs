use dropline_core::config::ThemeMode;
use iced::border::Radius;
use iced::theme::{self, Palette as IcedPalette};
use iced::widget::{button, container, scrollable, text_input};
use iced::{Background, Border, Color, Shadow, Theme};

pub const ACCENT_PRESETS: &[(&str, &str)] = &[
    ("Mono", "#E4E4E7"),
    ("Silver", "#A1A1AA"),
    ("Slate", "#64748B"),
    ("Violet", "#7C5CFF"),
    ("Indigo", "#6366F1"),
    ("Blue", "#3B82F6"),
    ("Cyan", "#06B6D4"),
    ("Emerald", "#10B981"),
    ("Amber", "#F59E0B"),
    ("Rose", "#F43F5E"),
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub dark: bool,
    pub surface: Color,
    pub panel_bg: Color,
    pub input_bg: Color,
    pub row_hover: Color,
    pub row_selected: Color,
    pub badge_bg: Color,
    pub border: Color,
    pub divider: Color,
    pub text: Color,
    pub muted: Color,
    pub accent: Color,
    pub accent_soft: Color,
    pub on_accent: Color,
    pub danger: Color,
    pub success: Color,
    pub warning: Color,
}

pub fn parse_hex_color(raw: &str) -> Color {
    let trimmed = raw.trim().trim_start_matches('#');
    let parsed = match trimmed.len() {
        3 if trimmed.bytes().all(|b| b.is_ascii_hexdigit()) => {
            let r = u8::from_str_radix(&trimmed[0..1], 16).ok().map(|v| v * 17);
            let g = u8::from_str_radix(&trimmed[1..2], 16).ok().map(|v| v * 17);
            let b = u8::from_str_radix(&trimmed[2..3], 16).ok().map(|v| v * 17);
            match (r, g, b) {
                (Some(r), Some(g), Some(b)) => Some((r, g, b)),
                _ => None,
            }
        }
        6 if trimmed.bytes().all(|b| b.is_ascii_hexdigit()) => {
            let r = u8::from_str_radix(&trimmed[0..2], 16).ok();
            let g = u8::from_str_radix(&trimmed[2..4], 16).ok();
            let b = u8::from_str_radix(&trimmed[4..6], 16).ok();
            match (r, g, b) {
                (Some(r), Some(g), Some(b)) => Some((r, g, b)),
                _ => None,
            }
        }
        _ => None,
    };
    let (r, g, b) = parsed.unwrap_or((0xE4, 0xE4, 0xE7));
    Color::from_rgb8(r, g, b)
}

fn readable_on_color(bg: Color) -> Color {
    let luminance = 0.2126 * bg.r + 0.7152 * bg.g + 0.0722 * bg.b;
    if luminance > 0.56 {
        Color::from_rgb8(0x11, 0x11, 0x16)
    } else {
        Color::WHITE
    }
}

pub fn with_alpha(color: Color, alpha: f32) -> Color {
    Color { a: alpha, ..color }
}

pub fn resolve_theme(mode: ThemeMode, accent_hex: &str) -> (Theme, Palette) {
    let dark = match mode {
        ThemeMode::Dark | ThemeMode::System => true,
        ThemeMode::Light => false,
    };
    let parsed_accent = parse_hex_color(accent_hex);
    let accent_luma =
        0.2126 * parsed_accent.r + 0.7152 * parsed_accent.g + 0.0722 * parsed_accent.b;
    let accent = if !dark && accent_luma > 0.78 {
        Color::from_rgb8(0x27, 0x27, 0x2A)
    } else {
        parsed_accent
    };
    let on_accent = readable_on_color(accent);

    let palette = if dark {
        Palette {
            dark: true,
            surface: Color::from_rgb8(0x12, 0x12, 0x15),
            panel_bg: Color::from_rgb8(0x19, 0x19, 0x1D),
            input_bg: Color::from_rgb8(0x1C, 0x1C, 0x21),
            row_hover: Color::from_rgba8(0xFF, 0xFF, 0xFF, 0.05),
            row_selected: with_alpha(accent, 0.12),
            badge_bg: Color::from_rgba8(0xFF, 0xFF, 0xFF, 0.055),
            border: Color::from_rgba8(0xFF, 0xFF, 0xFF, 0.09),
            divider: Color::from_rgba8(0xFF, 0xFF, 0xFF, 0.06),
            text: Color::from_rgb8(0xF3, 0xF4, 0xF6),
            muted: Color::from_rgb8(0x93, 0x93, 0x9E),
            accent,
            accent_soft: with_alpha(accent, 0.18),
            on_accent,
            danger: Color::from_rgb8(0xF8, 0x71, 0x71),
            success: Color::from_rgb8(0x34, 0xD3, 0x99),
            warning: Color::from_rgb8(0xF5, 0x9E, 0x0B),
        }
    } else {
        Palette {
            dark: false,
            surface: Color::from_rgb8(0xF7, 0xF8, 0xFB),
            panel_bg: Color::from_rgb8(0xFF, 0xFF, 0xFF),
            input_bg: Color::from_rgb8(0xFF, 0xFF, 0xFF),
            row_hover: Color::from_rgba8(0x11, 0x18, 0x27, 0.045),
            row_selected: with_alpha(accent, 0.10),
            badge_bg: Color::from_rgba8(0x11, 0x18, 0x27, 0.06),
            border: Color::from_rgba8(0x11, 0x18, 0x27, 0.11),
            divider: Color::from_rgba8(0x11, 0x18, 0x27, 0.075),
            text: Color::from_rgb8(0x14, 0x16, 0x1F),
            muted: Color::from_rgb8(0x61, 0x68, 0x7A),
            accent,
            accent_soft: with_alpha(accent, 0.14),
            on_accent,
            danger: Color::from_rgb8(0xDC, 0x26, 0x26),
            success: Color::from_rgb8(0x05, 0x96, 0x69),
            warning: Color::from_rgb8(0xD9, 0x77, 0x06),
        }
    };

    let iced_palette = IcedPalette {
        background: palette.surface,
        text: palette.text,
        primary: palette.accent,
        success: palette.success,
        danger: palette.danger,
        warning: palette.warning,
    };
    let name = if dark {
        "Dropline Dark"
    } else {
        "Dropline Light"
    };
    let theme = Theme::Custom(std::sync::Arc::new(theme::Custom::new(
        name.to_string(),
        iced_palette,
    )));
    (theme, palette)
}

pub fn window_frame(palette: Palette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(palette.surface)),
        border: Border::default(),
        shadow: Shadow::default(),
        text_color: Some(palette.text),
        snap: true,
    }
}

pub fn card_box(palette: Palette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(palette.panel_bg)),
        border: Border {
            color: palette.border,
            width: 1.0,
            radius: Radius::from(10.0),
        },
        shadow: Shadow::default(),
        text_color: Some(palette.text),
        snap: true,
    }
}

pub fn selected_card_box(palette: Palette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(palette.row_selected)),
        border: Border {
            color: with_alpha(palette.accent, 0.55),
            width: 1.0,
            radius: Radius::from(10.0),
        },
        shadow: Shadow::default(),
        text_color: Some(palette.text),
        snap: true,
    }
}

pub fn dropzone_box(palette: Palette, active: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(if active {
            palette.accent_soft
        } else {
            palette.panel_bg
        })),
        border: Border {
            color: if active {
                palette.accent
            } else {
                palette.border
            },
            width: if active { 1.5 } else { 1.0 },
            radius: Radius::from(10.0),
        },
        shadow: Shadow::default(),
        text_color: Some(palette.text),
        snap: true,
    }
}

pub fn banner_box(palette: Palette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(palette.accent_soft)),
        border: Border {
            color: with_alpha(palette.accent, 0.45),
            width: 1.0,
            radius: Radius::from(10.0),
        },
        shadow: Shadow::default(),
        text_color: Some(palette.text),
        snap: true,
    }
}

pub fn divider_bar(palette: Palette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(palette.divider)),
        ..Default::default()
    }
}

pub fn badge_chip(palette: Palette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(palette.badge_bg)),
        border: Border {
            color: palette.divider,
            width: 1.0,
            radius: Radius::from(5.0),
        },
        shadow: Shadow::default(),
        text_color: Some(palette.muted),
        snap: true,
    }
}

pub fn status_chip(_palette: Palette, color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(with_alpha(color, 0.12))),
        border: Border {
            color: with_alpha(color, 0.28),
            width: 1.0,
            radius: Radius::from(6.0),
        },
        shadow: Shadow::default(),
        text_color: Some(color),
        snap: true,
    }
}

pub fn kbd_chip(palette: Palette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(palette.badge_bg)),
        border: Border {
            color: palette.border,
            width: 1.0,
            radius: Radius::from(5.0),
        },
        shadow: Shadow::default(),
        text_color: Some(palette.muted),
        snap: true,
    }
}

pub fn tab_bar_box(palette: Palette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(palette.panel_bg)),
        border: Border {
            color: palette.divider,
            width: 1.0,
            radius: Radius::from(8.0),
        },
        shadow: Shadow::default(),
        text_color: Some(palette.muted),
        snap: true,
    }
}

pub fn tab_pill_box(palette: Palette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(palette.accent_soft)),
        border: Border {
            color: with_alpha(palette.accent, 0.38),
            width: 1.0,
            radius: Radius::from(6.0),
        },
        shadow: Shadow::default(),
        text_color: None,
        snap: true,
    }
}

pub fn qr_card_box() -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(Color::WHITE)),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: Radius::from(10.0),
        },
        shadow: Shadow::default(),
        text_color: None,
        snap: true,
    }
}

pub fn primary_button(palette: Palette) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered => with_alpha(palette.accent, 0.88),
            button::Status::Pressed => with_alpha(palette.accent, 0.76),
            button::Status::Disabled => with_alpha(palette.accent, 0.35),
            _ => palette.accent,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: palette.on_accent,
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: Radius::from(7.0),
            },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

pub fn subtle_button(palette: Palette) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered => palette.row_hover,
            button::Status::Pressed => with_alpha(palette.text, 0.09),
            _ => palette.badge_bg,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: if matches!(status, button::Status::Disabled) {
                with_alpha(palette.muted, 0.5)
            } else {
                palette.text
            },
            border: Border {
                color: palette.border,
                width: 1.0,
                radius: Radius::from(7.0),
            },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

pub fn danger_button(palette: Palette) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered => with_alpha(palette.danger, 0.22),
            button::Status::Pressed => with_alpha(palette.danger, 0.30),
            _ => with_alpha(palette.danger, 0.12),
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: palette.danger,
            border: Border {
                color: with_alpha(palette.danger, 0.35),
                width: 1.0,
                radius: Radius::from(7.0),
            },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

pub fn ghost_tab_button(
    palette: Palette,
    active: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| button::Style {
        background: None,
        text_color: if active || matches!(status, button::Status::Hovered) {
            palette.text
        } else {
            palette.muted
        },
        border: Border::default(),
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn text_input_style(
    palette: Palette,
) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    move |_, status| {
        let border_color = match status {
            text_input::Status::Focused { .. } => with_alpha(palette.accent, 0.65),
            text_input::Status::Hovered => with_alpha(palette.text, 0.22),
            _ => palette.border,
        };
        text_input::Style {
            background: Background::Color(palette.input_bg),
            border: Border {
                color: border_color,
                width: 1.0,
                radius: Radius::from(7.0),
            },
            icon: palette.muted,
            placeholder: with_alpha(palette.muted, 0.7),
            value: palette.text,
            selection: palette.accent_soft,
        }
    }
}

pub fn scrollable_style(
    palette: Palette,
) -> impl Fn(&Theme, scrollable::Status) -> scrollable::Style {
    move |_, status| {
        let scroller_color = match status {
            scrollable::Status::Hovered { .. } | scrollable::Status::Dragged { .. } => {
                with_alpha(palette.muted, 0.55)
            }
            _ => with_alpha(palette.muted, 0.25),
        };
        scrollable::Style {
            container: container::Style::default(),
            vertical_rail: scrollable::Rail {
                background: None,
                border: Border::default(),
                scroller: scrollable::Scroller {
                    background: Background::Color(scroller_color),
                    border: Border {
                        color: Color::TRANSPARENT,
                        width: 0.0,
                        radius: Radius::from(4.0),
                    },
                },
            },
            horizontal_rail: scrollable::Rail {
                background: None,
                border: Border::default(),
                scroller: scrollable::Scroller {
                    background: Background::Color(scroller_color),
                    border: Border {
                        color: Color::TRANSPARENT,
                        width: 0.0,
                        radius: Radius::from(4.0),
                    },
                },
            },
            gap: None,
            auto_scroll: scrollable::AutoScroll {
                background: Background::Color(palette.panel_bg),
                border: Border::default(),
                shadow: Shadow::default(),
                icon: palette.muted,
            },
        }
    }
}

pub fn swatch_button(
    hex: &str,
    selected: bool,
    palette: Palette,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    let color = parse_hex_color(hex);
    move |_, status| button::Style {
        background: Some(Background::Color(color)),
        text_color: Color::TRANSPARENT,
        border: Border {
            color: if selected {
                palette.text
            } else if matches!(status, button::Status::Hovered) {
                with_alpha(palette.text, 0.55)
            } else {
                palette.border
            },
            width: if selected { 2.0 } else { 1.0 },
            radius: Radius::from(99.0),
        },
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn progress_bar_bg(palette: Palette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(palette.badge_bg)),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: Radius::from(4.0),
        },
        shadow: Shadow::default(),
        text_color: None,
        snap: true,
    }
}

pub fn progress_bar_fill(palette: Palette, error: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(if error {
            palette.danger
        } else {
            palette.accent
        })),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: Radius::from(4.0),
        },
        shadow: Shadow::default(),
        text_color: None,
        snap: true,
    }
}
