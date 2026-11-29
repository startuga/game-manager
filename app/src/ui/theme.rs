//! The window's design tokens: colours, sizes and fonts, in one place so the views never spell a
//! colour or a size of their own.
//!
//! Three base palettes, dark, OLED black, and light (`DARK`, `OLED`, `LIGHT`): a base,
//! translucent layers for the sidebar, cards and controls, rimless controls, three shades of text,
//! and a tint palette whose 15% "washes" back chips and icon squares. The app sets the one the
//! user's choice and Windows ask for (`set_palette`), with Windows' accent or a user-chosen custom
//! accent (`with_accent`), optional surface tinting (`with_surface_tint`), and Play button colour
//! (`with_play_color`); views read each colour when they are built (`theme::text()`), so a change
//! shows at the next frame.
//!
//! Sizes keep the compact density the WinUI window had: controls about 24–32 DIPs high, spaced on
//! a 4-point scale (`space`: 4–8 within a group, 12–24 between groups), text on one ramp (caption
//! 11 to hero 32). Views use these tokens only; the test at the end holds them to it.

use std::cell::RefCell;

use windows_canvas::ColorF;

/// A colour from `0xAARRGGBB`, as XAML writes them.
pub const fn argb(value: u32) -> ColorF {
    ColorF::from_rgba8(
        (value >> 16) as u8,
        (value >> 8) as u8,
        value as u8,
        (value >> 24) as u8,
    )
}

/// `color` at `alpha` (0–255), for washes and hover fills of a tint.
pub const fn with_alpha(color: ColorF, alpha: u8) -> ColorF {
    ColorF::new(color.r, color.g, color.b, alpha as f32 / 255.0)
}

/// The colours of one theme. Views take them through the functions below (`theme::text()`), which
/// read the palette the app set last (`set_palette`), so a change of theme or accent shows at the
/// next frame. Only the UI thread draws, and it alone holds the current palette.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    /// The window behind everything (where no Mica shows through).
    pub base: ColorF,
    /// The sidebar and the title bar: a layer over the base.
    pub layer: ColorF,
    /// Cards on a page.
    pub card: ColorF,
    /// A card's faint outline.
    pub card_stroke: ColorF,
    /// Lines between areas.
    pub divider: ColorF,
    /// Standard controls: rimless, a translucent fill that changes under the pointer.
    pub control: ColorF,
    pub control_hover: ColorF,
    pub control_pressed: ColorF,
    /// Subtle controls (list rows, nav items, icon buttons): no fill until hovered.
    pub subtle_hover: ColorF,
    pub subtle_pressed: ColorF,
    /// Text boxes.
    pub input: ColorF,
    pub input_stroke: ColorF,
    pub text: ColorF,
    pub text_secondary: ColorF,
    pub text_tertiary: ColorF,
    /// The accent: selections, the focus ring, accent buttons.
    pub accent: ColorF,
    /// Text on the accent: black on a light accent, white on a dark one (`on_accent`).
    pub text_on_accent: ColorF,
    /// The red ✕ and errors.
    pub critical: ColorF,
    pub error_fill: ColorF,
    /// The tint palette; each has a 15% wash for chip and icon-square backgrounds (`wash`).
    pub amber: ColorF,
    pub orange: ColorF,
    pub violet: ColorF,
    pub slate: ColorF,
    pub blue: ColorF,
    pub cyan: ColorF,
    pub pink: ColorF,
    pub green: ColorF,
    /// FSR's chip.
    pub red: ColorF,
    /// The Play button's face.
    pub play: ColorF,
    /// Text and glyph on the Play button: black on a light face, white on a dark one (`on_color`).
    pub text_on_play: ColorF,
    /// The dimmed backdrop behind a dialog or panel.
    pub scrim: ColorF,
    /// Menus, drop-down lists and dialogs.
    pub flyout: ColorF,
    pub flyout_stroke: ColorF,
    /// Tooltips.
    pub tooltip: ColorF,
}

