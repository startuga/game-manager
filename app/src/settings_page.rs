//! The Settings page (the sidebar's last page). Its Appearance card configures how the window
//! looks: Theme (Windows, Light, Dark, or pure-black OLED Black), Background (Mica, Mica Alt,
//! Acrylic, or Solid colour), Surface tint (None or Subtle accent wash), Accent colour (Windows'
//! or a Custom pure-Direct2D colour picker with 2D Saturation/Value pad, Hue bar, 12 preset
//! swatches, `#RRGGBB` input, and live contrast preview), Play button colour (Classic blue or
//! Accent), Windows 11 Window corners and Window border colour, Interface scale (Compact 90%,
//! Standard 100%, Comfortable 112%), and Animated covers (Automatic, Always, When hovered, Never).
//!
//! - **Each choice is a setting row** (`widgets::setting_row`) organized into clear groups with
//!   dividers and a `Reset to defaults` action in the header.
//! - **Saved** in `game-settings.json` (`gm_core::config::save_appearance`) in the background, and
//!   applied at once (`apply_appearance`): the palette the views draw with (`theme::set_palette`),
//!   and the window's look (`WindowCommand::Look`: dark/light frame, Windows 11 backdrop, window
//!   corners, border colour, and native Direct2D logical DPI scale). Live colour drags preview on
//!   every frame without writing to disk until release.
//! - **The first frame**: `main` reads the choice and Windows' look before the window opens
//!   (`starting_look`), so the window never flashes the wrong theme or scale first.
//! - **Windows' changes** follow live: the shell passes Windows' colour messages on
//!   (`App::look_changed`), and Windows' look is read again in the background (`WindowsChanged`,
//!   then `WindowsRead`).

use gm_core::appearance::{
    Accent, AnimatedCovers, Appearance, Backdrop, DEFAULT_CUSTOM_ACCENT, PlayButtonStyle,
    SurfaceTint, Theme, UiScale, WindowBorder, WindowCorners, WindowsLook, format_hex_rgb,
    hsv_to_rgb, parse_hex_rgb, rgb_to_hsv,
};
use windows_canvas::ColorF;

use crate::shell::ctx::{Ctx, WindowCommand};
use crate::shell::window::{self, BorderColor, Corners, Look};
use crate::ui::animation;
use crate::ui::color_picker::{AccentPicker, accent_picker, accent_swatch_pill};
use crate::ui::el::{El, col, row};
use crate::ui::theme::{self, glyph as g};
use crate::ui::widgets::{
    card, card_header_with, divider, icon_text_button, page_header, segmented, setting_row,
};
use crate::{GameManager, Message};

/// UI state for the custom accent colour picker. Keeping HSV separately ensures dragging to pure
/// white (`s = 0`) or black (`v = 0`) never loses the Hue bar's position.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AccentPickerState {
    pub hsv: (f32, f32, f32),
    pub hex: String,
    pub hex_valid: bool,
}

impl AccentPickerState {
    pub(crate) fn from_appearance(appearance: &Appearance) -> Self {
        let rgb = match appearance.accent {
            Accent::Custom(rgb) => rgb,
            Accent::Windows => DEFAULT_CUSTOM_ACCENT,
        };
        Self::from_rgb(rgb)
    }

    pub(crate) fn from_rgb(rgb: [u8; 3]) -> Self {
        Self {
            hsv: rgb_to_hsv(rgb),
            hex: format_hex_rgb(rgb),
            hex_valid: true,
        }
    }

    pub(crate) fn rgb(&self) -> [u8; 3] {
        hsv_to_rgb(self.hsv.0, self.hsv.1, self.hsv.2)
    }

    fn set_hsv(&mut self, h: f32, s: f32, v: f32) -> [u8; 3] {
        self.hsv = (h.rem_euclid(360.0), s.clamp(0.0, 1.0), v.clamp(0.0, 1.0));
        let rgb = self.rgb();
        self.hex = format_hex_rgb(rgb);
        self.hex_valid = true;
        rgb
    }

    fn set_rgb(&mut self, rgb: [u8; 3]) {
        self.hsv = rgb_to_hsv(rgb);
        self.hex = format_hex_rgb(rgb);
        self.hex_valid = true;
    }
}

