//! Draws a laid-out frame with Direct2D (windows-canvas) and DirectWrite (windows-text).
//!
//! - **`Text`** keeps DirectWrite formats and layouts, keyed by what they show, so measuring and
//!   drawing the same text reuses one layout; entries unused for a few frames are dropped. It also
//!   answers the layout's `Measure`. Every font is one Windows has (`theme`): none is embedded.
//! - **`Renderer`** owns the GPU device and the window's swap chain (a composition one, shown through
//!   DirectComposition: it can be clear, so Windows' Mica shows behind a transparent frame, whose
//!   text is then antialiased in grayscale), and keeps each picture's
//!   bitmap by key (an `ID2D1Bitmap1` made through the device context, so pictures are drawn with
//!   a chosen interpolation and source rectangle) while frames draw it: a bitmap the latest frame
//!   didn't draw is dropped (`retain_drawn`), and its picture with it when nothing else holds it.
//!   Every frame draws all that is on screen, so a page left behind frees its pictures at once.
//!   Direct2D keeps textures of its own for drawing them (a layer's, a picture pre-downscaled):
//!   `trim` lets it release those no frame has used for a while, which the shell asks for shortly
//!   after a frame dropped bitmaps (`Drawn::dropped`). A fitted picture made for its pixels is drawn on
//!   whole pixels; a cover (`El::cover`) fills its box from its centre, scaled with high-quality
//!   cubic in a rounded layer. A frame clears to the base colour and draws the tree in order: fills and
//!   outlines (hover and press states from `UiState`), text, pictures, spinners, drop-down faces,
//!   text boxes, custom painters, scroll views clipped to their viewport with their thin bars, and
//!   the keyboard focus ring; then the open drop-down's list, the text box menu and the tooltip on
//!   top.
//! - **Text boxes** (`edit`): the text (or the placeholder) clipped to the box and scrolled by its
//!   `EditState`, the selection behind it and the caret while the box has the keyboard, an IME
//!   composition underlined at the caret (`with_marked_layout`), and an accent line along the
//!   bottom of the focused box, as WinUI draws it. `edit_spec` is the text's format, which the
//!   shell's hit-testing uses too.
//! - **`Painter`** is what custom painters draw with (the Play button; the game page's art band
//!   fades with `fill_linear`, a gradient in any direction through several stops).
//!
//! A frame with a spinner reports `animating`, so the loop keeps drawing while it turns; one with an
//! animated picture playing (`El::animate`) reports when its next frame is due (`next_frame`), and
//! a frame's picture goes into the bitmap already uploaded for it (`upload`); any other frame is
//! drawn once. `present` answering `false` means the device was lost: the caller makes a
//! new renderer.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f32::consts::TAU;
use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP,
    D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1,
    D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2, D2D1_INTERPOLATION_MODE,
    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_DEFAULT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
    ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Layer, ID2D1RenderTarget,
};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIDevice3, IDXGISwapChain1};
use windows_canvas::{
    Brush, ColorF, DrawingSession, Ellipse, GpuDevice, GradientStop, RoundedRect, SwapChain,
    Vector2,
};
use windows_core::Interface;
use windows_text::{FontWeight, TextAlignment, TextFormat, TextLayout, Trimming, WordWrapping};

use super::animation::Animation;
use super::el::{Edges, El, Font, Interaction, Kind, Play, Rect, TextAlign, TextSpec};
use super::image::Picture;
use super::input::{self, Frame, ITEM_HEIGHT, UiState};
use super::layout::{Measure, Placed, item_spec};
use super::theme;

/// "Unbounded" for DirectWrite, which needs a finite width.
const UNBOUNDED: f32 = 100_000.0;
/// Layouts unused for this many frames are dropped.
const KEEP_FRAMES: u64 = 3;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct FormatKey {
    font: Font,
    size: u32,
    weight: u16,
    wrap: bool,
    align: TextAlign,
}

impl FormatKey {
    fn of(spec: &TextSpec) -> Self {
        Self {
            font: spec.font,
            size: spec.size.to_bits(),
            weight: spec.weight,
            wrap: spec.wrap,
            align: spec.align,
        }
    }
}

/// Layouts keyed by format and maximum width, then by text so cache hits look up via `&str`
/// with zero heap allocations.
type Layouts = HashMap<(FormatKey, u32), HashMap<String, (TextLayout, u64)>>;

/// DirectWrite formats and layouts, shared by layout and drawing.
pub struct Text {
    formats: RefCell<HashMap<FormatKey, TextFormat>>,
    layouts: RefCell<Layouts>,
    frame: Cell<u64>,
}

impl Default for Text {
    fn default() -> Self {
        Self::new()
    }
}

impl Text {
    pub fn new() -> Self {
        Self {
            formats: RefCell::new(HashMap::new()),
            layouts: RefCell::new(HashMap::new()),
            frame: Cell::new(0),
        }
    }

    fn format(&self, key: FormatKey) -> TextFormat {
        if let Some(format) = self.formats.borrow().get(&key) {
            return format.clone();
        }
        let family = match key.font {
            Font::Text => theme::FONT_TEXT,
            Font::Display => theme::FONT_DISPLAY,
            Font::Icons => theme::FONT_ICONS,
        };
        let mut format = TextFormat::new(family, f32::from_bits(key.size))
            .with_weight(FontWeight(key.weight))
            .with_alignment(match key.align {
                TextAlign::Start => TextAlignment::Leading,
                TextAlign::Center => TextAlignment::Center,
            });
        format = if key.wrap {
            format.with_word_wrapping(WordWrapping::Wrap)
        } else {
            format
                .with_word_wrapping(WordWrapping::NoWrap)
                .with_trimming(Trimming::Character)
        };
        self.formats.borrow_mut().insert(key, format.clone());
        format
    }

    /// Runs `f` with the layout of `spec` at most `max_width` wide.
    pub fn with_layout<R>(
        &self,
        spec: &TextSpec,
        max_width: f32,
        f: impl FnOnce(&TextLayout) -> R,
    ) -> R {
        let max_width = if max_width.is_finite() {
            max_width.max(0.0)
        } else {
            UNBOUNDED
        };
        let format_key = FormatKey::of(spec);
        let bucket = (format_key, max_width.to_bits());
        let frame = self.frame.get();
        if let Some((layout, used)) = self
            .layouts
            .borrow_mut()
            .get_mut(&bucket)
            .and_then(|by_text| by_text.get_mut(spec.text.as_str()))
        {
            *used = frame;
            return f(layout);
        }
        let layout = TextLayout::new(&spec.text, &self.format(format_key), max_width, UNBOUNDED);
        let result = f(&layout);
        self.layouts
            .borrow_mut()
            .entry(bucket)
            .or_default()
            .insert(spec.text.clone(), (layout, frame));
        result
    }

    /// Runs `f` with a layout of `spec` on one unbounded line, `marked` underlined: an IME
    /// composition in a text box. Made for the call, not kept.
    pub fn with_marked_layout<R>(
        &self,
        spec: &TextSpec,
        marked: std::ops::Range<usize>,
        f: impl FnOnce(&TextLayout) -> R,
    ) -> R {
        let format = self.format(FormatKey::of(spec));
        let mut layout = TextLayout::new(&spec.text, &format, UNBOUNDED, UNBOUNDED);
        layout.set_underline(marked, true);
        f(&layout)
    }

    /// Starts a new frame, dropping layouts no recent frame used.
    pub fn next_frame(&self) {
        let frame = self.frame.get() + 1;
        self.frame.set(frame);
        self.layouts.borrow_mut().retain(|_, by_text| {
            by_text.retain(|_, (_, used)| frame.saturating_sub(*used) <= KEEP_FRAMES);
            !by_text.is_empty()
        });
    }
}