/// The dark theme: a near-black base, translucent white layers, text at 100/85/68% white.
pub const DARK: Palette = Palette {
    base: argb(0xFF17_181C),
    layer: argb(0x14FF_FFFF),
    card: argb(0x0FFF_FFFF),
    card_stroke: argb(0x14FF_FFFF),
    divider: argb(0x1AFF_FFFF),
    control: argb(0x14FF_FFFF),
    control_hover: argb(0x22FF_FFFF),
    control_pressed: argb(0x0CFF_FFFF),
    subtle_hover: argb(0x14FF_FFFF),
    subtle_pressed: argb(0x0AFF_FFFF),
    input: argb(0xFF20_2127),
    input_stroke: argb(0x24FF_FFFF),
    text: argb(0xFFFF_FFFF),
    text_secondary: argb(0xD9FF_FFFF),
    text_tertiary: argb(0xADFF_FFFF),
    accent: argb(0xFF4C_C2FF),
    text_on_accent: argb(0xFF00_0000),
    critical: argb(0xFFFF_6B6B),
    error_fill: argb(0x33C4_2B1C),
    amber: argb(0xFFFF_C857),
    orange: argb(0xFFF0_7F2A),
    violet: argb(0xFFB9_A3FF),
    slate: argb(0xFF8B_94A8),
    blue: argb(0xFF5F_A8FF),
    cyan: argb(0xFF4F_C3F7),
    pink: argb(0xFFE0_5CB8),
    green: argb(0xFF3F_C26A),
    red: argb(0xFFE5_484D),
    play: argb(0xFF2F_8CF0),
    text_on_play: argb(0xFFFF_FFFF),
    scrim: argb(0x9900_0000),
    flyout: argb(0xFF24_252B),
    flyout_stroke: argb(0x29FF_FFFF),
    tooltip: argb(0xFF2C_2D33),
};

/// Pure-black OLED dark theme: true `#000000` base with crisp hairline outlines so cards and
/// flyouts stay distinct on OLED displays.
pub const OLED: Palette = Palette {
    base: argb(0xFF00_0000),
    layer: argb(0x0EFF_FFFF),
    card: argb(0x0AFF_FFFF),
    card_stroke: argb(0x17FF_FFFF),
    input: argb(0xFF0D_0E11),
    flyout: argb(0xFF10_1114),
    tooltip: argb(0xFF16_171B),
    ..DARK
};

/// The light theme: a light grey base, white layers, translucent black controls (rimless, as in
/// the dark theme), text at 90/75/60% black, and deeper tints that read on white.
pub const LIGHT: Palette = Palette {
    base: argb(0xFFF3_F3F3),
    layer: argb(0x80FF_FFFF),
    card: argb(0xB3FF_FFFF),
    card_stroke: argb(0x14_000000),
    divider: argb(0x17_000000),
    control: argb(0x0B_000000),
    control_hover: argb(0x14_000000),
    control_pressed: argb(0x07_000000),
    subtle_hover: argb(0x0B_000000),
    subtle_pressed: argb(0x06_000000),
    input: argb(0xFFFF_FFFF),
    input_stroke: argb(0x29_000000),
    text: argb(0xE6_000000),
    text_secondary: argb(0xBF_000000),
    text_tertiary: argb(0x99_000000),
    accent: argb(0xFF00_67C0),
    text_on_accent: argb(0xFFFF_FFFF),
    critical: argb(0xFFC4_2B1C),
    error_fill: argb(0x29C4_2B1C),
    amber: argb(0xFF9D_5D00),
    orange: argb(0xFFC2_4E00),
    violet: argb(0xFF6B_4FBB),
    slate: argb(0xFF5B_6478),
    blue: argb(0xFF0F_6CBD),
    cyan: argb(0xFF00_7A9E),
    pink: argb(0xFFB4_009E),
    green: argb(0xFF0F_7B0F),
    red: argb(0xFFC4_2B1C),
    play: argb(0xFF2F_8CF0),
    text_on_play: argb(0xFFFF_FFFF),
    scrim: argb(0x4D00_0000),
    flyout: argb(0xFFF9_F9F9),
    flyout_stroke: argb(0x1F_000000),
    tooltip: argb(0xFFF9_F9F9),
};