#[derive(Clone)]
pub(crate) enum SettingsMessage {
    /// A new choice in Appearance (applied and persisted immediately).
    Choose(Appearance),
    /// Live drag inside the custom accent HSV square or Hue bar (no disk write).
    PreviewAccent(f32, f32, f32),
    /// Release of the custom accent HSV square or Hue bar (persists once to disk).
    CommitAccent(f32, f32, f32),
    /// One of the curated preset swatches was clicked.
    PickPreset([u8; 3]),
    /// The `#RRGGBB` hex text box changed.
    AccentHexChanged(String),
    /// Enter pressed inside the `#RRGGBB` hex text box.
    AccentHexSubmit,
    /// Reset every Appearance setting back to `Appearance::default()`.
    Reset,
    /// The choice was saved, or why not.
    Saved(Result<(), String>),
    /// Windows' colours or light or dark mode changed.
    WindowsChanged,
    /// Windows' look, read again.
    WindowsRead(WindowsLook),
}

impl From<SettingsMessage> for Message {
    fn from(message: SettingsMessage) -> Self {
        Message::Settings(message)
    }
}

/// The palette for `appearance` under Windows' `windows` look, made current, and the window's
/// look to go with it.
pub(crate) fn resolve(appearance: &Appearance, windows: &WindowsLook) -> Look {
    let dark = appearance.dark(windows);
    let base = if !dark {
        theme::LIGHT
    } else if appearance.is_oled() {
        theme::OLED
    } else {
        theme::DARK
    };
    let [ar, ag, ab] = appearance.accent(windows, dark);
    let accent = ColorF::from_rgba8(ar, ag, ab, 255);
    let mut palette = theme::with_accent(base, accent);
    if appearance.surface_tint == SurfaceTint::Subtle {
        palette = theme::with_surface_tint(palette, dark);
    }
    if appearance.play_button == PlayButtonStyle::Accent {
        palette = theme::with_play_color(palette, accent);
    }
    theme::set_palette(palette);

    let backdrop = match appearance.backdrop {
        Backdrop::Mica => Some(window::Backdrop::Mica),
        Backdrop::MicaAlt => Some(window::Backdrop::MicaAlt),
        Backdrop::Acrylic => Some(window::Backdrop::Acrylic),
        Backdrop::Solid => None,
    };
    let corners = windows.win11.then_some(match appearance.window_corners {
        WindowCorners::Rounded => Corners::Rounded,
        WindowCorners::Small => Corners::Small,
        WindowCorners::Square => Corners::Square,
    });
    let border = windows.win11.then_some(match appearance.window_border {
        WindowBorder::Default => BorderColor::Default,
        WindowBorder::Accent => BorderColor::Color([ar, ag, ab]),
        WindowBorder::None => BorderColor::None,
    });
    Look {
        dark,
        backdrop: backdrop.filter(|_| windows.mica),
        corners,
        border,
        ui_scale_percent: appearance.ui_scale.percent(),
    }
}

/// The user's choice and Windows' look before the window opens, the palette made current, and
/// the window's first look. Reads `game-settings.json` and the registry (briefly; there is no
/// window to keep responsive yet).
pub(crate) fn starting_look() -> (Appearance, WindowsLook, Look) {
    let appearance = gm_core::config::load_appearance().unwrap_or_default();
    let windows = gm_core::appearance::windows_look();
    let look = resolve(&appearance, &windows);
    (appearance, windows, look)
}

impl GameManager {
    /// Makes the current choice and Windows' look the palette and the window's look.
    fn apply_appearance(&self, context: &Ctx<Message>) {
        let look = resolve(&self.appearance, &self.windows_look);
        context.window(WindowCommand::Look(look));
    }

    fn save_appearance_async(&self, context: &Ctx<Message>) {
        let appearance = self.appearance;
        context.spawn_background(move || {
            let saved = gm_core::config::save_appearance(&appearance).map_err(|e| e.to_string());
            SettingsMessage::Saved(saved).into()
        });
    }

