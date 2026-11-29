//! Pure Direct2D colour picker widgets for Settings ▸ Appearance ▸ Accent colour:
//!
//! - **`accent_swatch_pill`**: compact rounded colour preview beside the `[ Windows | Custom ]`
//!   mode toggle.
//! - **`accent_picker`**: inline custom accent panel with a 2D Saturation × Value colour square
//!   (two stacked Direct2D linear gradients — exact HSV space at any DPI), a 7-stop Hue spectrum
//!   bar, 12 curated preset swatches, a `#RRGGBB` hex text box, and a live contrast preview pill.

use gm_core::appearance::{ACCENT_PRESETS, format_hex_rgb, hsv_to_rgb};
use windows_canvas::ColorF;

use super::el::{Align, El, Role, TextAlign, col, glyph, pad, row, text};
use super::render::Painter;
use super::theme::{self, glyph as g};
use super::widgets::{hint, text_box};

const SV_WIDTH: f32 = 220.0;
const SV_HEIGHT: f32 = 148.0;
const HUE_HEIGHT: f32 = 18.0;
const SWATCH_SIZE: f32 = 28.0;
const HEX_INPUT_WIDTH: f32 = 104.0;
const SWATCHES_PER_ROW: usize = 6;

const RAINBOW_STOPS: [(f32, ColorF); 7] = [
    (0.0 / 6.0, ColorF::new(1.0, 0.0, 0.0, 1.0)),
    (1.0 / 6.0, ColorF::new(1.0, 1.0, 0.0, 1.0)),
    (2.0 / 6.0, ColorF::new(0.0, 1.0, 0.0, 1.0)),
    (3.0 / 6.0, ColorF::new(0.0, 1.0, 1.0, 1.0)),
    (4.0 / 6.0, ColorF::new(0.0, 0.0, 1.0, 1.0)),
    (5.0 / 6.0, ColorF::new(1.0, 0.0, 1.0, 1.0)),
    (1.0, ColorF::new(1.0, 0.0, 0.0, 1.0)),
];

/// Compact rounded preview swatch shown next to the Accent colour segmented toggle.
pub fn accent_swatch_pill<M>(color: ColorF) -> El<M> {
    row([])
        .size(28.0, 18.0)
        .radius(theme::RADIUS_CONTROL)
        .bg(color)
        .stroke(theme::card_stroke(), 1.0)
}

/// Inputs and callbacks for [`accent_picker`].
pub struct AccentPicker<'a, M, FsvIn, FsvCommit, FhueIn, FhueCommit, Fpreset, Fhex> {
    /// Current HSV `(hue 0..360, saturation 0..=1, value 0..=1)`, preserved across drags to
    /// white/black so the Hue thumb never jumps.
    pub hsv: (f32, f32, f32),
    /// Current RGB colour (used to highlight matching presets and draw the reticle fill).
    pub rgb: [u8; 3],
    /// Current text inside the `#RRGGBB` input box.
    pub hex: &'a str,
    /// Whether `hex` parses as a valid hex colour (false shows a subtle inline format hint).
    pub hex_valid: bool,
    pub on_sv_input: FsvIn,
    pub on_sv_commit: FsvCommit,
    pub on_hue_input: FhueIn,
    pub on_hue_commit: FhueCommit,
    pub on_preset: Fpreset,
    pub on_hex_change: Fhex,
    pub on_hex_enter: M,
}