thread_local! {
    static CURRENT: RefCell<Palette> = const { RefCell::new(DARK) };
}

/// Makes `palette` the one the views and the renderer draw with, from the next frame on.
pub fn set_palette(palette: Palette) {
    CURRENT.with(|current| *current.borrow_mut() = palette);
}

/// The palette drawn with now (the tests check what `set_palette` was given).
#[cfg(test)]
pub fn palette() -> Palette {
    CURRENT.with(|current| *current.borrow())
}

/// Readable foreground text colour over `color`: black on a light fill, white on a dark one
/// (by its relative luminance, as WCAG computes it).
pub fn on_color(color: ColorF) -> ColorF {
    let linear = |c: f32| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let luminance = 0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b);
    if luminance > 0.4 {
        argb(0xFF00_0000)
    } else {
        argb(0xFFFF_FFFF)
    }
}

/// `palette` with `accent`, and the text that reads on it (`on_color`).
pub fn with_accent(palette: Palette, accent: ColorF) -> Palette {
    Palette {
        accent,
        text_on_accent: on_color(accent),
        ..palette
    }
}

/// `palette` with `play` as the hero Play button colour and matching high-contrast label text.
pub fn with_play_color(palette: Palette, play: ColorF) -> Palette {
    Palette {
        play,
        text_on_play: on_color(play),
        ..palette
    }
}

/// Gently washes `palette`'s surfaces (base, sidebar/title layer, cards, inputs, flyouts, tooltips)
/// with its active `accent` colour while preserving transparency and text contrast.
pub fn with_surface_tint(palette: Palette, dark: bool) -> Palette {
    let mix = |base: ColorF, amount: f32| {
        ColorF::new(
            base.r + (palette.accent.r - base.r) * amount,
            base.g + (palette.accent.g - base.g) * amount,
            base.b + (palette.accent.b - base.b) * amount,
            base.a,
        )
    };
    if dark {
        Palette {
            base: mix(palette.base, 0.06),
            layer: mix(palette.layer, 0.45),
            card: mix(palette.card, 0.38),
            card_stroke: mix(palette.card_stroke, 0.35),
            input: mix(palette.input, 0.07),
            flyout: mix(palette.flyout, 0.08),
            tooltip: mix(palette.tooltip, 0.08),
            ..palette
        }
    } else {
        Palette {
            base: mix(palette.base, 0.045),
            layer: mix(palette.layer, 0.06),
            card: mix(palette.card, 0.04),
            card_stroke: mix(palette.card_stroke, 0.25),
            input: mix(palette.input, 0.025),
            flyout: mix(palette.flyout, 0.035),
            tooltip: mix(palette.tooltip, 0.035),
            ..palette
        }
    }
}

/// One function per colour of the current palette.
macro_rules! colors {
    ($($name:ident),* $(,)?) => {
        $(
            #[doc = concat!("The current palette's `", stringify!($name), "` (`Palette`).")]
            pub fn $name() -> ColorF {
                CURRENT.with(|current| current.borrow().$name)
            }
        )*
    };
}

colors!(
    base,
    layer,
    card,
    card_stroke,
    divider,
    control,
    control_hover,
    control_pressed,
    subtle_hover,
    subtle_pressed,
    input,
    input_stroke,
    text,
    text_secondary,
    text_tertiary,
    accent,
    text_on_accent,
    critical,
    error_fill,
    amber,
    orange,
    violet,
    slate,
    blue,
    cyan,
    pink,
    green,
    red,
    play,
    text_on_play,
    scrim,
    flyout,
    flyout_stroke,
    tooltip,
);