impl Measure for Text {
    fn text(&self, spec: &TextSpec, max_width: f32) -> (f32, f32) {
        self.with_layout(spec, max_width, |layout| {
            let metrics = layout.metrics();
            (metrics.width.ceil(), metrics.height.ceil())
        })
    }
}

/// What a drawn frame needs next.
pub struct Drawn {
    /// `false`: the device was lost; make a new renderer.
    pub presented: bool,
    /// Something moves (a spinner): draw again right away.
    pub animating: bool,
    /// Pictures this frame didn't draw let go of their bitmaps: `Renderer::trim` can soon give
    /// Direct2D's own textures back too.
    pub dropped: bool,
    /// An animation's next frame is due this soon: draw again then.
    pub next_frame: Option<Duration>,
}

/// Pictures' bitmaps by key, each with its picture and the number of the frame that last drew it.
type Bitmaps = HashMap<String, (ID2D1Bitmap1, Arc<Picture>, u64)>;

/// Keeps the entries frame `frame` drew: what isn't on screen any more lets go of its bitmap.
/// Whether any was dropped.
fn retain_drawn<A, B>(map: &mut HashMap<String, (A, B, u64)>, frame: u64) -> bool {
    let before = map.len();
    map.retain(|_, (_, _, drawn)| *drawn == frame);
    map.len() < before
}

/// DirectComposition showing the swap chain in the window. A composition swap chain can be
/// transparent where an HWND one can't, so Windows' backdrop (Mica) shows where a frame leaves
/// the window clear. Kept while the renderer lives.
struct Composition {
    _device: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
}

impl Composition {
    /// `chain` as the one visual on top of `hwnd`'s client area.
    ///
    /// # Safety
    ///
    /// `hwnd` must stay a live window for as long as the composition exists.
    unsafe fn new(
        hwnd: isize,
        device: &GpuDevice,
        chain: &SwapChain,
    ) -> windows_core::Result<Self> {
        let dxgi = device.d3d_device().cast::<IDXGIDevice>()?;
        // SAFETY: `dxgi` is a live DXGI device on this thread.
        let composition: IDCompositionDevice = unsafe { DCompositionCreateDevice(&dxgi) }?;
        // SAFETY: the caller keeps `hwnd` alive for the composition's life.
        let target = unsafe { composition.CreateTargetForHwnd(HWND(hwnd as *mut _), true) }?;
        // SAFETY: a plain call on the live device.
        let visual = unsafe { composition.CreateVisual() }?;
        let swap: &IDXGISwapChain1 = chain.as_interface();
        // SAFETY: the visual takes its own reference to the swap chain.
        unsafe { visual.SetContent(swap) }?;
        // SAFETY: the target takes its own reference to the visual.
        unsafe { target.SetRoot(&visual) }?;
        // SAFETY: a plain call on the live device: shows what was set up.
        unsafe { composition.Commit() }?;
        Ok(Self {
            _device: composition,
            _target: target,
            _visual: visual,
        })
    }
}

pub struct Renderer {
    _device: GpuDevice,
    chain: SwapChain,
    _composition: Composition,
    /// Windows' backdrop shows behind the window: frames clear to nothing, not the base colour,
    /// and text is antialiased in grayscale (ClearType needs what is behind it to be opaque).
    transparent: bool,
    /// Pixels per DIP, for drawing pictures on whole pixels.
    scale: f32,
    bitmaps: Bitmaps,
    /// Frames drawn (and captured), for `retain_drawn`.
    frames: u64,
    start: Instant,
    /// Animations may play: the window is in front and Windows shows animations.
    play: bool,
    /// How many `Play::Limited` animations play in a frame (`animation::automatic_limit`).
    limit: usize,
}

impl Renderer {
    /// A swap chain for the window's client area, `width` × `height` pixels at `dpi`, shown
    /// through DirectComposition; `transparent` while Windows' backdrop shows behind it.
    ///
    /// # Safety
    ///
    /// `hwnd` must stay a live window for as long as the renderer exists (the shell drops the
    /// renderer before the window).
    pub unsafe fn new(
        hwnd: isize,
        width: u32,
        height: u32,
        dpi: f32,
        transparent: bool,
    ) -> windows_core::Result<Self> {
        let device = GpuDevice::new_or_warp()?;
        let mut chain = device.create_swap_chain(width.max(1), height.max(1))?;
        chain.set_dpi(dpi, dpi);
        // SAFETY: the caller keeps `hwnd` alive for the renderer's life.
        let composition = unsafe { Composition::new(hwnd, &device, &chain) }?;
        Ok(Self {
            _device: device,
            chain,
            _composition: composition,
            transparent,
            scale: dpi / 96.0,
            bitmaps: HashMap::new(),
            frames: 0,
            start: Instant::now(),
            play: true,
            limit: super::animation::automatic_limit(),
        })
    }

    /// Whether animations may play (see `play`); stopped, they show their still pictures.
    pub fn set_play(&mut self, play: bool) {
        self.play = play;
    }

    /// Whether Windows' backdrop shows behind the window (see `transparent`).
    pub fn set_transparent(&mut self, transparent: bool) {
        self.transparent = transparent;
    }

    pub fn resize(&mut self, width: u32, height: u32, dpi: f32) -> windows_core::Result<()> {
        if self.chain.width() != width.max(1) || self.chain.height() != height.max(1) {
            self.chain.resize(width.max(1), height.max(1))?;
        }
        self.chain.set_dpi(dpi, dpi);
        self.scale = dpi / 96.0;
        Ok(())
    }

    pub fn draw<M: Clone>(
        &mut self,
        frame: &Frame<M>,
        ui: &UiState,
        text: &Text,
    ) -> windows_core::Result<Drawn> {
        let elapsed = self.start.elapsed().as_secs_f32();
        let session = self.chain.begin_draw()?;
        let mode = if self.transparent {
            session.clear(ColorF::new(0.0, 0.0, 0.0, 0.0));
            D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE
        } else {
            session.clear(theme::base());
            D2D1_TEXT_ANTIALIAS_MODE_DEFAULT
        };
        // SAFETY: a plain setting on the session's live device context.
        unsafe {
            session
                .as_interface::<ID2D1DeviceContext>()
                .SetTextAntialiasMode(mode)
        };
        let brush = session.create_solid_brush(ColorF::WHITE)?;
        self.frames += 1;
        let mut painter = Painter {
            session: &session,
            brush: &brush,
            text,
            scale: self.scale,
            alpha: 1.0,
            bitmaps: &mut self.bitmaps,
            frame: self.frames,
            elapsed,
            now: Instant::now(),
            animating: false,
            play: self.play,
            within_hover: false,
            next_frame: None,
            limited: self.limit,
        };
        painter.element(&frame.root, &frame.placed, ui);
        painter.overlays(frame, ui);
        let (animating, next_frame) = (painter.animating, painter.next_frame);
        let dropped = retain_drawn(&mut self.bitmaps, self.frames);
        // The session ends (EndDraw) before presenting.
        drop(session);
        let presented = self.chain.present()?;
        Ok(Drawn {
            presented,
            animating,
            dropped,
            next_frame,
        })
    }

