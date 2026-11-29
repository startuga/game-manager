//! How the window looks: the user's choice in Settings (theme, background, surface tint, accent
//! colour, Play button colour, Windows 11 window corners & border, interface scale, and when
//! animated covers play), kept in `game-settings.json` under `appearance`
//! (`config::load_appearance`), and what Windows says (`windows_look`): whether apps are light or
//! dark, whether transparency effects are on, whether the OS supports Windows 11 DWM attributes
//! and backdrops, and the accent palette Windows made from the user's accent colour.
//!
//! Windows keeps them in the registry, under the current user:
//! - `Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`: `AppsUseLightTheme` (1 light,
//!   0 dark; light when missing, as Windows starts) and `EnableTransparency` (0 off).
//! - `Software\Microsoft\Windows\CurrentVersion\Explorer\Accent`: `AccentPalette`, 32 bytes: eight
//!   RGBA colours from lightest to darkest, Light 3, 2 and 1, the accent, Dark 1, 2 and 3, and one
//!   unused. WinUI fills accent controls with Light 2 in dark apps and with Dark 1 in light ones.
//!
//! Windows 11 21H2 (build 22000) added window corner preference (`DWMWA_WINDOW_CORNER_PREFERENCE`)
//! and frame border colour (`DWMWA_BORDER_COLOR`). Mica, Mica Alt and Acrylic need Windows 11 22H2
//! (build 22621, `DWMWA_SYSTEMBACKDROP_TYPE`): the build is `CurrentBuildNumber` under
//! `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion`.
//!
//! Reading them takes microseconds, but it is the registry: the app reads it before its window
//! opens (so the first frame has the right colours) and later in the background, when Windows says
//! its settings changed.

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
const ACCENT: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent";
const VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
/// The first build with Windows 11 window corner & border DWM attributes (Windows 11 21H2).
const WIN11_BUILD: u32 = 22000;
/// The first build with `DWMWA_SYSTEMBACKDROP_TYPE` (Windows 11 22H2).
const MICA_BUILD: u32 = 22621;

/// Default custom accent when switching from Windows' accent to Custom for the first time (Cobalt).
pub const DEFAULT_CUSTOM_ACCENT: [u8; 3] = [0x3B, 0x82, 0xF6];
/// Neutral Windows-blue fallbacks when `Accent::Windows` is chosen but Windows holds no palette.
pub const WINDOWS_FALLBACK_DARK: [u8; 3] = [0x4C, 0xC2, 0xFF];
pub const WINDOWS_FALLBACK_LIGHT: [u8; 3] = [0x00, 0x67, 0xC0];
/// Legacy `"gameManager"` accent value, migrated to `Accent::Custom` on load so old configs work.
const LEGACY_GAME_MANAGER_RED: [u8; 3] = [0xD7, 0x14, 0x3A];

/// Curated accent swatches shown in Settings ▸ Appearance ▸ Accent colour.
pub const ACCENT_PRESETS: [(&str, [u8; 3]); 12] = [
    ("Cobalt", [0x3B, 0x82, 0xF6]),
    ("Sky", [0x0E, 0xA5, 0xE9]),
    ("Teal", [0x14, 0xB8, 0xA6]),
    ("Emerald", [0x10, 0xB9, 0x81]),
    ("Lime", [0x84, 0xCC, 0x16]),
    ("Amber", [0xF5, 0x9E, 0x0B]),
    ("Orange", [0xF9, 0x73, 0x16]),
    ("Coral", [0xEF, 0x44, 0x44]),
    ("Rose", [0xEC, 0x48, 0x99]),
    ("Purple", [0xA8, 0x55, 0xF7]),
    ("Indigo", [0x63, 0x66, 0xF1]),
    ("Slate", [0x94, 0xA3, 0xB8]),
];

/// Light, dark, or pure-black OLED: as Windows' apps are, or always one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Theme {
    #[default]
    Windows,
    Light,
    Dark,
    /// Pure-black surfaces (`#000000` base) tuned for OLED displays.
    Oled,
}

/// What shows behind the window's layers on Windows 11 22H2+: Mica (desktop wallpaper tint),
/// Mica Alt (stronger wallpaper tint), Acrylic (frosted blur showing windows behind), or the
/// theme's own solid colour. Older Windows uses only the solid colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Backdrop {
    #[default]
    Mica,
    MicaAlt,
    Acrylic,
    Solid,
}

/// The accent colour: Windows' (Personalization ▸ Colours), or a user-chosen custom RGB colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Accent {
    #[default]
    Windows,
    Custom([u8; 3]),
}

impl Serialize for Accent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match *self {
            Self::Windows => serializer.serialize_str("windows"),
            Self::Custom(rgb) => serializer.serialize_str(&format_hex_rgb(rgb)),
        }
    }
}