/// The selected row, nav item or tab: the accent at 23%.
pub fn selected() -> ColorF {
    with_alpha(accent(), 0x3A)
}

/// Selected text in a text box.
pub fn text_selection() -> ColorF {
    with_alpha(accent(), 0x8C)
}

/// How opaque a disabled control is drawn (its children too).
pub const DISABLED_OPACITY: f32 = 0.42;

/// A tint's background wash.
pub const fn wash(tint: ColorF) -> ColorF {
    with_alpha(tint, 0x26)
}

/// Colours that sit over pictures (covers, art) and look the same in either theme.
/// The tint over a cover tile under the pointer.
pub const OVER_PICTURE_HOVER: ColorF = argb(0x1FFF_FFFF);
/// A small dark chip over a cover (the pin).
pub const OVER_PICTURE_CHIP: ColorF = argb(0xC717_181C);
/// Windows' own red, in either theme: the title bar's close button under the pointer, and the
/// button that removes something (`widgets::danger_button`), with white text; and pressed.
pub const DANGER: ColorF = argb(0xFFC4_2B1C);
pub const DANGER_PRESSED: ColorF = argb(0xFFA0_2318);

/// Corner radii: controls, cards and flyouts, tabs, and a picture's small chip.
pub const RADIUS_CONTROL: f32 = 4.0;
pub const RADIUS_CARD: f32 = 8.0;
pub const RADIUS_TAB: f32 = 7.0;
pub const RADIUS_FLYOUT: f32 = 8.0;
pub const RADIUS_CHIP: f32 = 6.0;

/// Spacing, on a 4-point scale. Views space and pad with these only (a test holds them to it).
pub mod space {
    /// Between a line and the one it belongs to (a title and its subtitle).
    pub const XXS: f32 = 2.0;
    /// Inside a small control, between a glyph and its label.
    pub const XS: f32 = 4.0;
    /// Within a group: buttons in a row, a label and its control, chips.
    pub const S: f32 = 8.0;
    /// Between the parts of a group (a card's rows).
    pub const M: f32 = 12.0;
    /// Between groups and cards; a card's padding.
    pub const L: f32 = 16.0;
    /// Around a page, and between its sections.
    pub const XL: f32 = 24.0;
}

/// Control heights.
pub const CONTROL_HEIGHT: f32 = 30.0;
/// The widths controls share wherever they are, so a page looks like any other:
/// a drop-down at the right of a setting row (`widgets::setting_row`),
pub const SETTING_CONTROL_WIDTH: f32 = 240.0;
/// a switch with its On or Off (`widgets::switch`),
pub const SWITCH_WIDTH: f32 = 84.0;
/// the least a form's or a dialog's button is, and a button busy with its job (`working_button`):
/// wide enough for "Working…", so the row doesn't jump.
pub const BUTTON_MIN_WIDTH: f32 = 112.0;
/// a fact's label in a key and value list (`widgets::facts`).
pub const FACT_LABEL_WIDTH: f32 = 110.0;
pub const TITLE_BAR_HEIGHT: f32 = 40.0;
/// A caption button (minimize, maximize, close).
pub const CAPTION_BUTTON_WIDTH: f32 = 46.0;
pub const SIDEBAR_WIDTH: f32 = 300.0;
pub const SIDEBAR_MIN_WIDTH: f32 = 220.0;
pub const SIDEBAR_MAX_WIDTH: f32 = 480.0;