    /// Lets Direct2D release the textures it keeps for drawing (layers, pre-downscaled pictures,
    /// cached allocations) that no frame has used for `idle_ms`: once a page's pictures are gone,
    /// their GPU memory goes too. What the next frame needs is made again.
    pub fn trim(&self, idle_ms: u32) {
        let device: &ID2D1Device = self._device.d2d_device().as_interface();
        // SAFETY: a plain call on the live device; it only releases what Direct2D cached.
        unsafe { device.ClearResources(idle_ms) };
        let d3d: &ID3D11Device = self._device.d3d_device().as_interface();
        // Direct3D destroys released textures at its next flush, and the window may draw nothing
        // for a long while.
        // SAFETY: a plain query on the live device.
        if let Ok(context) = unsafe { d3d.GetImmediateContext() } {
            // SAFETY: a plain call on the device's live immediate context.
            unsafe { context.Flush() };
        }
        // The driver's own buffers, as an app being suspended gives them back.
        if let Ok(dxgi) = d3d.cast::<IDXGIDevice3>() {
            // SAFETY: a plain call on the live device, after Direct2D let go of its resources.
            unsafe { dxgi.Trim() };
        }
    }
}

impl Renderer {
    /// Draws `frame` offscreen, one pixel per DIP, and returns its premultiplied BGRA pixels: the
    /// frame capture checks use (`shell::WM_CAPTURE`), since an agent session can't see the screen.
    pub fn capture<M: Clone>(
        &mut self,
        frame: &Frame<M>,
        ui: &UiState,
        text: &Text,
    ) -> windows_core::Result<(u32, u32, Vec<u8>)> {
        let width = ui.window.w.ceil().max(1.0) as u32;
        let height = ui.window.h.ceil().max(1.0) as u32;
        let target = self._device.create_render_target(width, height)?;
        let elapsed = self.start.elapsed().as_secs_f32();
        self.frames += 1;
        let drawn = self.frames;
        let bitmaps = &mut self.bitmaps;
        target.draw(|session| {
            session.clear(theme::base());
            let brush = session.create_solid_brush(ColorF::WHITE)?;
            let mut painter = Painter {
                session,
                brush: &brush,
                text,
                // One pixel per DIP.
                scale: 1.0,
                alpha: 1.0,
                bitmaps: &mut *bitmaps,
                frame: drawn,
                elapsed,
                now: Instant::now(),
                animating: false,
                // A capture shows still pictures.
                play: false,
                within_hover: false,
                next_frame: None,
                limited: 0,
            };
            painter.element(&frame.root, &frame.placed, ui);
            painter.overlays(frame, ui);
            Ok(())
        })?;
        retain_drawn(&mut self.bitmaps, drawn);
        Ok((width, height, target.read_pixels()?))
    }
}

fn to_canvas(rect: Rect) -> windows_canvas::Rect {
    windows_canvas::Rect::from_xywh(rect.x, rect.y, rect.w, rect.h)
}

fn d2d_rect(rect: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: rect.x,
        top: rect.y,
        right: rect.right(),
        bottom: rect.bottom(),
    }
}

/// The part of a `width` × `height` picture that fills a `box_width` × `box_height` box, cut
/// around its centre: `(x, y, width, height)` in the picture's pixels. A 3:4 cover on a 2:3 tile
/// loses a strip at its left and right; a landscape picture keeps its middle.
fn cover_source(width: f32, height: f32, box_width: f32, box_height: f32) -> (f32, f32, f32, f32) {
    let scale = (box_width / width).max(box_height / height);
    let (kept_width, kept_height) = (box_width / scale, box_height / scale);
    (
        (width - kept_width) / 2.0,
        (height - kept_height) / 2.0,
        kept_width,
        kept_height,
    )
}

/// What elements and custom painters draw with.
pub struct Painter<'a> {
    session: &'a DrawingSession<'a>,
    brush: &'a Brush,
    text: &'a Text,
    /// Pixels per DIP.
    scale: f32,
    /// Multiplies every colour's alpha (an element's opacity, a disabled subtree).
    alpha: f32,
    bitmaps: &'a mut Bitmaps,
    /// This frame's number, stamped on each bitmap it draws.
    frame: u64,
    elapsed: f32,
    /// The frame's time, for the hover fades and animations.
    now: Instant,
    animating: bool,
    /// Animations may play (`Renderer::play`).
    play: bool,
    /// Drawing inside the element under the pointer: images that play on hover play.
    within_hover: bool,
    /// The soonest an animation's next frame is due.
    next_frame: Option<Duration>,
    /// How many more `Play::Limited` animations may play in this frame.
    limited: usize,
}

/// `from` moved towards `to` by `amount` (0–1); a missing colour is the other one, transparent.
fn blend(from: Option<ColorF>, to: Option<ColorF>, amount: f32) -> Option<ColorF> {
    if amount <= 0.0 || from == to {
        return from;
    }
    if amount >= 1.0 {
        return to;
    }
    let clear = |c: ColorF| ColorF::new(c.r, c.g, c.b, 0.0);
    let (a, b) = match (from, to) {
        (Some(a), Some(b)) => (a, b),
        (Some(a), None) => (a, clear(a)),
        (None, Some(b)) => (clear(b), b),
        (None, None) => return None,
    };
    let mix = |x: f32, y: f32| x + (y - x) * amount;
    Some(ColorF::new(
        mix(a.r, b.r),
        mix(a.g, b.g),
        mix(a.b, b.b),
        mix(a.a, b.a),
    ))
}