/// Pure Direct2D custom accent picker: 2D Saturation × Value pad, Hue bar, 12 preset swatches,
/// `#RRGGBB` hex text box, and live contrast preview.
pub fn accent_picker<M, FsvIn, FsvCommit, FhueIn, FhueCommit, Fpreset, Fhex>(
    props: AccentPicker<'_, M, FsvIn, FsvCommit, FhueIn, FhueCommit, Fpreset, Fhex>,
) -> El<M>
where
    FsvIn: Fn(f32, f32) -> M + 'static,
    FsvCommit: Fn(f32, f32) -> M + 'static,
    FhueIn: Fn(f32) -> M + 'static,
    FhueCommit: Fn(f32) -> M + 'static,
    Fpreset: Fn([u8; 3]) -> M,
    Fhex: Fn(String) -> M + 'static,
{
    let (h, s, v) = props.hsv;
    let current = ColorF::from_rgba8(props.rgb[0], props.rgb[1], props.rgb[2], 255);
    let [pr, pg, pb] = hsv_to_rgb(h, 1.0, 1.0);
    let pure_hue = ColorF::from_rgba8(pr, pg, pb, 255);

    let on_sv_input = props.on_sv_input;
    let on_sv_commit = props.on_sv_commit;
    let sv_pad = pad(
        "accent:sv",
        (s.clamp(0.0, 1.0), (1.0 - v).clamp(0.0, 1.0)),
        move |painter: &mut Painter<'_>, rect, _| {
            let radius = theme::RADIUS_CONTROL;
            // Layer 1: white (left) -> pure hue (right).
            painter.fill_linear_rounded(
                rect,
                radius,
                (0.0, 0.5),
                (1.0, 0.5),
                &[(0.0, ColorF::WHITE), (1.0, pure_hue)],
            );
            // Layer 2: transparent (top) -> black (bottom) produces exact HSV S×V space.
            painter.fill_linear_rounded(
                rect,
                radius,
                (0.5, 0.0),
                (0.5, 1.0),
                &[(0.0, ColorF::new(0.0, 0.0, 0.0, 0.0)), (1.0, ColorF::BLACK)],
            );
            painter.stroke_rounded(rect, radius, theme::card_stroke(), 1.0);

            let cx = (rect.x + s.clamp(0.0, 1.0) * rect.w)
                .clamp(rect.x + 7.0, (rect.right() - 7.0).max(rect.x + 7.0));
            let cy = (rect.y + (1.0 - v.clamp(0.0, 1.0)) * rect.h)
                .clamp(rect.y + 7.0, (rect.bottom() - 7.0).max(rect.y + 7.0));
            painter.stroke_circle((cx, cy), 7.5, theme::with_alpha(ColorF::BLACK, 0xA6), 2.0);
            painter.fill_circle((cx, cy), 5.5, current);
            painter.stroke_circle((cx, cy), 6.2, ColorF::WHITE, 2.0);
        },
        move |(u, v_y)| on_sv_commit(u.clamp(0.0, 1.0), (1.0 - v_y).clamp(0.0, 1.0)),
    )
    .on_pad_input(move |(u, v_y)| on_sv_input(u.clamp(0.0, 1.0), (1.0 - v_y).clamp(0.0, 1.0)))
    .pad_value(format!(
        "{} ({}%, {}%)",
        format_hex_rgb(props.rgb),
        (s.clamp(0.0, 1.0) * 100.0).round() as u32,
        (v.clamp(0.0, 1.0) * 100.0).round() as u32,
    ))
    .role(Role::Slider)
    .size(SV_WIDTH, SV_HEIGHT)
    .name("Accent saturation and brightness")
    .tooltip("Drag to pick saturation and brightness");

    let on_hue_input = props.on_hue_input;
    let on_hue_commit = props.on_hue_commit;
    let hue_bar = pad(
        "accent:hue",
        ((h.rem_euclid(360.0) / 359.5).clamp(0.0, 1.0), 0.5),
        move |painter: &mut Painter<'_>, rect, _| {
            let track_h = 10.0;
            let track =
                super::el::Rect::new(rect.x, rect.y + (rect.h - track_h) / 2.0, rect.w, track_h);
            painter.fill_linear_rounded(track, 5.0, (0.0, 0.5), (1.0, 0.5), &RAINBOW_STOPS);
            painter.stroke_rounded(track, 5.0, theme::card_stroke(), 1.0);

            let ratio = (h.rem_euclid(360.0) / 360.0).clamp(0.0, 1.0);
            let cx = (rect.x + ratio * rect.w)
                .clamp(rect.x + 8.0, (rect.right() - 8.0).max(rect.x + 8.0));
            let cy = rect.y + rect.h / 2.0;
            painter.stroke_circle((cx, cy), 8.2, theme::with_alpha(ColorF::BLACK, 0x8C), 1.5);
            painter.fill_circle((cx, cy), 7.5, ColorF::WHITE);
            painter.fill_circle((cx, cy), 5.2, pure_hue);
        },
        move |(u, _)| on_hue_commit((u.clamp(0.0, 1.0) * 359.5).clamp(0.0, 359.5)),
    )
    .on_pad_input(move |(u, _)| on_hue_input((u.clamp(0.0, 1.0) * 359.5).clamp(0.0, 359.5)))
    .horizontal_only()
    .pad_value(format!("{}°", h.rem_euclid(360.0).round() as u32))
    .role(Role::Slider)
    .size(SV_WIDTH, HUE_HEIGHT)
    .name("Accent hue")
    .tooltip("Drag to pick hue");

    let left_column = col([sv_pad, hue_bar])
        .gap(theme::space::S)
        .valign(Align::Start);

    // 2 × 6 curated preset swatches.
    let mut swatch_rows: Vec<El<M>> = vec![
        text("Presets")
            .text_size(theme::TEXT_CAPTION)
            .color(theme::text_tertiary()),
    ];
    for chunk in ACCENT_PRESETS.chunks(SWATCHES_PER_ROW) {
        let buttons: Vec<El<M>> = chunk
            .iter()
            .map(|&(name, preset_rgb)| {
                let fill = ColorF::from_rgba8(preset_rgb[0], preset_rgb[1], preset_rgb[2], 255);
                let active = preset_rgb == props.rgb;
                let inner: Vec<El<M>> = if active {
                    vec![
                        glyph(g::CHECK, 12.0)
                            .color(theme::on_color(fill))
                            .text_align(TextAlign::Center)
                            .fill_width(),
                    ]
                } else {
                    Vec::new()
                };
                row(inner)
                    .size(SWATCH_SIZE, SWATCH_SIZE)
                    .radius(theme::RADIUS_CONTROL)
                    .bg(fill)
                    .hover_overlay(theme::OVER_PICTURE_HOVER)
                    .stroke(
                        if active {
                            theme::text()
                        } else {
                            theme::card_stroke()
                        },
                        if active { 1.5 } else { 1.0 },
                    )
                    .role(Role::Button)
                    .name(format!("{name} accent"))
                    .tooltip(format!("{name} ({})", format_hex_rgb(preset_rgb)))
                    .on_click((props.on_preset)(preset_rgb))
            })
            .collect();
        swatch_rows.push(row(buttons).gap(theme::space::S));
    }

    let hex_box = text_box(
        "accent:hex",
        props.hex,
        "#3B82F6",
        "Hex accent colour",
        props.on_hex_change,
    )
    .on_enter(props.on_hex_enter)
    .width(HEX_INPUT_WIDTH);

    let contrast_preview = row([text("Accent")
        .text_size(theme::TEXT_SMALL)
        .bold()
        .color(theme::text_on_accent())])
    .pad_xy(12.0, 0.0)
    .height(theme::CONTROL_HEIGHT)
    .bg(theme::accent())
    .radius(theme::RADIUS_CONTROL)
    .tooltip("Live preview of text contrast on this accent colour");

    let mut hex_line = vec![hex_box, contrast_preview];
    if !props.hex_valid {
        hex_line.push(
            text("Use #RRGGBB")
                .text_size(theme::TEXT_SMALL)
                .color(theme::amber()),
        );
    }

    let hex_group = col([
        text("Hex colour")
            .text_size(theme::TEXT_CAPTION)
            .color(theme::text_tertiary()),
        row(hex_line).gap(theme::space::S),
        hint("Paste or type any 6-digit hex colour, or drag inside the colour square."),
    ])
    .gap(theme::space::XS);

    let right_column = col([col(swatch_rows).gap(theme::space::S), hex_group])
        .gap(theme::space::M)
        .fill_width()
        .valign(Align::Start);

    row([left_column, right_column])
        .gap(theme::space::XL)
        .pad(theme::space::M)
        .bg(theme::control())
        .stroke(theme::card_stroke(), 1.0)
        .radius(theme::RADIUS_CARD)
}