/// The type ramp, smallest first; views use these sizes only.
/// Section labels, chips, counts.
pub const TEXT_CAPTION: f32 = 11.0;
/// Hints and secondary lines.
pub const TEXT_SMALL: f32 = 12.0;
/// Body text and controls.
pub const TEXT_SIZE: f32 = 13.0;
/// A card's or a list item's title.
pub const TEXT_SUBTITLE: f32 = 15.0;
/// A dialog's title, a card's main fact.
pub const TEXT_HEADLINE: f32 = 18.0;
/// A page's title.
pub const TEXT_TITLE: f32 = 22.0;
/// A game's name over its art, at the top of its page.
pub const TEXT_HERO: f32 = 32.0;
pub const ICON_SIZE: f32 = 14.0;

/// The band of art across the top of the game page: as high as a share of its width
/// (`ART_BAND_RATIO`, wider than Steam's 3.1:1 heroes, so the tabs stay near), within these.
pub const ART_BAND_RATIO: f32 = 3.6;
pub const ART_BAND_MIN_HEIGHT: f32 = 270.0;
pub const ART_BAND_MAX_HEIGHT: f32 = 380.0;
/// Where the band's picture starts to fade out, as a share of its height; the text sits above.
pub const ART_FADE_FROM: f32 = 0.7;
/// The soft shade around the band's Artwork button (across, down), so its white glyph reads on
/// light art (Half-Life 2's fog) with no chip of its own.
pub const ART_BUTTON_SHADE: (f32, f32) = (120.0, 72.0);
/// The largest a game's logo is drawn over its art (width, height).
pub const ART_LOGO_MAX: (f32, f32) = (480.0, 112.0);

/// Fonts, all Windows' own: the UI's text, headings and page titles, and the icon glyphs.
pub const FONT_TEXT: &str = "Segoe UI Variable Text";
pub const FONT_DISPLAY: &str = "Segoe UI Variable Display";
pub const FONT_ICONS: &str = "Segoe Fluent Icons";

/// How long the pointer rests on something before its tooltip shows, in milliseconds.
pub const TOOLTIP_DELAY_MS: u32 = 600;

/// Glyphs from Segoe Fluent Icons.
pub mod glyph {
    pub const GAME: &str = "\u{E7FC}";
    pub const ADD: &str = "\u{E710}";
    pub const SEARCH: &str = "\u{E721}";
    pub const REFRESH: &str = "\u{E72C}";
    /// "Reset to …": back to what was detected or the original (Refresh reads anew).
    pub const RESET: &str = "\u{E7A7}";
    pub const FOLDER: &str = "\u{E8B7}";
    pub const SETTINGS: &str = "\u{E713}";
    pub const PERSONALIZE: &str = "\u{E771}";
    pub const PLAY: &str = "\u{E768}";
    pub const CLOSE: &str = "\u{E8BB}";
    pub const MINIMIZE: &str = "\u{E921}";
    pub const MAXIMIZE: &str = "\u{E922}";
    pub const RESTORE: &str = "\u{E923}";
    pub const CHEVRON_DOWN: &str = "\u{E70D}";
    pub const CHEVRON_RIGHT: &str = "\u{E76C}";
    pub const CHECK: &str = "\u{E73E}";
    pub const INFO: &str = "\u{E946}";
    pub const WARNING: &str = "\u{E7BA}";
    pub const ERROR: &str = "\u{E783}";
    pub const DOCUMENT: &str = "\u{E8A5}";
    pub const LINK: &str = "\u{E71B}";
    pub const LIBRARY: &str = "\u{E8F1}";
    pub const BRUSH: &str = "\u{E790}";
    pub const PUZZLE: &str = "\u{EA86}";
    pub const CHIP: &str = "\u{E950}";
    pub const DOWNLOAD: &str = "\u{E896}";
    pub const DELETE: &str = "\u{E74D}";
    pub const OVERVIEW: &str = "\u{E80F}";
    pub const NVIDIA: &str = "\u{E7F4}";
    pub const WRENCH: &str = "\u{E90F}";
    pub const EDIT: &str = "\u{E70F}";
    pub const SAVE: &str = "\u{E74E}";
    pub const EXPORT: &str = "\u{EDE1}";
    pub const IMPORT: &str = "\u{E8B5}";
    /// My PC: the computer, its displays, memory, Windows and drives.
    pub const PC: &str = "\u{E977}";
    pub const MONITOR: &str = "\u{E7F4}";
    pub const MEMORY: &str = "\u{EEA0}";
    pub const SYSTEM: &str = "\u{E770}";
    pub const STORAGE: &str = "\u{EDA2}";
    /// The game menu's Pin / Unpin, Rename…, Hide from / Show in the list, and Remove.
    pub const PIN: &str = "\u{E718}";
    pub const UNPIN: &str = "\u{E77A}";
    pub const RENAME: &str = "\u{E8AC}";
    /// Artwork…, and the button on the game page's band.
    pub const PICTURE: &str = "\u{E8B9}";
    pub const HIDE: &str = "\u{ED1A}";
    pub const VIEW: &str = "\u{E890}";
    pub const FILTER: &str = "\u{E71C}";
    pub const REMOVE: &str = "\u{E738}";
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    /// The views (`app/src/*.rs`) spell no spacing, padding, text size, radius or colour of their
    /// own: those come from this module (`app/CLAUDE.md`, Design system). 0 is allowed; test
    /// modules aren't checked. The toolkit (`ui/`) keeps its components' own measures.
    #[test]
    fn views_use_the_design_tokens() {
        let mut found = Vec::new();
        for (name, code) in views() {
            found.extend(
                literals(&code)
                    .into_iter()
                    .map(|problem| format!("{name}: {problem}")),
            );
        }
        assert!(
            found.is_empty(),
            "views spell their own measures; use theme's tokens:\n{}",
            found.join("\n")
        );
    }