impl Painter<'_> {
    fn paint(&self, color: ColorF) -> &Brush {
        self.brush
            .set_color(ColorF::new(color.r, color.g, color.b, color.a * self.alpha));
        self.brush
    }

    pub fn fill_rect(&self, rect: Rect, color: ColorF) {
        self.session.fill_rect(&to_canvas(rect), self.paint(color));
    }

    pub fn fill_rounded(&self, rect: Rect, radius: f32, color: ColorF) {
        if radius <= 0.0 {
            return self.fill_rect(rect, color);
        }
        self.session.fill_rounded_rect(
            &RoundedRect::uniform(to_canvas(rect), radius),
            self.paint(color),
        );
    }

    pub fn stroke_rounded(&self, rect: Rect, radius: f32, color: ColorF, width: f32) {
        self.session.draw_rounded_rect(
            &RoundedRect::uniform(to_canvas(rect), radius),
            self.paint(color),
            width,
        );
    }

    pub fn line(&self, from: (f32, f32), to: (f32, f32), color: ColorF, width: f32) {
        self.session.draw_line(
            Vector2::new(from.0, from.1),
            Vector2::new(to.0, to.1),
            self.paint(color),
            width,
        );
    }

    /// A rounded rectangle filled with a vertical gradient from `top` to `bottom`.
    pub fn fill_gradient(&self, rect: Rect, radius: f32, top: ColorF, bottom: ColorF) {
        let fade = |c: ColorF| ColorF::new(c.r, c.g, c.b, c.a * self.alpha);
        let Ok(gradient) = self.session.create_linear_gradient(
            Vector2::new(rect.x, rect.y),
            Vector2::new(rect.x, rect.bottom()),
            &[
                GradientStop::new(0.0, fade(top)),
                GradientStop::new(1.0, fade(bottom)),
            ],
        ) else {
            return self.fill_rounded(rect, radius, top);
        };
        self.session
            .fill_rounded_rect(&RoundedRect::uniform(to_canvas(rect), radius), &gradient);
    }

    /// A rounded rectangle filled with a linear gradient along `from` → `to` (fractions of `rect`).
    pub fn fill_linear_rounded(
        &self,
        rect: Rect,
        radius: f32,
        from: (f32, f32),
        to: (f32, f32),
        stops: &[(f32, ColorF)],
    ) {
        let at = |(x, y): (f32, f32)| Vector2::new(rect.x + rect.w * x, rect.y + rect.h * y);
        let stops: Vec<GradientStop> = stops
            .iter()
            .map(|&(offset, c)| {
                GradientStop::new(offset, ColorF::new(c.r, c.g, c.b, c.a * self.alpha))
            })
            .collect();
        if let Ok(gradient) = self
            .session
            .create_linear_gradient(at(from), at(to), &stops)
        {
            if radius <= 0.0 {
                self.session.fill_rect(&to_canvas(rect), &gradient);
            } else {
                self.session
                    .fill_rounded_rect(&RoundedRect::uniform(to_canvas(rect), radius), &gradient);
            }
        }
    }

    pub fn fill_circle(&self, center: (f32, f32), radius: f32, color: ColorF) {
        self.session.fill_ellipse(
            &Ellipse::circle(Vector2::new(center.0, center.1), radius),
            self.paint(color),
        );
    }

    pub fn stroke_circle(&self, center: (f32, f32), radius: f32, color: ColorF, width: f32) {
        self.session.draw_ellipse(
            &Ellipse::circle(Vector2::new(center.0, center.1), radius),
            self.paint(color),
            width,
        );
    }

    /// A rectangle filled with a gradient along the line from `from` to `to` (in its own
    /// fractions: (0, 0) is its top-left corner, (1, 1) its bottom-right), through `stops` (an
    /// offset along that line, and the colour there). The game page's art fades into the page this
    /// way.
    pub fn fill_linear(
        &self,
        rect: Rect,
        from: (f32, f32),
        to: (f32, f32),
        stops: &[(f32, ColorF)],
    ) {
        let at = |(x, y): (f32, f32)| Vector2::new(rect.x + rect.w * x, rect.y + rect.h * y);
        let stops: Vec<GradientStop> = stops
            .iter()
            .map(|&(offset, c)| {
                GradientStop::new(offset, ColorF::new(c.r, c.g, c.b, c.a * self.alpha))
            })
            .collect();
        if let Ok(gradient) = self
            .session
            .create_linear_gradient(at(from), at(to), &stops)
        {
            self.session.fill_rect(&to_canvas(rect), &gradient);
        }
    }

    /// A rectangle filled with an elliptical gradient around `centre` (in DIPs from the
    /// rectangle's top-left corner) with `radius` (across and down, in DIPs), through `stops` (0 at
    /// the centre, 1 at the edge; past it the last colour). Only the rectangle is filled, so the
    /// ellipse may reach past it. The game page's band shades its Artwork button's corner this way.
    pub fn fill_radial(
        &self,
        rect: Rect,
        centre: (f32, f32),
        radius: (f32, f32),
        stops: &[(f32, ColorF)],
    ) {
        let stops: Vec<GradientStop> = stops
            .iter()
            .map(|&(offset, c)| {
                GradientStop::new(offset, ColorF::new(c.r, c.g, c.b, c.a * self.alpha))
            })
            .collect();
        let centre = Vector2::new(rect.x + centre.0, rect.y + centre.1);
        if let Ok(gradient) = self
            .session
            .create_radial_gradient(centre, radius.0, radius.1, &stops)
        {
            self.session.fill_rect(&to_canvas(rect), &gradient);
        }
    }

    /// A soft glow: rounded rectangles growing outwards at falling opacity.
    pub fn glow(&self, rect: Rect, radius: f32, color: ColorF, spread: f32) {
        let steps = 6;
        for step in 1..=steps {
            let grow = spread * step as f32 / steps as f32;
            let alpha = color.a * 0.10 * (1.0 - step as f32 / (steps as f32 + 1.0));
            let ring = Rect::new(
                rect.x - grow,
                rect.y - grow + grow * 0.4,
                rect.w + 2.0 * grow,
                rect.h + 2.0 * grow,
            );
            self.fill_rounded(
                ring,
                radius + grow,
                ColorF::new(color.r, color.g, color.b, alpha),
            );
        }
    }

    /// Text in a rectangle: wrapped from its top, or one line centred vertically.
    pub fn text(&self, spec: &TextSpec, rect: Rect) {
        if rect.w <= 0.0 {
            return;
        }
        self.text.with_layout(spec, rect.w, |layout| {
            let y = if spec.wrap {
                rect.y
            } else {
                rect.y + ((rect.h - layout.metrics().height) / 2.0).max(0.0)
            };
            self.session.draw_text_layout(
                Vector2::new(rect.x, y.round()),
                layout,
                self.paint(spec.color),
            );
        });
    }

    /// The size `spec` takes at most `max_width` wide.
    pub fn measure(&self, spec: &TextSpec, max_width: f32) -> (f32, f32) {
        self.text.text(spec, max_width)
    }

    /// A premultiplied BGRA picture as a bitmap on this session's device, at 96 DPI, so its DIPs
    /// are its pixels (`DrawBitmap`'s source rectangles).
    fn create_bitmap(&self, picture: &Picture) -> Option<ID2D1Bitmap1> {
        let pitch = valid_picture_pitch(picture)?;
        let context = self.session.as_interface::<ID2D1DeviceContext>();
        let properties = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            colorContext: ManuallyDrop::new(None),
        };
        let size = D2D_SIZE_U {
            width: picture.width,
            height: picture.height,
        };
        // SAFETY: `valid_picture_pitch` verified `width > 0`, `height > 0`, `pitch = width * 4`,
        // and `pixels.len() >= pitch * height`; `properties` lives for the call and holds no
        // interface to release.
        unsafe {
            context.CreateBitmap(
                size,
                Some(picture.pixels.as_ptr().cast()),
                pitch,
                &properties,
            )
        }
        .ok()
    }

    /// Uploads `picture` once per key, again when the view hands over another, and marks it drawn
    /// in this frame. False when it can't be.
    fn upload(&mut self, key: &str, picture: &Arc<Picture>) -> bool {
        let Some(pitch) = valid_picture_pitch(picture) else {
            return false;
        };
        if let Some((bitmap, kept, drawn)) = self.bitmaps.get_mut(key) {
            if Arc::ptr_eq(kept, picture) {
                *drawn = self.frame;
                return true;
            }
            // Another picture of the same size (an animation's next frame) goes into the same
            // bitmap.
            if (kept.width, kept.height) == (picture.width, picture.height) {
                // SAFETY: `valid_picture_pitch` verified `pixels.len() >= pitch * height` for the
                // bitmap's size and pitch, for the whole bitmap (no rectangle).
                let copied =
                    unsafe { bitmap.CopyFromMemory(None, picture.pixels.as_ptr().cast(), pitch) };
                if copied.is_ok() {
                    *kept = Arc::clone(picture);
                    *drawn = self.frame;
                    return true;
                }
            }
        }
        let Some(bitmap) = self.create_bitmap(picture) else {
            return false;
        };
        self.bitmaps
            .insert(key.to_owned(), (bitmap, Arc::clone(picture), self.frame));
        true
    }

    /// Draws `source` (in the bitmap's pixels; all of it when `None`) into `dest`.
    fn draw_bitmap(
        &self,
        bitmap: &ID2D1Bitmap1,
        dest: Rect,
        source: Option<D2D_RECT_F>,
        mode: D2D1_INTERPOLATION_MODE,
    ) {
        let context = self.session.as_interface::<ID2D1DeviceContext>();
        let dest = d2d_rect(dest);
        // SAFETY: both rectangles live for the call; `bitmap` was made on this session's device.
        unsafe {
            context.DrawBitmap(
                bitmap,
                Some(&dest),
                self.alpha,
                mode,
                source.as_ref().map(|source| source as *const D2D_RECT_F),
                None,
            )
        };
    }

    /// A picture filling `rect`, cut around its centre (`cover_source`), scaled with high-quality
    /// cubic filtering, its corners rounded by `radius` in a rounded layer.
    fn cover(&mut self, key: &str, picture: &Arc<Picture>, rect: Rect, radius: f32) {
        if rect.w <= 0.0 || rect.h <= 0.0 || !self.upload(key, picture) {
            return;
        }
        let (x, y, w, h) =
            cover_source(picture.width as f32, picture.height as f32, rect.w, rect.h);
        let Some((bitmap, _, _)) = self.bitmaps.get(key) else {
            return;
        };
        let source = D2D_RECT_F {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        let rounded = radius > 0.0 && self.push_rounded(rect, radius);
        self.draw_bitmap(
            bitmap,
            rect,
            Some(source),
            D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
        );
        if rounded {
            self.pop_layer();
        }
    }

    /// Fades what follows to nothing towards the bottom of `rect`: fully drawn down to `from` (a
    /// share of its height), then less and less, until `pop_layer`. False when the layer couldn't
    /// be pushed (nothing then fades).
    fn push_fade(&self, rect: Rect, from: f32) -> bool {
        let context = self.session.as_interface::<ID2D1DeviceContext>();
        // The render target's simpler form; the device context's own takes colour spaces.
        let target: &ID2D1RenderTarget = context;
        let white = |a: f32| D2D1_COLOR_F {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a,
        };
        let stops = [
            D2D1_GRADIENT_STOP {
                position: from.clamp(0.0, 1.0),
                color: white(1.0),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: white(0.0),
            },
        ];
        // SAFETY: `stops` holds the two stops and lives for the call.
        let collection = unsafe {
            target.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
        };
        let Ok(collection) = collection else {
            return false;
        };
        let line = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: Vector2::new(rect.x, rect.y),
            endPoint: Vector2::new(rect.x, rect.bottom()),
        };
        // SAFETY: `line` lives for the call; the collection was made on this context.
        let Ok(brush) = (unsafe { target.CreateLinearGradientBrush(&line, None, &collection) })
        else {
            return false;
        };
        let mut parameters = D2D1_LAYER_PARAMETERS1 {
            contentBounds: d2d_rect(rect),
            geometricMask: ManuallyDrop::new(None),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Default::default(),
            opacity: 1.0,
            opacityBrush: ManuallyDrop::new(Some((*brush).clone())),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        // The identity: the brush is in the same coordinates as the drawing.
        parameters.maskTransform.m11 = 1.0;
        parameters.maskTransform.m22 = 1.0;
        // SAFETY: `parameters` lives for the call, which takes its own reference to the brush; the
        // session is between BeginDraw and EndDraw, and `pop_layer` follows.
        unsafe { context.PushLayer(&parameters, None::<&ID2D1Layer>) };
        // SAFETY: the brush's reference is released once, here; `parameters` isn't used after.
        unsafe { ManuallyDrop::drop(&mut parameters.opacityBrush) };
        true
    }

    /// Clips what follows to `rect` with corners of `radius`, antialiased, until `pop_layer`.
    /// False when the layer couldn't be pushed (nothing is then clipped).
    fn push_rounded(&self, rect: Rect, radius: f32) -> bool {
        let context = self.session.as_interface::<ID2D1DeviceContext>();
        // SAFETY: a plain query on the live context.
        let Ok(factory) = (unsafe { context.GetFactory() }) else {
            return false;
        };
        let shape = D2D1_ROUNDED_RECT {
            rect: d2d_rect(rect),
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: `shape` lives for the call.
        let Ok(geometry) = (unsafe { factory.CreateRoundedRectangleGeometry(&shape) }) else {
            return false;
        };
        let mut parameters = D2D1_LAYER_PARAMETERS1 {
            contentBounds: d2d_rect(rect),
            geometricMask: ManuallyDrop::new(Some((*geometry).clone())),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Default::default(),
            opacity: 1.0,
            opacityBrush: ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        // The identity: the mask is in the same coordinates as the drawing.
        parameters.maskTransform.m11 = 1.0;
        parameters.maskTransform.m22 = 1.0;
        // SAFETY: `parameters` lives for the call, which takes its own reference to the mask; the
        // session is between BeginDraw and EndDraw, and `pop_layer` follows.
        unsafe { context.PushLayer(&parameters, None::<&ID2D1Layer>) };
        // SAFETY: the mask's reference is released once, here; `parameters` isn't used after.
        unsafe { ManuallyDrop::drop(&mut parameters.geometricMask) };
        true
    }

    fn pop_layer(&self) {
        let context = self.session.as_interface::<ID2D1DeviceContext>();
        // SAFETY: pairs with the `push_rounded` just before it, in the same session.
        unsafe { context.PopLayer() };
    }

    fn picture(&mut self, key: &str, picture: &Arc<Picture>, rect: Rect) {
        if !self.upload(key, picture) {
            return;
        }
        let Some((bitmap, _, _)) = self.bitmaps.get(key) else {
            return;
        };
        let (w, h) = (picture.width.max(1) as f32, picture.height.max(1) as f32);
        let fit = (rect.w / w).min(rect.h / h);
        let (dw, dh) = (w * fit, h * fit);
        let mut dest = Rect::new(
            rect.x + (rect.w - dw) / 2.0,
            rect.y + (rect.h - dh) / 2.0,
            dw,
            dh,
        );
        // A picture made for the pixels it takes (icons) lands on whole pixels, so each of its
        // pixels is one on screen and nothing blurs it; any other is scaled as it is drawn.
        let mode = if (dw * self.scale - w).abs() < 0.5 && (dh * self.scale - h).abs() < 0.5 {
            let snap = |value: f32| (value * self.scale).round() / self.scale;
            dest = Rect::new(snap(dest.x), snap(dest.y), w / self.scale, h / self.scale);
            D2D1_INTERPOLATION_MODE_LINEAR
        } else {
            D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC
        };
        self.draw_bitmap(bitmap, dest, None, mode);
    }

    fn spinner(&mut self, rect: Rect) {
        self.animating = true;
        let (cx, cy) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
        let radius = rect.w.min(rect.h) / 2.0 - 2.0;
        let dot = (rect.w.min(rect.h) / 10.0).max(1.5);
        let dots = 8;
        for i in 0..dots {
            let angle = self.elapsed * 5.0 + i as f32 * TAU / dots as f32;
            let alpha = (i + 1) as f32 / dots as f32;
            let center = Vector2::new(cx + radius * angle.cos(), cy + radius * angle.sin());
            self.session.fill_ellipse(
                &Ellipse::circle(center, dot),
                self.paint(theme::with_alpha(theme::text(), (alpha * 255.0) as u8)),
            );
        }
    }

    fn push_clip(&self, rect: Rect) {
        let context = self.session.as_interface::<ID2D1DeviceContext>();
        let clip = D2D_RECT_F {
            left: rect.x,
            top: rect.y,
            right: rect.right(),
            bottom: rect.bottom(),
        };
        // SAFETY: `clip` is a valid rectangle for the call; the session is between BeginDraw and
        // EndDraw, and every push is popped by `pop_clip` before the session ends.
        unsafe { context.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
    }

    fn pop_clip(&self) {
        let context = self.session.as_interface::<ID2D1DeviceContext>();
        // SAFETY: pairs with the `push_clip` just before it, in the same session.
        unsafe { context.PopAxisAlignedClip() };
    }

    fn element<M>(&mut self, el: &El<M>, placed: &Placed, ui: &UiState) {
        if placed.clip.is_empty() {
            return;
        }
        let saved = self.alpha;
        self.alpha *= el.opacity
            * if el.enabled {
                1.0
            } else {
                super::theme::DISABLED_OPACITY
            };
        let rect = placed.rect;
        let faded = el.fade_out.is_some_and(|from| self.push_fade(rect, from));
        let hover = ui.hover == Some(placed.id);
        let pressed = hover && ui.pressed == Some(placed.id);
        let within_hover = self.within_hover;
        self.within_hover |= hover;
        let fill = if pressed {
            input::fill_for(el, true, true)
        } else {
            // The hover fill fades in and out (`input::HOVER_FADE`).
            let amount = ui.hover_amount(placed.id, self.now);
            if amount > 0.0 && amount < 1.0 && el.enabled && el.hover_fill.is_some() {
                self.animating = true;
            }
            blend(
                input::fill_for(el, false, false),
                input::fill_for(el, true, false),
                amount,
            )
        };
        if let Some(fill) = fill {
            self.fill_rounded(rect, el.radius, fill);
        }
        if let Some((color, width)) = el.stroke {
            self.stroke_rounded(rect.inset(Edges::all(width / 2.0)), el.radius, color, width);
        }
        match &el.kind {
            Kind::Box | Kind::Scroll => {}
            Kind::Edit {
                text, placeholder, ..
            } => self.edit(placed, text, placeholder, ui),
            Kind::Text(spec) => self.text(spec, rect.inset(el.padding)),
            Kind::Image {
                key,
                picture,
                cover,
                animation,
            } => {
                let picture = match animation {
                    Some((animation, play)) => self.animation_frame(animation, *play, picture),
                    None => Arc::clone(picture),
                };
                if *cover {
                    self.cover(key, &picture, rect.inset(el.padding), el.radius);
                } else {
                    self.picture(key, &picture, rect.inset(el.padding));
                }
            }
            Kind::Spinner => self.spinner(rect),
            Kind::DropDown {
                items, selected, ..
            } => {
                self.dropdown_face(rect, items, *selected, hover, pressed);
            }
            Kind::Paint(painter) | Kind::Pad { painter, .. } => {
                let interaction = Interaction {
                    hover,
                    pressed,
                    focused: ui.focus == Some(placed.id),
                    enabled: el.enabled,
                };
                painter(self, rect, interaction);
            }
            Kind::Slider {
                value,
                min,
                max,
                unit,
                ..
            } => {
                // While dragged, the value under the pointer.
                let value = match ui.sliding {
                    Some((id, dragged)) if id == placed.id => dragged,
                    _ => *value,
                };
                self.slider(rect, (value, *min, *max), unit, hover || pressed);
            }
        }
        if let Some(info) = placed.scroll {
            self.push_clip(info.viewport.intersect(&placed.clip));
            for (child, child_placed) in el.children.iter().zip(&placed.children) {
                self.element(child, child_placed, ui);
            }
            self.pop_clip();
            if let Some(thumb) = input::thumb_rect(&info, ui.scrollbar_hover == Some(placed.id)) {
                let color = if ui.scrollbar_hover == Some(placed.id) {
                    0x8C
                } else {
                    0x5C
                };
                self.fill_rounded(
                    thumb,
                    thumb.w / 2.0,
                    theme::with_alpha(theme::text(), color),
                );
            }
        } else {
            for (child, child_placed) in el.children.iter().zip(&placed.children) {
                self.element(child, child_placed, ui);
            }
        }
        // Over the children: a cover tile's picture would hide a hover fill.
        if let Some(tint) = el.hover_overlay.filter(|_| el.enabled) {
            let amount = if pressed {
                1.6
            } else {
                ui.hover_amount(placed.id, self.now)
            };
            if amount > 0.0 && amount < 1.0 {
                self.animating = true;
            }
            if amount > 0.0 {
                let tint = ColorF::new(tint.r, tint.g, tint.b, (tint.a * amount).min(1.0));
                self.fill_rounded(rect, el.radius, tint);
            }
        }
        // A text box shows its focus with the caret and its accent line instead.
        if ui.focus_visible && ui.focus == Some(placed.id) && !matches!(el.kind, Kind::Edit { .. })
        {
            let ring = rect.inset(Edges::all(-2.0));
            self.stroke_rounded(ring, el.radius + 2.0, theme::text(), 2.0);
        }
        if faded {
            self.pop_layer();
        }
        self.alpha = saved;
        self.within_hover = within_hover;
    }

    /// The picture an animated image draws now: its frame while it plays (`Play`), else its still
    /// `picture`. Notes when its next frame is due.
    fn animation_frame(
        &mut self,
        animation: &Animation,
        play: Play,
        picture: &Arc<Picture>,
    ) -> Arc<Picture> {
        let playing = self.play
            && match play {
                Play::Always => true,
                Play::OnHover => self.within_hover,
                // Under the pointer it plays whatever the limit; else while some is left.
                Play::Limited => {
                    self.within_hover
                        || match self.limited.checked_sub(1) {
                            Some(left) => {
                                self.limited = left;
                                true
                            }
                            None => false,
                        }
                }
            };
        let (frame, next) = animation.frame(self.now, playing);
        if let Some(next) = next {
            self.next_frame = Some(self.next_frame.map_or(next, |soonest| soonest.min(next)));
        }
        frame.unwrap_or_else(|| Arc::clone(picture))
    }

    /// A text box's inside: its text or placeholder, the selection, the caret and an IME
    /// composition while it has the keyboard, and the focused box's accent line.
    fn edit(&mut self, placed: &Placed, text: &str, placeholder: &str, ui: &UiState) {
        let rect = placed.rect;
        let inner = input::edit_inner(rect);
        let focused = ui.focus == Some(placed.id);
        let state = ui.edits.get(&placed.id);
        let scroll = state.map_or(0.0, |state| state.scroll);
        let composing = ui
            .composition
            .as_ref()
            .filter(|composition| focused && composition.id == placed.id);
        let x = inner.x - scroll;
        self.push_clip(inner.intersect(&placed.clip));
        if text.is_empty() && composing.is_none() {
            if !placeholder.is_empty() {
                let spec = edit_spec(placeholder, theme::text_tertiary());
                self.text.with_layout(&spec, f32::INFINITY, |layout| {
                    let y = line_top(rect, layout);
                    self.session.draw_text_layout(
                        Vector2::new(inner.x, y),
                        layout,
                        self.paint(spec.color),
                    );
                });
            }
            if focused && ui.caret_on {
                let spec = edit_spec("", theme::text());
                self.text.with_layout(&spec, f32::INFINITY, |layout| {
                    let caret = layout.caret_bounds(0, false);
                    let y = line_top(rect, layout);
                    self.caret(inner.x + caret.left, y + caret.top, caret.height());
                });
            }
        } else if let Some(composition) = composing {
            // The composition stands in for the selection until the IME gives its result.
            let selection = state.map_or(text.len()..text.len(), |s| s.edit.selection());
            let shown = format!(
                "{}{}{}",
                &text[..selection.start],
                composition.text,
                &text[selection.end..]
            );
            let marked = selection.start..selection.start + composition.text.len();
            let caret = selection.start + composition.cursor.min(composition.text.len());
            let spec = edit_spec(&shown, theme::text());
            self.text.with_marked_layout(&spec, marked, |layout| {
                let y = line_top(rect, layout);
                self.session
                    .draw_text_layout(Vector2::new(x, y), layout, self.paint(spec.color));
                if ui.caret_on {
                    let bounds = caret_at(layout, &shown, caret);
                    self.caret(x + bounds.left, y + bounds.top, bounds.height());
                }
            });
        } else {
            let spec = edit_spec(text, theme::text());
            self.text.with_layout(&spec, f32::INFINITY, |layout| {
                let y = line_top(rect, layout);
                if let Some(state) = state.filter(|state| focused && state.edit.has_selection()) {
                    for part in layout.range_bounds(state.edit.selection()) {
                        let mark =
                            Rect::new(x + part.left, y + part.top, part.width(), part.height());
                        self.fill_rect(mark, theme::text_selection());
                    }
                }
                self.session
                    .draw_text_layout(Vector2::new(x, y), layout, self.paint(spec.color));
                if focused
                    && ui.caret_on
                    && let Some(state) = state
                {
                    let bounds = caret_at(layout, text, state.edit.caret());
                    self.caret(x + bounds.left, y + bounds.top, bounds.height());
                }
            });
        }
        self.pop_clip();
        if focused {
            let inset = theme::RADIUS_CONTROL / 2.0;
            let line = Rect::new(
                rect.x + inset,
                rect.bottom() - 2.0,
                rect.w - 2.0 * inset,
                2.0,
            );
            self.fill_rounded(line, 1.0, theme::accent());
        }
    }

    /// The text caret: a line one DIP wide.
    fn caret(&self, x: f32, y: f32, height: f32) {
        let x = x.round() + 0.5;
        self.line((x, y), (x, y + height), theme::text(), 1.0);
    }

    /// The text box menu: Cut, Copy, Paste and Select all with their shortcuts, greyed when they
    /// can't act.
    fn edit_menu(&self, menu: &input::EditMenu) {
        let rect = menu.rect;
        self.glow(
            rect,
            theme::RADIUS_FLYOUT,
            theme::with_alpha(ColorF::BLACK, 0xFF),
            10.0,
        );
        self.fill_rounded(rect, theme::RADIUS_FLYOUT, theme::flyout());
        self.stroke_rounded(
            rect.inset(Edges::all(0.5)),
            theme::RADIUS_FLYOUT,
            theme::flyout_stroke(),
            1.0,
        );
        for (index, command) in input::EditCommand::ALL.iter().enumerate() {
            let row = menu.row(index);
            let enabled = menu.enabled[index];
            if enabled && menu.hover == Some(index) {
                self.fill_rounded(row, theme::RADIUS_CONTROL, theme::subtle_hover());
            }
            let mut label = item_spec(command.label());
            let mut keys = item_spec(command.shortcut());
            keys.size = theme::TEXT_SMALL;
            keys.color = theme::text_tertiary();
            if !enabled {
                label.color = theme::with_alpha(theme::text(), 0x5C);
                keys.color = theme::with_alpha(theme::text(), 0x40);
            }
            self.text(&label, Rect::new(row.x + 12.0, row.y, row.w - 24.0, row.h));
            let width = self.measure(&keys, row.w).0;
            self.text(
                &keys,
                Rect::new(row.right() - 12.0 - width, row.y, width + 1.0, row.h),
            );
        }
    }

    /// A slider: the track, its filled part, the thumb (a ring with an accent dot that grows
    /// under the pointer, as WinUI's does) and the value.
    fn slider(&self, rect: Rect, (value, min, max): (u32, u32, u32), unit: &str, hot: bool) {
        let track = input::slider_track(rect);
        let ratio = if max > min {
            (value - min) as f32 / (max - min) as f32
        } else {
            0.0
        };
        let middle = rect.y + rect.h / 2.0;
        let bar = Rect::new(track.x, middle - 2.0, track.w, 4.0);
        self.fill_rounded(bar, 2.0, theme::with_alpha(theme::text(), 0x5C));
        self.fill_rounded(
            Rect::new(bar.x, bar.y, bar.w * ratio, bar.h),
            2.0,
            theme::accent(),
        );
        let center = Vector2::new(track.x + track.w * ratio, middle);
        let thumb = input::SLIDER_THUMB / 2.0;
        self.session
            .fill_ellipse(&Ellipse::circle(center, thumb), self.paint(theme::flyout()));
        self.session.draw_ellipse(
            &Ellipse::circle(center, thumb - 0.5),
            self.paint(theme::flyout_stroke()),
            1.0,
        );
        self.session.fill_ellipse(
            &Ellipse::circle(center, if hot { 6.0 } else { 5.0 }),
            self.paint(theme::accent()),
        );
        let label = TextSpec {
            text: format!("{value}{unit}"),
            size: theme::TEXT_SIZE,
            weight: 600,
            font: Font::Text,
            color: theme::text(),
            wrap: false,
            align: TextAlign::Start,
        };
        self.text(
            &label,
            Rect::new(
                rect.right() - input::SLIDER_VALUE_WIDTH + 8.0,
                rect.y,
                input::SLIDER_VALUE_WIDTH - 8.0,
                rect.h,
            ),
        );
    }

    fn dropdown_face(
        &self,
        rect: Rect,
        items: &[String],
        selected: Option<usize>,
        hover: bool,
        pressed: bool,
    ) {
        let fill = if pressed {
            theme::control_pressed()
        } else if hover {
            theme::control_hover()
        } else {
            theme::control()
        };
        self.fill_rounded(rect, theme::RADIUS_CONTROL, fill);
        if let Some(label) = selected.and_then(|i| items.get(i)) {
            let spec = item_spec(label);
            self.text(
                &spec,
                Rect::new(rect.x + 10.0, rect.y, rect.w - 40.0, rect.h),
            );
        }
        let chevron = glyph_spec(theme::glyph::CHEVRON_DOWN, 10.0, theme::text_secondary());
        self.text(
            &chevron,
            Rect::new(rect.right() - 26.0, rect.y, 16.0, rect.h),
        );
    }

    fn overlays<M: Clone>(&mut self, frame: &Frame<M>, ui: &UiState) {
        if let Some((rect, items, selected, _)) = frame.dropdown_popup(ui) {
            self.glow(
                rect,
                theme::RADIUS_FLYOUT,
                theme::with_alpha(ColorF::BLACK, 0xFF),
                10.0,
            );
            self.fill_rounded(rect, theme::RADIUS_FLYOUT, theme::flyout());
            self.stroke_rounded(
                rect.inset(Edges::all(0.5)),
                theme::RADIUS_FLYOUT,
                theme::flyout_stroke(),
                1.0,
            );
            self.push_clip(rect);
            for (i, item) in items.iter().enumerate() {
                let row = Rect::new(
                    rect.x + 4.0,
                    rect.y + 4.0 + i as f32 * ITEM_HEIGHT,
                    rect.w - 8.0,
                    ITEM_HEIGHT,
                );
                if ui.dropdown_hover == Some(i) {
                    self.fill_rounded(row, theme::RADIUS_CONTROL, theme::subtle_hover());
                }
                if selected == Some(i) {
                    let bar = Rect::new(row.x, row.y + 8.0, 3.0, row.h - 16.0);
                    self.fill_rounded(bar, 1.5, theme::accent());
                }
                self.text(
                    &item_spec(item),
                    Rect::new(row.x + 12.0, row.y, row.w - 20.0, row.h),
                );
            }
            self.pop_clip();
        }
        if let Some(menu) = &ui.edit_menu {
            self.edit_menu(menu);
        }
        if let Some(tip) = ui.tooltip.as_ref().filter(|tip| tip.shown) {
            let mut spec = item_spec(&tip.text);
            spec.size = theme::TEXT_SMALL;
            spec.wrap = true;
            let size = self.measure(&spec, 320.0);
            let rect = input::tooltip_rect(tip.at, size, ui.window);
            self.fill_rounded(rect, theme::RADIUS_CONTROL, theme::tooltip());
            self.stroke_rounded(
                rect.inset(Edges::all(0.5)),
                theme::RADIUS_CONTROL,
                theme::flyout_stroke(),
                1.0,
            );
            self.text(
                &spec,
                Rect::new(rect.x + 8.0, rect.y + 5.0, size.0 + 1.0, size.1),
            );
        }
    }
}

/// A text box's text: the body font on one line that never wraps or trims (the box scrolls it).
pub fn edit_spec(text: &str, color: ColorF) -> TextSpec {
    TextSpec {
        text: text.to_owned(),
        size: theme::TEXT_SIZE,
        weight: 400,
        font: Font::Text,
        color,
        wrap: false,
        align: TextAlign::Start,
    }
}

/// The caret's rectangle before byte `position` of `text` (a zero-width line): at the end, the
/// trailing edge of the last character, which DirectWrite places reliably.
pub fn caret_at(layout: &TextLayout, text: &str, position: usize) -> windows_text::Rect {
    let position = position.min(text.len());
    match text[..position].char_indices().next_back() {
        Some((last, _)) if position == text.len() => layout.caret_bounds(last, true),
        _ => layout.caret_bounds(position, false),
    }
}

/// Where a text box's line starts, centred in its frame, on a whole DIP.
fn line_top(rect: Rect, layout: &TextLayout) -> f32 {
    (rect.y + ((rect.h - layout.metrics().height) / 2.0).max(0.0)).round()
}

/// A glyph's text spec.
pub fn glyph_spec(glyph: &str, size: f32, color: ColorF) -> TextSpec {
    TextSpec {
        text: glyph.to_owned(),
        size,
        weight: 400,
        font: Font::Icons,
        color,
        wrap: false,
        align: TextAlign::Center,
    }
}

/// Validates `picture`'s dimensions and buffer length before passing its raw pointer to Direct2D,
/// returning its row pitch in bytes (`width * 4`).
fn valid_picture_pitch(picture: &Picture) -> Option<u32> {
    if picture.width == 0 || picture.height == 0 {
        return None;
    }
    let pitch = picture.width.checked_mul(4)?;
    let needed = (pitch as usize).checked_mul(picture.height as usize)?;
    (picture.pixels.len() >= needed).then_some(pitch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_pitch_validation_rejects_short_or_overflowing_buffers() {
        let valid = Picture {
            width: 2,
            height: 2,
            pixels: vec![0; 16],
        };
        assert_eq!(valid_picture_pitch(&valid), Some(8));
        assert_eq!(
            valid_picture_pitch(&Picture {
                width: 0,
                height: 2,
                pixels: vec![],
            }),
            None
        );
        assert_eq!(
            valid_picture_pitch(&Picture {
                width: 2,
                height: 2,
                pixels: vec![0; 15],
            }),
            None
        );
        assert_eq!(
            valid_picture_pitch(&Picture {
                width: u32::MAX,
                height: 1,
                pixels: vec![],
            }),
            None
        );
    }

    #[test]
    fn only_what_the_latest_frame_drew_is_kept() {
        let mut map: HashMap<String, ((), (), u64)> = HashMap::from([
            ("cover:a".to_owned(), ((), (), 7)),
            ("cover:b".to_owned(), ((), (), 6)),
            ("icon:c".to_owned(), ((), (), 7)),
        ]);
        assert!(retain_drawn(&mut map, 7));
        let mut kept: Vec<&String> = map.keys().collect();
        kept.sort();
        assert_eq!(kept, ["cover:a", "icon:c"]);
        // Nothing more to drop; then a frame that drew nothing frees everything.
        assert!(!retain_drawn(&mut map, 7));
        assert!(retain_drawn(&mut map, 8));
        assert!(map.is_empty());
    }

    #[test]
    fn a_cover_fills_its_tile_cut_around_its_centre() {
        // Already 2:3 (Steam's 600 × 900): all of it.
        assert_eq!(
            cover_source(600.0, 900.0, 200.0, 300.0),
            (0.0, 0.0, 600.0, 900.0)
        );
        // 3:4 (Epic's 1200 × 1600): a strip off each side, the full height.
        let (x, y, w, h) = cover_source(1200.0, 1600.0, 200.0, 300.0);
        assert!((x - 66.67).abs() < 0.01 && y == 0.0, "{x}, {y}");
        assert!((w - 1066.67).abs() < 0.01 && h == 1600.0, "{w}, {h}");
        // A landscape picture keeps its middle; a tall one loses its top and bottom.
        assert_eq!(
            cover_source(900.0, 600.0, 200.0, 300.0),
            (250.0, 0.0, 400.0, 600.0)
        );
        assert_eq!(
            cover_source(100.0, 300.0, 200.0, 300.0),
            (0.0, 75.0, 100.0, 150.0)
        );
        // Smaller than the tile (Ubisoft's 240 × 280): cut the same way, then enlarged.
        let (x, _, w, h) = cover_source(240.0, 280.0, 200.0, 300.0);
        assert!((w - 186.67).abs() < 0.01 && h == 280.0 && (x - 26.67).abs() < 0.01);
    }

    #[test]
    fn rounded_cover_maps_center_crop_and_clips_corners() {
        let device = GpuDevice::new_or_warp().unwrap();
        let target = device.create_render_target(100, 100).unwrap();
        let text = Text::new();
        // 100x50 landscape cover: left/right outer 25px strips are red (BGRA: 0,0,255,255),
        // center 50x50 square is green (BGRA: 0,255,0,255). Drawing into a square 60x60 rect
        // center-crops horizontally, so only green must appear inside the rounded rect.
        let mut pixels = vec![0u8; 100 * 50 * 4];
        for y in 0..50usize {
            for x in 0..100usize {
                let offset = (y * 100 + x) * 4;
                if (25..75).contains(&x) {
                    pixels[offset + 1] = 255; // G
                    pixels[offset + 3] = 255; // A
                } else {
                    pixels[offset + 2] = 255; // R
                    pixels[offset + 3] = 255; // A
                }
            }
        }
        let cover = Arc::new(Picture {
            width: 100,
            height: 50,
            pixels,
        });
        let mut bitmaps = HashMap::new();
        target
            .draw(|session| {
                session.clear(ColorF::BLACK);
                let brush = session.create_solid_brush(ColorF::WHITE)?;
                let mut painter = Painter {
                    session,
                    brush: &brush,
                    text: &text,
                    scale: 1.0,
                    alpha: 1.0,
                    bitmaps: &mut bitmaps,
                    frame: 1,
                    elapsed: 0.0,
                    now: Instant::now(),
                    animating: false,
                    play: false,
                    within_hover: false,
                    next_frame: None,
                    limited: 0,
                };
                painter.cover("crop-test", &cover, Rect::new(20.0, 20.0, 60.0, 60.0), 14.0);
                Ok(())
            })
            .unwrap();
        let out = target.read_pixels().unwrap();
        let px = |x: usize, y: usize| -> [u8; 4] {
            let i = (y * 100 + x) * 4;
            [out[i], out[i + 1], out[i + 2], out[i + 3]]
        };
        // Center of the cover must be bright green, with no red bleed from cropped edges.
        let center = px(50, 50);
        assert!(center[1] > 240 && center[2] < 15, "center={center:?}");
        // Near left inner edge (x=24, y=50) must still be green (center-crop matched exactly).
        let left_inner = px(24, 50);
        assert!(
            left_inner[1] > 240 && left_inner[2] < 15,
            "left_inner={left_inner:?}"
        );
        // Bounding-rect corner (x=20, y=20) lies outside the 14px rounded arc -> black background.
        let corner = px(20, 20);
        assert!(
            corner[0] < 15 && corner[1] < 15 && corner[2] < 15,
            "corner={corner:?}"
        );
        // Outside rect (x=5, y=5) -> black background.
        let outside = px(5, 5);
        assert!(
            outside[0] < 15 && outside[1] < 15 && outside[2] < 15,
            "outside={outside:?}"
        );
    }
}