impl<'de> Deserialize<'de> for Accent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("windows") {
            return Ok(Self::Windows);
        }
        // Older versions stored `"gameManager"` for the removed fixed red accent: preserve it as
        // an editable custom colour instead of dropping the saved appearance block.
        if trimmed.eq_ignore_ascii_case("gameManager") {
            return Ok(Self::Custom(LEGACY_GAME_MANAGER_RED));
        }
        parse_hex_rgb(trimmed).map(Self::Custom).ok_or_else(|| {
            de::Error::invalid_value(
                de::Unexpected::Str(trimmed),
                &"\"windows\" or a hex colour such as \"#3B82F6\"",
            )
        })
    }
}

/// Whether surfaces (base, sidebar, cards, flyouts) take a gentle wash of the accent colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SurfaceTint {
    #[default]
    None,
    Subtle,
}

/// Colour of the Game page's hero Play button.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PlayButtonStyle {
    #[default]
    ClassicBlue,
    Accent,
}

/// Windows 11 window corner preference (`DWMWA_WINDOW_CORNER_PREFERENCE`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WindowCorners {
    #[default]
    Rounded,
    Small,
    Square,
}

/// Windows 11 1 px window frame border colour (`DWMWA_BORDER_COLOR`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WindowBorder {
    #[default]
    Default,
    Accent,
    None,
}

/// Interface scale multiplier applied natively to Direct2D/DirectWrite DPI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UiScale {
    Compact,
    #[default]
    Standard,
    Comfortable,
}

impl UiScale {
    /// Logical DPI scale percentage (`90` compact, `100` standard, `112` comfortable).
    pub const fn percent(self) -> u16 {
        match self {
            Self::Compact => 90,
            Self::Standard => 100,
            Self::Comfortable => 112,
        }
    }
}

/// When the Library's animated covers play (Settings ▸ Appearance). Whatever the choice, they keep
/// still while the window is behind another and while Windows' animation effects are off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AnimatedCovers {
    /// The app decides: the first visible covers play, as many as the PC is given to (fewer on one
    /// with few cores), and the one under the pointer always.
    #[default]
    Automatic,
    /// Every visible cover plays.
    Always,
    /// Only the cover under the pointer plays.
    Hovered,
    /// None plays: covers show their first frame. The game page's art keeps still too.
    Never,
}

/// The user's choice in Settings ▸ Appearance; by default the window follows Windows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Appearance {
    pub theme: Theme,
    pub backdrop: Backdrop,
    pub accent: Accent,
    pub surface_tint: SurfaceTint,
    pub play_button: PlayButtonStyle,
    pub window_corners: WindowCorners,
    pub window_border: WindowBorder,
    pub ui_scale: UiScale,
    pub animated_covers: AnimatedCovers,
}

/// What Windows' personalization settings say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowsLook {
    /// Apps are light (Personalization ▸ Colours ▸ Choose your mode).
    pub light: bool,
    /// Transparency effects are on.
    pub transparency: bool,
    /// Windows 11 21H2 or later: supports `DWMWA_WINDOW_CORNER_PREFERENCE` and
    /// `DWMWA_BORDER_COLOR`.
    pub win11: bool,
    /// Windows 11 22H2 or later: supports `DWMWA_SYSTEMBACKDROP_TYPE` (Mica, Mica Alt, Acrylic).
    pub mica: bool,
    /// The accent palette, lightest first (Light 3 … Dark 3, as RGBA); `None` when Windows keeps
    /// none.
    pub accent: Option<[[u8; 4]; 7]>,
}

impl Default for WindowsLook {
    /// As Windows starts: light apps, transparency on, no Windows 11 DWM known, no accent palette.
    fn default() -> Self {
        Self {
            light: true,
            transparency: true,
            win11: false,
            mica: false,
            accent: None,
        }
    }
}

impl Appearance {
    /// Whether the window is dark: as chosen (`Dark` or `Oled`), or as Windows' apps are.
    pub fn dark(&self, windows: &WindowsLook) -> bool {
        match self.theme {
            Theme::Windows => !windows.light,
            Theme::Light => false,
            Theme::Dark | Theme::Oled => true,
        }
    }

    /// Whether the pure-black OLED palette is active.
    pub fn is_oled(&self) -> bool {
        self.theme == Theme::Oled
    }

    /// The resolved accent RGB for a dark or light window: Windows' Light 2 or Dark 1 (falling
    /// back to neutral Windows blue when Windows holds no palette), or the user's custom colour.
    pub fn accent(&self, windows: &WindowsLook, dark: bool) -> [u8; 3] {
        match self.accent {
            Accent::Windows => windows.accent.map_or(
                if dark {
                    WINDOWS_FALLBACK_DARK
                } else {
                    WINDOWS_FALLBACK_LIGHT
                },
                |palette| {
                    let [r, g, b, _] = if dark { palette[1] } else { palette[4] };
                    [r, g, b]
                },
            ),
            Accent::Custom(rgb) => rgb,
        }
    }
}