    pub(crate) fn handle_settings(&mut self, message: SettingsMessage, context: &Ctx<Message>) {
        match message {
            SettingsMessage::Choose(appearance) => {
                if appearance == self.appearance {
                    return;
                }
                if appearance.accent != self.appearance.accent
                    && let Accent::Custom(rgb) = appearance.accent
                {
                    self.accent_picker.set_rgb(rgb);
                }
                self.appearance = appearance;
                self.apply_appearance(context);
                self.save_appearance_async(context);
            }
            SettingsMessage::PreviewAccent(h, s, v) => {
                let rgb = self.accent_picker.set_hsv(h, s, v);
                self.appearance.accent = Accent::Custom(rgb);
                self.apply_appearance(context);
            }
            SettingsMessage::CommitAccent(h, s, v) => {
                let rgb = self.accent_picker.set_hsv(h, s, v);
                self.appearance.accent = Accent::Custom(rgb);
                self.apply_appearance(context);
                self.save_appearance_async(context);
            }
            SettingsMessage::PickPreset(rgb) => {
                self.accent_picker.set_rgb(rgb);
                let next = Appearance {
                    accent: Accent::Custom(rgb),
                    ..self.appearance
                };
                if next != self.appearance {
                    self.appearance = next;
                    self.apply_appearance(context);
                    self.save_appearance_async(context);
                }
            }
            SettingsMessage::AccentHexChanged(text) => {
                let trimmed = text.trim();
                let six_digits = trimmed.strip_prefix('#').unwrap_or(trimmed).len() == 6;
                let parsed = parse_hex_rgb(trimmed);
                self.accent_picker.hex = text;
                match parsed {
                    Some(rgb) if six_digits => {
                        self.accent_picker.hsv = rgb_to_hsv(rgb);
                        self.accent_picker.hex_valid = true;
                        let next = Appearance {
                            accent: Accent::Custom(rgb),
                            ..self.appearance
                        };
                        if next != self.appearance {
                            self.appearance = next;
                            self.apply_appearance(context);
                            self.save_appearance_async(context);
                        }
                    }
                    Some(_) => {
                        // Valid 3-digit shorthand (`#RGB`): wait for Enter or the remaining digits.
                        self.accent_picker.hex_valid = true;
                    }
                    None => {
                        self.accent_picker.hex_valid = false;
                    }
                }
            }
            SettingsMessage::AccentHexSubmit => {
                if let Some(rgb) = parse_hex_rgb(&self.accent_picker.hex) {
                    self.accent_picker.set_rgb(rgb);
                    let next = Appearance {
                        accent: Accent::Custom(rgb),
                        ..self.appearance
                    };
                    if next != self.appearance {
                        self.appearance = next;
                        self.apply_appearance(context);
                        self.save_appearance_async(context);
                    }
                } else {
                    let current = self.accent_picker.rgb();
                    self.accent_picker.set_rgb(current);
                }
            }
            SettingsMessage::Reset => {
                let default = Appearance::default();
                if self.appearance == default {
                    return;
                }
                self.appearance = default;
                self.accent_picker = AccentPickerState::from_appearance(&self.appearance);
                self.apply_appearance(context);
                self.save_appearance_async(context);
            }
            SettingsMessage::Saved(Err(error)) => {
                self.error = Some(format!("Settings: {error}"));
            }
            SettingsMessage::Saved(Ok(())) => {}
            SettingsMessage::WindowsChanged => {
                context.spawn_background(|| {
                    SettingsMessage::WindowsRead(gm_core::appearance::windows_look()).into()
                });
            }
            SettingsMessage::WindowsRead(windows) => {
                if windows != self.windows_look {
                    self.windows_look = windows;
                    self.apply_appearance(context);
                }
            }
        }
    }