    /// The views (`app/src/*.rs`, not `ui/`): each file's name and its code before its tests, as
    /// one line without comments, so a call the formatter spread over several is read whole.
    fn views() -> Vec<(String, String)> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut views = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|extension| extension != "rs") {
                continue;
            }
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let source = std::fs::read_to_string(&path).unwrap();
            let code = source
                .lines()
                .take_while(|line| !line.trim_start().starts_with("#[cfg(test)]"))
                .map(str::trim)
                .filter(|line| !line.starts_with("//"))
                .collect::<Vec<_>>()
                .join(" ");
            views.push((name, code));
        }
        views
    }

    /// The views build their controls from `widgets.rs` (`app/CLAUDE.md`, Design system): a
    /// hover or pressed fill, a card's fill or an inline link in a view is a control made by hand.
    /// The exceptions below say why; one no longer needed fails too, so the list stays true.
    #[test]
    fn views_use_the_shared_controls() {
        const ALLOWED: [(&str, &str, &str); 10] = [
            (
                "app_view.rs",
                ".hover_bg(",
                "the title bar's caption buttons, red for Close",
            ),
            (
                "app_view.rs",
                ".pressed_bg(",
                "the title bar's caption buttons",
            ),
            (
                "filter_menu.rs",
                ".hover_bg(",
                "the flyout's lines, list items in a menu",
            ),
            ("filter_menu.rs", ".pressed_bg(", "the flyout's lines"),
            ("game_menu.rs", ".hover_bg(", "menu items"),
            ("game_menu.rs", ".pressed_bg(", "menu items"),
            ("sidebar.rs", ".hover_bg(", "game rows, list items"),
            ("sidebar.rs", ".pressed_bg(", "game rows"),
            (
                "library_page.rs",
                ".bg(theme::card())",
                "a tile's fill behind a game's icon",
            ),
            (
                "mods_view.rs",
                "link(",
                "a mod's version, a link inside its status line",
            ),
        ];
        let mut found = Vec::new();
        let mut used = Vec::new();
        for (name, code) in views() {
            for call in hand_made(&code) {
                if ALLOWED
                    .iter()
                    .any(|&(file, allowed, _)| file == name && allowed == call)
                {
                    used.push((name.clone(), call));
                } else {
                    found.push(format!("{name}: {call}…)"));
                }
            }
        }
        for (file, call, why) in ALLOWED {
            if !used
                .iter()
                .any(|(name, used)| name == file && *used == call)
            {
                found.push(format!(
                    "{file}: {call}…) is allowed ({why}) but no longer used"
                ));
            }
        }
        assert!(
            found.is_empty(),
            "views make their own controls; use widgets.rs's:
{}",
            found.join(
                "
"
            )
        );
    }

    /// The calls in `code` that make a control by hand, each once.
    fn hand_made(code: &str) -> Vec<&'static str> {
        let mut calls = Vec::new();
        for call in [".hover_bg(", ".pressed_bg(", ".bg(theme::card())"] {
            if code.contains(call) {
                calls.push(call);
            }
        }
        // `link(` alone, not `link_button(` or `open_link(`.
        let inline_link = code
            .match_indices("link(")
            .any(|(at, _)| !code[..at].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_'));
        if inline_link {
            calls.push("link(");
        }
        calls
    }

    #[test]
    fn hand_made_controls_are_found() {
        assert_eq!(
            hand_made("row([label]).hover_bg(theme::subtle_hover()).pressed_bg(x)"),
            [".hover_bg(", ".pressed_bg("]
        );
        assert_eq!(
            hand_made("col(rows).bg(theme::card())"),
            [".bg(theme::card())"]
        );
        assert_eq!(hand_made("widgets::link(\"Open\", m)"), ["link("]);
        assert!(hand_made("link_button(\"Open\").on_click(open_link(page))").is_empty());
    }

    /// What `code` spells of its own, each with the call that does.
    fn literals(code: &str) -> Vec<String> {
        let number = |arg: &str| arg.starts_with(|c: char| c.is_ascii_digit()) && arg != "0.0";
        let args = |at: usize, call: &str| {
            code[at + call.len()..]
                .split(')')
                .next()
                .unwrap_or_default()
                .to_owned()
        };
        let mut problems = Vec::new();
        for call in [
            ".gap(",
            ".pad(",
            ".pad_xy(",
            "Edges::new(",
            "Edges::xy(",
            "Edges::all(",
        ] {
            for (at, _) in code.match_indices(call) {
                let args = args(at, call);
                if args.split(',').map(str::trim).any(number) {
                    problems.push(format!("{call}{args})"));
                }
            }
        }
        // A size or radius with any number in it: a literal, or a token plus some.
        for call in [".text_size(", ".radius("] {
            for (at, _) in code.match_indices(call) {
                let args = args(at, call);
                if args.contains(|c: char| c.is_ascii_digit()) {
                    problems.push(format!("{call}{args})"));
                }
            }
        }
        for (at, _) in code.match_indices("argb(0x") {
            problems.push(format!("argb({})", args(at, "argb(")));
        }
        problems
    }

    #[test]
    fn literals_are_told_from_tokens() {
        assert_eq!(literals(".gap(8.0)"), [".gap(8.0)"]);
        assert!(literals(".gap(theme::space::S).pad(0.0)").is_empty());
        assert_eq!(
            literals("Edges::new( 24.0, 0.0, theme::space::XL, 0.0, )"),
            ["Edges::new( 24.0, 0.0, theme::space::XL, 0.0, )"]
        );
        assert_eq!(
            literals(".text_size(theme::TEXT_SUBTITLE + 2.0)"),
            [".text_size(theme::TEXT_SUBTITLE + 2.0)"]
        );
        assert!(literals(".text_size(theme::TEXT_SMALL).radius(theme::RADIUS_CHIP)").is_empty());
        assert_eq!(
            literals("const X: ColorF = theme::argb(0xFF00_0000);"),
            ["argb(0xFF00_0000)"]
        );
    }
}