/// Parses `#RRGGBB`, `RRGGBB`, `#RGB`, or `RGB` (case-insensitive, surrounding whitespace ignored).
pub fn parse_hex_rgb(input: &str) -> Option<[u8; 3]> {
    let hex = input.trim().strip_prefix('#').unwrap_or(input.trim());
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(hex.get(0..2)?, 16).ok()?;
            let g = u8::from_str_radix(hex.get(2..4)?, 16).ok()?;
            let b = u8::from_str_radix(hex.get(4..6)?, 16).ok()?;
            Some([r, g, b])
        }
        3 => {
            let expand = |slice: &str| {
                let nibble = u8::from_str_radix(slice, 16).ok()?;
                Some(nibble * 17)
            };
            Some([
                expand(hex.get(0..1)?)?,
                expand(hex.get(1..2)?)?,
                expand(hex.get(2..3)?)?,
            ])
        }
        _ => None,
    }
}

/// Formats an RGB triple as uppercase `#RRGGBB`.
pub fn format_hex_rgb([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

/// Converts sRGB `[r, g, b]` to HSV `(h, s, v)` where `h` is in `0.0..360.0` and `s`, `v` are in
/// `0.0..=1.0`.
pub fn rgb_to_hsv([r, g, b]: [u8; 3]) -> (f32, f32, f32) {
    let rf = f32::from(r) / 255.0;
    let gf = f32::from(g) / 255.0;
    let bf = f32::from(b) / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;
    let h = if delta <= 1e-6 {
        0.0
    } else if (max - rf).abs() <= 1e-6 {
        60.0 * (((gf - bf) / delta).rem_euclid(6.0))
    } else if (max - gf).abs() <= 1e-6 {
        60.0 * (((bf - rf) / delta) + 2.0)
    } else {
        60.0 * (((rf - gf) / delta) + 4.0)
    };
    let s = if max <= 1e-6 { 0.0 } else { delta / max };
    (h.rem_euclid(360.0), s.clamp(0.0, 1.0), max.clamp(0.0, 1.0))
}

/// Converts HSV (`h` degrees, `s` and `v` in `0.0..=1.0`) to sRGB `[r, g, b]`.
pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [u8; 3] {
    let h = h.rem_euclid(360.0);
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let c = v * s;
    let x = c * (1.0 - (((h / 60.0) % 2.0) - 1.0).abs());
    let m = v - c;
    let (r1, g1, b1) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let to_u8 = |value: f32| ((value + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    [to_u8(r1), to_u8(g1), to_u8(b1)]
}

/// Windows' personalization settings, as the registry holds them now. Blocking (briefly).
pub fn windows_look() -> WindowsLook {
    let user = windows_registry::CURRENT_USER;
    let personalize = user.open(PERSONALIZE).ok();
    let flag = |name: &str, missing: bool| {
        personalize
            .as_ref()
            .and_then(|key| key.get_u32(name).ok())
            .map_or(missing, |value| value != 0)
    };
    let build = windows_registry::LOCAL_MACHINE
        .open(VERSION)
        .and_then(|key| key.get_string("CurrentBuildNumber"))
        .ok()
        .and_then(|build| build.trim().parse::<u32>().ok());
    WindowsLook {
        light: flag("AppsUseLightTheme", true),
        transparency: flag("EnableTransparency", true),
        win11: build.is_some_and(|b| b >= WIN11_BUILD),
        mica: build.is_some_and(|b| b >= MICA_BUILD),
        accent: user
            .open(ACCENT)
            .and_then(|key| key.get_bytes("AccentPalette"))
            .ok()
            .and_then(|bytes| accent_palette(&bytes)),
    }
}

/// `AccentPalette`'s first seven colours; `None` when it is shorter.
fn accent_palette(bytes: &[u8]) -> Option<[[u8; 4]; 7]> {
    let (colours, _) = bytes.as_chunks::<4>();
    let mut palette = [[0; 4]; 7];
    for (slot, colour) in palette.iter_mut().zip(colours.get(..7)?) {
        *slot = *colour;
    }
    Some(palette)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real `AccentPalette` (Windows' default blue).
    const BLUE: [u8; 32] = [
        0x99, 0xEB, 0xFF, 0x00, 0x4C, 0xC2, 0xFF, 0x00, 0x00, 0x91, 0xF8, 0x00, 0x00, 0x78, 0xD4,
        0x00, 0x00, 0x67, 0xC0, 0x00, 0x00, 0x3E, 0x92, 0x00, 0x00, 0x1A, 0x68, 0x00, 0xF7, 0x63,
        0x0C, 0x00,
    ];

    #[test]
    fn the_accent_palette_is_read_lightest_first() {
        let palette = accent_palette(&BLUE).unwrap();
        assert_eq!(palette[0], [0x99, 0xEB, 0xFF, 0x00]);
        assert_eq!(palette[3], [0x00, 0x78, 0xD4, 0x00]);
        assert_eq!(palette[6], [0x00, 0x1A, 0x68, 0x00]);
        assert_eq!(accent_palette(&BLUE[..27]), None);
    }

    #[test]
    fn the_choice_or_windows_decides_the_theme_and_accent() {
        let windows = WindowsLook {
            light: false,
            transparency: true,
            win11: true,
            mica: true,
            accent: accent_palette(&BLUE),
        };
        let follow = Appearance::default();
        assert!(follow.dark(&windows));
        assert!(!follow.is_oled());
        assert!(!follow.dark(&WindowsLook::default()));
        let light = Appearance {
            theme: Theme::Light,
            ..Appearance::default()
        };
        assert!(!light.dark(&windows));
        let oled = Appearance {
            theme: Theme::Oled,
            ..Appearance::default()
        };
        assert!(oled.dark(&WindowsLook::default()));
        assert!(oled.is_oled());

        // Light 2 in a dark window, Dark 1 in a light one; custom RGB returns itself; missing
        // Windows palette falls back to neutral Windows blue.
        assert_eq!(follow.accent(&windows, true), [0x4C, 0xC2, 0xFF]);
        assert_eq!(follow.accent(&windows, false), [0x00, 0x67, 0xC0]);
        assert_eq!(
            follow.accent(&WindowsLook::default(), true),
            WINDOWS_FALLBACK_DARK
        );
        assert_eq!(
            follow.accent(&WindowsLook::default(), false),
            WINDOWS_FALLBACK_LIGHT
        );
        let custom = Appearance {
            accent: Accent::Custom([0x10, 0xB9, 0x81]),
            ..Appearance::default()
        };
        assert_eq!(custom.accent(&windows, true), [0x10, 0xB9, 0x81]);
        assert_eq!(custom.accent(&windows, false), [0x10, 0xB9, 0x81]);

        // As saved: missing fields fall back cleanly, and legacy `"gameManager"` migrates to a
        // custom colour rather than failing the whole appearance block.
        let saved: Appearance =
            serde_json::from_str(r#"{"theme":"dark","backdrop":"micaAlt","accent":"gameManager"}"#)
                .unwrap();
        assert_eq!(
            saved,
            Appearance {
                theme: Theme::Dark,
                backdrop: Backdrop::MicaAlt,
                accent: Accent::Custom(LEGACY_GAME_MANAGER_RED),
                ..Appearance::default()
            }
        );

        let custom_json = serde_json::to_string(&Accent::Custom([0x3B, 0x82, 0xF6])).unwrap();
        assert_eq!(custom_json, "\"#3B82F6\"");
        assert_eq!(
            serde_json::from_str::<Accent>(&custom_json).unwrap(),
            Accent::Custom([0x3B, 0x82, 0xF6])
        );
        assert_eq!(
            serde_json::to_string(&Accent::Windows).unwrap(),
            "\"windows\""
        );
        assert_eq!(UiScale::Compact.percent(), 90);
        assert_eq!(UiScale::Standard.percent(), 100);
        assert_eq!(UiScale::Comfortable.percent(), 112);
    }

    #[test]
    fn hex_and_hsv_colour_conversions_round_trip() {
        assert_eq!(parse_hex_rgb("#3b82f6"), Some([0x3B, 0x82, 0xF6]));
        assert_eq!(parse_hex_rgb("  10B981 "), Some([0x10, 0xB9, 0x81]));
        assert_eq!(parse_hex_rgb("#0f8"), Some([0x00, 0xFF, 0x88]));
        assert_eq!(parse_hex_rgb("f0a"), Some([0xFF, 0x00, 0xAA]));
        assert_eq!(parse_hex_rgb("#12345"), None);
        assert_eq!(parse_hex_rgb("#ZZZZZZ"), None);
        assert_eq!(format_hex_rgb([0x0E, 0xA5, 0xE9]), "#0EA5E9");

        for &(_, rgb) in &ACCENT_PRESETS {
            let (h, s, v) = rgb_to_hsv(rgb);
            assert_eq!(hsv_to_rgb(h, s, v), rgb);
        }
        for rgb in [
            [0, 0, 0],
            [255, 255, 255],
            [255, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
        ] {
            let (h, s, v) = rgb_to_hsv(rgb);
            assert_eq!(hsv_to_rgb(h, s, v), rgb);
        }
    }

    #[test]
    fn this_pcs_look_reads() {
        // Whatever this PC says, reading it never fails.
        let look = windows_look();
        println!("{look:?}");
    }
}