    /// The Settings page: its Appearance card and SteamGridDB card.
    pub(crate) fn settings_page(&self) -> El<Message> {
        let now = self.appearance;
        let choose = |appearance: Appearance| Message::from(SettingsMessage::Choose(appearance));
        let windows = &self.windows_look;

        let themes = segmented(
            [
                ("Windows", Theme::Windows),
                ("Light", Theme::Light),
                ("Dark", Theme::Dark),
                ("OLED Black", Theme::Oled),
            ]
            .into_iter()
            .map(|(label, theme)| {
                (
                    label,
                    now.theme == theme,
                    choose(Appearance { theme, ..now }),
                )
            })
            .collect(),
        );
        let theme_hint = match now.theme {
            Theme::Oled => {
                "Pure black surfaces for OLED displays (best with Solid colour background)."
                    .to_owned()
            }
            _ => format!(
                "Windows' apps are {} now.",
                if windows.light { "light" } else { "dark" }
            ),
        };

        let backdrops = segmented(
            [
                ("Mica", Backdrop::Mica),
                ("Mica Alt", Backdrop::MicaAlt),
                ("Acrylic", Backdrop::Acrylic),
                ("Solid colour", Backdrop::Solid),
            ]
            .into_iter()
            .map(|(label, backdrop)| {
                (
                    label,
                    now.backdrop == backdrop,
                    choose(Appearance { backdrop, ..now }),
                )
            })
            .collect(),
        )
        .enabled(windows.mica);
        let backdrop_hint = if !windows.mica {
            "Mica and Acrylic need Windows 11 22H2 or later: the window uses its solid colour."
        } else if now.backdrop == Backdrop::Solid {
            "The theme's own opaque colour behind everything."
        } else if !windows.transparency {
            "Windows' transparency effects are off, so translucent backdrops show as solid. Turn \
             them on in Windows Settings ▸ Personalization ▸ Colours."
        } else if now.backdrop == Backdrop::Acrylic {
            "Acrylic blurs the desktop and open windows behind Game Manager. Turns solid while \
             inactive."
        } else {
            "Mica tints the window with the desktop's colours; Mica Alt shows more of them. Both \
             turn solid while the window isn't the active one."
        };

        let tints = segmented(
            [("None", SurfaceTint::None), ("Subtle", SurfaceTint::Subtle)]
                .into_iter()
                .map(|(label, surface_tint)| {
                    (
                        label,
                        now.surface_tint == surface_tint,
                        choose(Appearance {
                            surface_tint,
                            ..now
                        }),
                    )
                })
                .collect(),
        );
        let tint_hint =
            "Blends a subtle wash of the accent colour into the sidebar, cards and surfaces.";

        let is_custom_accent = matches!(now.accent, Accent::Custom(_));
        let custom_rgb = match now.accent {
            Accent::Custom(rgb) => rgb,
            Accent::Windows => self.accent_picker.rgb(),
        };
        let accents = segmented(vec![
            (
                "Windows",
                !is_custom_accent,
                choose(Appearance {
                    accent: Accent::Windows,
                    ..now
                }),
            ),
            (
                "Custom",
                is_custom_accent,
                choose(Appearance {
                    accent: Accent::Custom(custom_rgb),
                    ..now
                }),
            ),
        ]);
        let swatch = accent_swatch_pill(theme::accent());
        let accent_hint = match (now.accent, windows.accent) {
            (Accent::Windows, None) => {
                "Windows keeps no accent colour here: neutral Windows blue stands in."
            }
            (Accent::Windows, Some(_)) => {
                "Personalization ▸ Colours ▸ Accent colour, as Windows' own apps use it."
            }
            (Accent::Custom(_), _) => {
                "Custom RGB colour applied across selections, buttons and indicators."
            }
        };

        let play_buttons = segmented(
            [
                ("Classic blue", PlayButtonStyle::ClassicBlue),
                ("Accent", PlayButtonStyle::Accent),
            ]
            .into_iter()
            .map(|(label, play_button)| {
                (
                    label,
                    now.play_button == play_button,
                    choose(Appearance { play_button, ..now }),
                )
            })
            .collect(),
        );
        let play_hint = "Use Game Manager's classic blue Play button, or match your accent colour.";

        let corners = segmented(
            [
                ("Rounded", WindowCorners::Rounded),
                ("Small", WindowCorners::Small),
                ("Square", WindowCorners::Square),
            ]
            .into_iter()
            .map(|(label, window_corners)| {
                (
                    label,
                    now.window_corners == window_corners,
                    choose(Appearance {
                        window_corners,
                        ..now
                    }),
                )
            })
            .collect(),
        )
        .enabled(windows.win11);
        let corners_hint = if windows.win11 {
            "Corner rounding of the Windows 11 window frame."
        } else {
            "Window corner preference needs Windows 11."
        };

        let borders = segmented(
            [
                ("Default", WindowBorder::Default),
                ("Accent", WindowBorder::Accent),
                ("None", WindowBorder::None),
            ]
            .into_iter()
            .map(|(label, window_border)| {
                (
                    label,
                    now.window_border == window_border,
                    choose(Appearance {
                        window_border,
                        ..now
                    }),
                )
            })
            .collect(),
        )
        .enabled(windows.win11);
        let borders_hint = if windows.win11 {
            "Colour of the 1 px window frame border on Windows 11."
        } else {
            "Window border colouring needs Windows 11."
        };

        let scales = segmented(
            [
                ("Compact", UiScale::Compact),
                ("Standard", UiScale::Standard),
                ("Comfortable", UiScale::Comfortable),
            ]
            .into_iter()
            .map(|(label, ui_scale)| {
                (
                    label,
                    now.ui_scale == ui_scale,
                    choose(Appearance { ui_scale, ..now }),
                )
            })
            .collect(),
        );
        let scale_hint = "Scales text, controls and spacing across the window (Compact 90%, \
                          Standard 100%, Comfortable 112%).";

        let covers = segmented(
            [
                ("Automatic", AnimatedCovers::Automatic),
                ("Always", AnimatedCovers::Always),
                ("When hovered", AnimatedCovers::Hovered),
                ("Never", AnimatedCovers::Never),
            ]
            .into_iter()
            .map(|(label, animated_covers)| {
                (
                    label,
                    now.animated_covers == animated_covers,
                    choose(Appearance {
                        animated_covers,
                        ..now
                    }),
                )
            })
            .collect(),
        );
        let covers_hint = format!(
            "{} They keep still while another window is in front, and while Windows' animation \
             effects are off (Accessibility ▸ Visual effects).",
            match now.animated_covers {
                AnimatedCovers::Automatic => format!(
                    "The app decides: the first covers on screen play, up to {} at once on this \
                     PC, and the one under the pointer always.",
                    animation::automatic_limit()
                ),
                AnimatedCovers::Always => {
                    "Every cover on screen plays. Many at once can keep a processor core or more \
                     busy."
                        .to_owned()
                }
                AnimatedCovers::Hovered => "Only the cover under the pointer plays.".to_owned(),
                AnimatedCovers::Never => {
                    "Covers show their first frame, and the game page's art keeps still.".to_owned()
                }
            }
        );

        let mut rows = vec![
            card_header_with(
                g::PERSONALIZE,
                theme::violet(),
                "Appearance",
                Some(crate::ui::widgets::hint(
                    "How the window looks. By default it follows Windows.",
                )),
                vec![
                    icon_text_button(g::RESET, "Reset to defaults")
                        .enabled(now != Appearance::default())
                        .tooltip("Restore all Appearance settings to their defaults")
                        .on_click(SettingsMessage::Reset.into()),
                ],
            ),
            setting_row("Theme", &theme_hint, Some(themes)),
            setting_row("Background", backdrop_hint, Some(backdrops)),
            setting_row("Surface tint", tint_hint, Some(tints)),
            divider(),
            setting_row(
                "Accent colour",
                accent_hint,
                Some(row([swatch, accents]).gap(theme::space::M)),
            ),
        ];

        if let Accent::Custom(rgb) = now.accent {
            let (h, s, v) = self.accent_picker.hsv;
            rows.push(accent_picker(AccentPicker {
                hsv: (h, s, v),
                rgb,
                hex: self.accent_picker.hex.as_str(),
                hex_valid: self.accent_picker.hex_valid,
                on_sv_input: move |ns, nv| SettingsMessage::PreviewAccent(h, ns, nv).into(),
                on_sv_commit: move |ns, nv| SettingsMessage::CommitAccent(h, ns, nv).into(),
                on_hue_input: move |nh| SettingsMessage::PreviewAccent(nh, s, v).into(),
                on_hue_commit: move |nh| SettingsMessage::CommitAccent(nh, s, v).into(),
                on_preset: |preset| SettingsMessage::PickPreset(preset).into(),
                on_hex_change: |text| SettingsMessage::AccentHexChanged(text).into(),
                on_hex_enter: SettingsMessage::AccentHexSubmit.into(),
            }));
        }

        rows.extend([
            setting_row("Play button", play_hint, Some(play_buttons)),
            divider(),
            setting_row("Window corners", corners_hint, Some(corners)),
            setting_row("Window border", borders_hint, Some(borders)),
            setting_row("Interface scale", scale_hint, Some(scales)),
            setting_row("Animated covers", &covers_hint, Some(covers)),
        ]);

        col([
            page_header("Settings", "Game Manager", None, Vec::new()),
            card(rows),
            self.steamgriddb_card(),
        ])
        .gap(theme::space::L)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::App;

    #[test]
    fn the_choice_makes_the_palette_and_the_look() {
        let windows = WindowsLook {
            light: false,
            transparency: true,
            win11: true,
            mica: true,
            accent: Some([
                [0; 4],
                [0x4C, 0xC2, 0xFF, 0],
                [0; 4],
                [0; 4],
                [0x00, 0x67, 0xC0, 0],
                [0; 4],
                [0; 4],
            ]),
        };
        // Following Windows: dark, Mica, Windows' Light 2 with black text on it.
        let look = resolve(&Appearance::default(), &windows);
        assert_eq!(
            look,
            Look {
                dark: true,
                backdrop: Some(window::Backdrop::Mica),
                corners: Some(Corners::Rounded),
                border: Some(BorderColor::Default),
                ui_scale_percent: 100,
            }
        );
        let palette = theme::palette();
        assert_eq!(palette.base, theme::DARK.base);
        assert_eq!(palette.accent, ColorF::from_rgba8(0x4C, 0xC2, 0xFF, 255));
        assert_eq!(palette.text_on_accent, theme::argb(0xFF00_0000));
        assert_eq!(palette.play, theme::DARK.play);
        assert_eq!(palette.text_on_play, theme::argb(0xFFFF_FFFF));

        // OLED Black + Acrylic + custom emerald accent + Accent Play button + Square corners +
        // Accent border + Comfortable scale + Subtle surface tint.
        let custom = Appearance {
            theme: Theme::Oled,
            backdrop: Backdrop::Acrylic,
            accent: Accent::Custom([0x10, 0xB9, 0x81]),
            surface_tint: SurfaceTint::Subtle,
            play_button: PlayButtonStyle::Accent,
            window_corners: WindowCorners::Square,
            window_border: WindowBorder::Accent,
            ui_scale: UiScale::Comfortable,
            animated_covers: AnimatedCovers::Automatic,
        };
        let look = resolve(&custom, &windows);
        assert_eq!(
            look,
            Look {
                dark: true,
                backdrop: Some(window::Backdrop::Acrylic),
                corners: Some(Corners::Square),
                border: Some(BorderColor::Color([0x10, 0xB9, 0x81])),
                ui_scale_percent: 112,
            }
        );
        let palette = theme::palette();
        assert_ne!(palette.base, theme::OLED.base); // Subtle surface tint mixed accent into OLED black
        assert_eq!(palette.accent, ColorF::from_rgba8(0x10, 0xB9, 0x81, 255));
        assert_eq!(palette.play, palette.accent);

        // Light custom bright lime accent: black text on both accent and Play button.
        let bright = Appearance {
            theme: Theme::Light,
            accent: Accent::Custom([0x84, 0xCC, 0x16]),
            play_button: PlayButtonStyle::Accent,
            ui_scale: UiScale::Compact,
            ..Appearance::default()
        };
        let look = resolve(&bright, &windows);
        assert!(!look.dark);
        assert_eq!(look.ui_scale_percent, 90);
        let palette = theme::palette();
        assert_eq!(palette.text_on_accent, theme::argb(0xFF00_0000));
        assert_eq!(palette.text_on_play, theme::argb(0xFF00_0000));

        // Pre-Windows 11 disables backdrop, corners, and border DWM attributes.
        let win10 = WindowsLook {
            win11: false,
            mica: false,
            ..windows
        };
        let look = resolve(&custom, &win10);
        assert_eq!(look.backdrop, None);
        assert_eq!(look.corners, None);
        assert_eq!(look.border, None);

        theme::set_palette(theme::DARK);
    }

    #[test]
    fn custom_accent_preview_preserves_hue_and_reset_restores_defaults() {
        let ctx = Ctx::headless();
        let mut app = GameManager::for_test();

        // Live drag to pure black preserves the chosen Hue (210°) so the Hue thumb never jumps,
        // and changing another Appearance setting (like Theme) keeps that preserved Hue intact.
        app.update(SettingsMessage::PreviewAccent(210.0, 0.8, 0.0).into(), &ctx);
        assert_eq!(app.appearance.accent, Accent::Custom([0, 0, 0]));
        assert!((app.accent_picker.hsv.0 - 210.0).abs() < 1e-4);
        assert_eq!(app.accent_picker.hex, "#000000");
        app.update(
            SettingsMessage::Choose(Appearance {
                theme: Theme::Oled,
                ..app.appearance
            })
            .into(),
            &ctx,
        );
        assert!((app.accent_picker.hsv.0 - 210.0).abs() < 1e-4);

        // Hex input validates live and commits on valid 6-digit hex, ignoring invalid text.
        app.update(
            SettingsMessage::AccentHexChanged("#nothex".into()).into(),
            &ctx,
        );
        assert!(!app.accent_picker.hex_valid);
        assert_eq!(app.appearance.accent, Accent::Custom([0, 0, 0]));

        app.update(
            SettingsMessage::AccentHexChanged("#10b981".into()).into(),
            &ctx,
        );
        assert!(app.accent_picker.hex_valid);
        assert_eq!(app.appearance.accent, Accent::Custom([0x10, 0xB9, 0x81]));

        // Reset restores defaults cleanly.
        app.update(SettingsMessage::Reset.into(), &ctx);
        assert_eq!(app.appearance, Appearance::default());
        assert_eq!(app.accent_picker.rgb(), DEFAULT_CUSTOM_ACCENT);
        theme::set_palette(theme::DARK);
    }
}
