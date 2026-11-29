//! What the pointer and keyboard do to a laid-out frame, and the state only the UI keeps.
//!
//! `UiState` holds what a view cannot know: the element under the pointer, the one pressed, the
//! one with keyboard focus, each scroll view's offset, the open drop-down and the tooltip. All are
//! keyed by element ids (`layout.rs`), so they survive the view being rebuilt.
//!
//! A `Frame` is the last element tree with its layout. Events are hit-tested against it, topmost
//! first: an open drop-down's list, then the tree from its last layer down. A `modal` element (a
//! dialog's backdrop) stops the search, so nothing under a dialog reacts; an `opaque` one (a
//! menu's panel) stops it too, without being a layer of its own. Disabled elements and everything
//! inside them don't react either, but a disabled control still shows its tooltip, which can say
//! why it is disabled (`Frame::tooltip_at`).
//!
//! A modal element with an `on_click` is a light-dismiss backdrop (a menu's): a left-click sends
//! it, and a right-click sends the `on_context` of what is under it instead (a new menu, which
//! replaces the open one, as Windows' menus do), or the backdrop's `on_click` when nothing there
//! has one.
//!
//! Events return the `Message` the app should get, if any; the caller redraws when they report a
//! change.
//!
//! Keys: Tab cycles focus within the top modal layer; Enter and Space activate the focused element
//! unless a dialog or menu covers it; the arrows step a list's rows (`Role::ListItem`) or, while a
//! menu is open, its items (`Role::MenuItem`, going round). Elsewhere (the Library's tiles,
//! `Role::GridItem`; buttons; tabs; past a list's end) they move focus to the nearest element
//! that way (`spatial_next`) without picking it, for a keyboard or a gamepad (`shell::gamepad`);
//! with nothing focused, the first press focuses what the view named (`El::first_focus`: the game
//! page's Play), else a tile on screen, else a row, else anything. `Key::Menu` sends the focused
//! element's `on_context` at its lower-left corner; after the next layout, `follow_menu` gives the
//! menu's first item focus, and gives it back to that element once the menu has closed.
//!
//! **Text boxes** are drawn too. `UiState::edits` keeps each one's editing state (`TextEdit`: the
//! caret, the selection, undo) and how far its text is scrolled, kept in step with the view by
//! `sync_edits` after every layout. The shell feeds them keys, characters and clicks (it has the
//! text layouts that turn a point into an offset); the caret's blink phase, an IME composition
//! and the text box menu (`EditMenu`: Cut, Copy, Paste, Select all) live here as well.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use super::el::{El, Kind, Rect, Role};
use super::layout::{Placed, ScrollInfo};
use super::text_edit::TextEdit;
use super::theme;

/// The space between a text box's frame and its text, left and right.
pub const EDIT_PADDING: f32 = 8.0;

/// Where a text box's text goes: its frame without the padding at the sides.
pub fn edit_inner(rect: Rect) -> Rect {
    Rect::new(
        rect.x + EDIT_PADDING,
        rect.y,
        (rect.w - 2.0 * EDIT_PADDING).max(0.0),
        rect.h,
    )
}

/// A text box's state beyond what its element says.
#[derive(Clone, Debug)]
pub struct EditState {
    pub edit: TextEdit,
    /// How far its text is scrolled to the left, in DIPs, so the caret shows.
    pub scroll: f32,
}

/// An IME composition being typed into the focused text box: drawn at the caret until the IME
/// gives its result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Composition {
    pub id: u64,
    pub text: String,
    /// The IME's cursor in `text`, a byte offset.
    pub cursor: usize,
}

/// The text box menu's commands, in its order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditCommand {
    Cut,
    Copy,
    Paste,
    SelectAll,
}

impl EditCommand {
    pub const ALL: [EditCommand; 4] = [
        EditCommand::Cut,
        EditCommand::Copy,
        EditCommand::Paste,
        EditCommand::SelectAll,
    ];

    pub fn label(self) -> &'static str {
        match self {
            EditCommand::Cut => "Cut",
            EditCommand::Copy => "Copy",
            EditCommand::Paste => "Paste",
            EditCommand::SelectAll => "Select all",
        }
    }

    pub fn shortcut(self) -> &'static str {
        match self {
            EditCommand::Cut => "Ctrl+X",
            EditCommand::Copy => "Ctrl+C",
            EditCommand::Paste => "Ctrl+V",
            EditCommand::SelectAll => "Ctrl+A",
        }
    }
}

/// The text box menu's width, and its rows' height.
pub const EDIT_MENU_WIDTH: f32 = 200.0;
const EDIT_MENU_ROW: f32 = 32.0;
const EDIT_MENU_PADDING: f32 = 4.0;

/// The open text box menu: whose, where, which commands can act now, and the row under the
/// pointer or picked with the arrows.
#[derive(Clone, Debug, PartialEq)]
pub struct EditMenu {
    pub id: u64,
    pub rect: Rect,
    pub enabled: [bool; 4],
    pub hover: Option<usize>,
}

impl EditMenu {
    /// The menu of text box `id` at a point: there, else flipped left or up to stay inside the
    /// window, as the game menu is placed.
    pub fn new(id: u64, at: (f32, f32), enabled: [bool; 4], window: Rect) -> Self {
        let size = (
            EDIT_MENU_WIDTH,
            EDIT_MENU_ROW * EditCommand::ALL.len() as f32 + 2.0 * EDIT_MENU_PADDING,
        );
        let place = |at: f32, size: f32, start: f32, end: f32| {
            if at + size <= end - 8.0 {
                at
            } else if at - size >= start + 8.0 {
                at - size
            } else {
                (end - 8.0 - size).max(start)
            }
        };
        let rect = Rect::new(
            place(at.0, size.0, window.x, window.right()),
            place(at.1, size.1, window.y, window.bottom()),
            size.0,
            size.1,
        );
        Self {
            id,
            rect,
            enabled,
            hover: None,
        }
    }

    /// Row `index`'s rectangle.
    pub fn row(&self, index: usize) -> Rect {
        Rect::new(
            self.rect.x + EDIT_MENU_PADDING,
            self.rect.y + EDIT_MENU_PADDING + index as f32 * EDIT_MENU_ROW,
            self.rect.w - 2.0 * EDIT_MENU_PADDING,
            EDIT_MENU_ROW,
        )
    }

    /// The row under a point.
    pub fn item_at(&self, x: f32, y: f32) -> Option<usize> {
        (0..EditCommand::ALL.len()).find(|index| self.row(*index).contains(x, y))
    }

    /// The command of row `index`, when it can act.
    pub fn command(&self, index: usize) -> Option<EditCommand> {
        EditCommand::ALL
            .get(index)
            .copied()
            .filter(|_| self.enabled.get(index).copied().unwrap_or(false))
    }

    /// The next row that can act, down (or up) from the one picked, going round.
    pub fn step(&mut self, down: bool) {
        let count = EditCommand::ALL.len();
        let mut at = self.hover.unwrap_or(if down { count - 1 } else { 0 });
        for _ in 0..count {
            at = if down {
                (at + 1) % count
            } else {
                (at + count - 1) % count
            };
            if self.enabled[at] {
                self.hover = Some(at);
                return;
            }
        }
    }
}

/// A drop-down list's item height.
pub const ITEM_HEIGHT: f32 = 30.0;
/// The scrollbar's thickness while the pointer is near, and its thin form otherwise.
pub const SCROLLBAR_WIDTH: f32 = 8.0;
pub const SCROLLBAR_THIN: f32 = 3.0;
const MIN_THUMB: f32 = 24.0;
/// How far one wheel notch scrolls.
const WHEEL_STEP: f32 = 48.0;

/// The pointer's button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
}

/// A key the kit handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Tab {
        shift: bool,
    },
    Enter,
    Space,
    Escape,
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    /// The Menu key or Shift+F10 (`WM_CONTEXTMENU` from the keyboard): the focused element's
    /// right-click menu.
    Menu,
}

/// What a key did.
#[derive(Debug, PartialEq)]
pub enum KeyResult<M> {
    /// Nothing for the kit to do: Escape with nothing open goes to the app.
    Unhandled,
    /// The view changed (focus moved, a list opened or closed).
    Changed,
    Message(M),
}

/// A scrollbar thumb being dragged.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ThumbDrag {
    scroll: u64,
    start_pointer: f32,
    start_offset: f32,
    /// Content moved per DIP the thumb moves.
    ratio: f32,
}

/// A tooltip waiting for its delay, or shown.
#[derive(Clone, Debug, PartialEq)]
pub struct Tooltip {
    pub id: u64,
    pub text: String,
    pub at: (f32, f32),
    pub shown: bool,
}

#[derive(Default)]
pub struct UiState {
    pub hover: Option<u64>,
    pub pressed: Option<u64>,
    pub focus: Option<u64>,
    /// The focus ring shows only after the keyboard moved focus, as in WinUI.
    pub focus_visible: bool,
    /// Scroll offsets by scroll view id (clamped at layout).
    pub scroll: HashMap<u64, f32>,
    /// The scroll view whose bar is under the pointer (drawn wide).
    pub scrollbar_hover: Option<u64>,
    drag: Option<ThumbDrag>,
    /// The open drop-down, and the item under the pointer or picked with the arrows.
    pub open_dropdown: Option<u64>,
    pub dropdown_hover: Option<usize>,
    pub tooltip: Option<Tooltip>,
    pub pointer: (f32, f32),
    /// The window's size in DIPs, for placing drop-down lists and tooltips.
    pub window: Rect,
    /// The element being dragged (a resize grip) while its button is down.
    held: Option<u64>,
    /// The slider being dragged and the value it shows; the app gets it on release.
    pub sliding: Option<(u64, u32)>,
    /// The 2D interactive pad (`Kind::Pad`) being dragged and its last normalized `(x, y)`.
    pad: Option<(u64, (f32, f32))>,
    /// When the pointer came onto `hover`, and the element it last left with when: hover fills
    /// fade in and out over `HOVER_FADE`.
    hover_since: Option<Instant>,
    unhover: Option<(u64, Instant)>,
    /// The element whose menu the keyboard opened: the menu's first item takes focus once it
    /// shows, and focus comes back here when it closes.
    menu_owner: Option<u64>,
    menu_shown: bool,
    /// Each text box's editing state and scroll, by element id (`sync_edits`).
    pub edits: HashMap<u64, EditState>,
    /// An IME composition in the focused text box.
    pub composition: Option<Composition>,
    /// The caret's blink phase: drawn or not.
    pub caret_on: bool,
    /// The open text box menu.
    pub edit_menu: Option<EditMenu>,
    /// The text box the held left button selects in (a drag after a press in it).
    pub selecting: Option<u64>,
}

impl UiState {
    /// Clears any in-progress pointer capture state when another window steals capture
    /// (`WM_CAPTURECHANGED`). Returns `true` if any active state was cleared.
    pub fn cancel_capture(&mut self) -> bool {
        self.pressed.take().is_some()
            | self.drag.take().is_some()
            | self.held.take().is_some()
            | self.sliding.take().is_some()
            | self.pad.take().is_some()
            | self.selecting.take().is_some()
    }
}

/// How long a hover fill takes to fade in or out, in seconds.
pub const HOVER_FADE: f32 = 0.12;

/// An element and its place.
pub struct Hit<'a, M> {
    pub el: &'a El<M>,
    pub placed: &'a Placed,
}

enum Found<'a, M> {
    Hit(Hit<'a, M>),
    Blocked,
    Miss,
}

/// The keys of watched elements (`El::watch`) on the screen or within one window height of it,
/// above or below: what the app keeps ready (`App::near_screen`). Scroll views lay out all their
/// content, so an element scrolled out of view has its rectangle too.
pub fn near_keys<M>(frame: &Frame<M>, window: Rect) -> HashSet<String> {
    fn walk<M>(el: &El<M>, placed: &Placed, reach: &Rect, out: &mut HashSet<String>) {
        let rect = &placed.rect;
        let overlaps = rect.x < reach.right()
            && rect.right() > reach.x
            && rect.y < reach.bottom()
            && rect.bottom() > reach.y;
        if el.watch
            && overlaps
            && let Some(key) = &el.key
        {
            out.insert(key.clone());
        }
        for (child, child_placed) in el.children.iter().zip(&placed.children) {
            walk(child, child_placed, reach, out);
        }
    }
    let reach = Rect::new(window.x, window.y - window.h, window.w, window.h * 3.0);
    let mut out = HashSet::new();
    walk(&frame.root, &frame.placed, &reach, &mut out);
    out
}

/// The last view and its layout.
pub struct Frame<M> {
    pub root: El<M>,
    pub placed: Placed,
}

impl<M: Clone> Frame<M> {
    /// The interactive element under a point, unless a modal layer is in the way.
    pub fn hit(&self, x: f32, y: f32) -> Option<Hit<'_, M>> {
        match hit(&self.root, &self.placed, x, y, None) {
            Found::Hit(hit) => Some(hit),
            Found::Blocked | Found::Miss => None,
        }
    }

    /// The control under a point whose tooltip shows there: enabled or not (a disabled button's
    /// tooltip says why it is), unless a dialog or a menu covers it.
    pub fn tooltip_at(&self, x: f32, y: f32) -> Option<Hit<'_, M>> {
        match tooltip_hit(&self.root, &self.placed, x, y) {
            Found::Hit(hit) => Some(hit),
            Found::Blocked | Found::Miss => None,
        }
    }

    /// The interactive element under a point once the element `skip` (a menu's backdrop) is
    /// taken away: what a right-click outside a menu reaches.
    fn hit_beneath(&self, skip: u64, x: f32, y: f32) -> Option<Hit<'_, M>> {
        match hit(&self.root, &self.placed, x, y, Some(skip)) {
            Found::Hit(hit) => Some(hit),
            Found::Blocked | Found::Miss => None,
        }
    }

    pub fn find(&self, id: u64) -> Option<Hit<'_, M>> {
        find(&self.root, &self.placed, id)
    }

    /// The innermost scroll view under a point.
    fn scroll_at(&self, x: f32, y: f32) -> Option<(u64, ScrollInfo)> {
        fn walk(placed: &Placed, x: f32, y: f32) -> Option<(u64, ScrollInfo)> {
            if !placed.clip.contains(x, y) {
                return None;
            }
            placed
                .children
                .iter()
                .rev()
                .find_map(|child| walk(child, x, y))
                .or_else(|| placed.scroll.map(|info| (placed.id, info)))
        }
        walk(&self.placed, x, y)
    }

    /// Every element taking keyboard focus, in reading order, those scrolled out of view too (the
    /// key that reaches one scrolls it into view).
    pub fn focusables(&self) -> Vec<u64> {
        fn walk<M>(el: &El<M>, placed: &Placed, out: &mut Vec<u64>) {
            if !el.enabled {
                return;
            }
            if (el.on_click.is_some() && !el.modal)
                || matches!(
                    el.kind,
                    Kind::DropDown { .. }
                        | Kind::Edit { .. }
                        | Kind::Slider { .. }
                        | Kind::Pad { .. }
                )
            {
                out.push(placed.id);
            }
            for (child, child_placed) in el.children.iter().zip(&placed.children) {
                walk(child, child_placed, out);
            }
        }
        // Only the top modal layer and what's above it can take focus.
        let mut out = Vec::new();
        let (root, placed) = self.top_modal();
        walk(root, placed, &mut out);
        out
    }

    /// The layer holding the topmost modal element (a dialog's backdrop and its card), if any.
    pub fn modal_layer(&self) -> Option<(&El<M>, &Placed)> {
        let (el, placed) = self.top_modal();
        (!std::ptr::eq(el, &self.root)).then_some((el, placed))
    }

    /// The menu items of the top modal layer (an open menu), in order.
    pub fn menu_items(&self) -> Vec<u64> {
        self.focusables()
            .into_iter()
            .filter(|id| {
                self.find(*id)
                    .is_some_and(|hit| hit.el.role == Role::MenuItem)
            })
            .collect()
    }

    /// The layer holding the topmost modal element (a dialog's backdrop and its card), else the
    /// root.
    fn top_modal(&self) -> (&El<M>, &Placed) {
        fn walk<'a, M>(el: &'a El<M>, placed: &'a Placed) -> Option<(&'a El<M>, &'a Placed)> {
            for (child, child_placed) in el.children.iter().zip(&placed.children).rev() {
                if child.modal {
                    return Some((el, placed));
                }
                if let Some(found) = walk(child, child_placed) {
                    return Some(found);
                }
            }
            None
        }
        walk(&self.root, &self.placed).unwrap_or((&self.root, &self.placed))
    }

    /// The open drop-down's list: its rectangle and items.
    pub fn dropdown_popup(&self, ui: &UiState) -> Option<(Rect, &[String], Option<usize>, u64)> {
        let id = ui.open_dropdown?;
        let hit = self.find(id)?;
        let Kind::DropDown {
            items, selected, ..
        } = &hit.el.kind
        else {
            return None;
        };
        Some((
            popup_rect(hit.placed.rect, items.len(), ui.window),
            items,
            *selected,
            id,
        ))
    }
}

/// Where a drop-down's list opens: under it when there is room, else above, inside the window.
pub fn popup_rect(anchor: Rect, items: usize, window: Rect) -> Rect {
    let height = (items as f32 * ITEM_HEIGHT + 8.0)
        .min(window.h - 16.0)
        .max(ITEM_HEIGHT);
    let below = anchor.bottom() + 2.0;
    let y = if below + height <= window.bottom() - 8.0 {
        below
    } else {
        (anchor.y - 2.0 - height).max(window.y + 8.0)
    };
    let width = anchor.w.max(120.0);
    let x = anchor
        .x
        .min(window.right() - width - 8.0)
        .max(window.x + 8.0);
    Rect::new(x, y, width, height)
}

/// A scroll view's thumb, `wide` while the pointer is over its bar.
pub fn thumb_rect(info: &ScrollInfo, wide: bool) -> Option<Rect> {
    let max = info.max_offset();
    if max <= 0.0 {
        return None;
    }
    let view = info.viewport;
    let width = if wide {
        SCROLLBAR_WIDTH
    } else {
        SCROLLBAR_THIN
    };
    let height = (view.h * view.h / info.content).clamp(MIN_THUMB.min(view.h), view.h);
    let y = view.y + (view.h - height) * (info.offset / max);
    Some(Rect::new(view.right() - width - 2.0, y, width, height))
}

/// The strip where a scroll view's bar reacts to the pointer.
fn bar_strip(info: &ScrollInfo) -> Rect {
    let view = info.viewport;
    Rect::new(
        view.right() - SCROLLBAR_WIDTH - 4.0,
        view.y,
        SCROLLBAR_WIDTH + 4.0,
        view.h,
    )
}

/// The innermost interactive element under a point, topmost first; `skip` (a menu's backdrop) is
/// passed over as if it weren't there.
fn hit<'a, M>(
    el: &'a El<M>,
    placed: &'a Placed,
    x: f32,
    y: f32,
    skip: Option<u64>,
) -> Found<'a, M> {
    if !placed.clip.contains(x, y) || skip == Some(placed.id) {
        return Found::Miss;
    }
    if el.enabled {
        for (child, child_placed) in el.children.iter().zip(&placed.children).rev() {
            match hit(child, child_placed, x, y, skip) {
                Found::Miss => {}
                found => return found,
            }
        }
        if el.is_interactive() {
            return Found::Hit(Hit { el, placed });
        }
    }
    if el.modal || el.opaque {
        Found::Blocked
    } else {
        Found::Miss
    }
}

/// `hit` for tooltips: the innermost control with a tooltip, disabled ones and those in disabled
/// containers too; layers above still block it.
fn tooltip_hit<'a, M>(el: &'a El<M>, placed: &'a Placed, x: f32, y: f32) -> Found<'a, M> {
    if !placed.clip.contains(x, y) {
        return Found::Miss;
    }
    for (child, child_placed) in el.children.iter().zip(&placed.children).rev() {
        match tooltip_hit(child, child_placed, x, y) {
            Found::Miss => {}
            found => return found,
        }
    }
    if el.is_interactive() && el.tooltip.is_some() {
        Found::Hit(Hit { el, placed })
    } else if el.modal || el.opaque || el.is_interactive() {
        // A control without a tooltip hides those beneath it, as it takes the pointer.
        Found::Blocked
    } else {
        Found::Miss
    }
}

fn find<'a, M>(el: &'a El<M>, placed: &'a Placed, id: u64) -> Option<Hit<'a, M>> {
    if placed.id == id {
        return Some(Hit { el, placed });
    }
    el.children
        .iter()
        .zip(&placed.children)
        .find_map(|(child, child_placed)| find(child, child_placed, id))
}

/// The scroll views around an element, innermost first.
fn scrolls_around(placed: &Placed, id: u64) -> Option<Vec<(u64, ScrollInfo)>> {
    if placed.id == id {
        return Some(Vec::new());
    }
    for child in &placed.children {
        if let Some(mut around) = scrolls_around(child, id) {
            if let Some(info) = placed.scroll {
                around.push((placed.id, info));
            }
            return Some(around);
        }
    }
    None
}

impl UiState {
    /// How far `id`'s hover fill has faded in, from 0 to 1, at `now`.
    pub fn hover_amount(&self, id: u64, now: Instant) -> f32 {
        let fade = |since: Instant| (now.duration_since(since).as_secs_f32() / HOVER_FADE).min(1.0);
        if self.hover == Some(id) {
            self.hover_since.map_or(1.0, fade)
        } else {
            match self.unhover {
                Some((left, at)) if left == id => 1.0 - fade(at),
                _ => 0.0,
            }
        }
    }

    /// The pointer moved onto another element (or none): the fades start.
    fn set_hover(&mut self, hover: Option<u64>) {
        let now = Instant::now();
        if let Some(old) = self.hover {
            self.unhover = Some((old, now));
        }
        self.hover = hover;
        self.hover_since = Some(now);
    }

    /// The left-right arrows show: over a resize grip, or while one is dragged.
    pub fn resize_cursor<M: Clone>(&self, frame: &Frame<M>) -> bool {
        self.held.is_some()
            || self
                .hover
                .and_then(|id| frame.find(id))
                .is_some_and(|hit| hit.el.on_drag.is_some())
    }

    /// The pointer moved. Returns whether anything shown changed, and what a dragged element
    /// sends.
    pub fn pointer_move<M: Clone>(
        &mut self,
        frame: &Frame<M>,
        x: f32,
        y: f32,
    ) -> (bool, Option<M>) {
        self.pointer = (x, y);
        if let Some(id) = self.held {
            let message = frame
                .find(id)
                .and_then(|hit| hit.el.on_drag.as_ref().map(|drag| drag((x, y))));
            return (true, message);
        }
        if let Some((id, prev)) = self.pad {
            let update = frame.find(id).and_then(|hit| match &hit.el.kind {
                Kind::Pad { on_input, .. } => {
                    let pos = pad_pos(hit.placed.rect, x, y);
                    let moved = (pos.0 - prev.0).abs() > 1e-4 || (pos.1 - prev.1).abs() > 1e-4;
                    let message = moved.then(|| on_input.as_ref().map(|f| f(pos))).flatten();
                    Some((pos, moved, message))
                }
                _ => None,
            });
            let (pos, moved, message) = update.unwrap_or((prev, false, None));
            self.pad = Some((id, pos));
            return (moved, message);
        }
        if let Some((id, shown)) = self.sliding {
            let update = frame.find(id).and_then(|hit| match &hit.el.kind {
                Kind::Slider {
                    min, max, on_input, ..
                } => {
                    let value = slider_value_at(hit.placed.rect, x, *min, *max);
                    let message = (value != shown)
                        .then(|| on_input.as_ref().map(|f| f(value)))
                        .flatten();
                    Some((value, message))
                }
                _ => None,
            });
            let (value, message) = update.unwrap_or((shown, None));
            self.sliding = Some((id, value));
            return (value != shown, message);
        }
        if let Some(drag) = self.drag {
            let offset = drag.start_offset + (y - drag.start_pointer) * drag.ratio;
            self.scroll.insert(drag.scroll, offset.max(0.0));
            return (true, None);
        }
        let mut changed = false;
        if self.open_dropdown.is_some() {
            let item = frame.dropdown_popup(self).and_then(|(rect, items, _, _)| {
                rect.contains(x, y).then(|| {
                    (((y - rect.y - 4.0) / ITEM_HEIGHT).floor().max(0.0) as usize)
                        .min(items.len().saturating_sub(1))
                })
            });
            if item != self.dropdown_hover {
                self.dropdown_hover = item;
                changed = true;
            }
        }
        let bar = frame
            .scroll_at(x, y)
            .filter(|(_, info)| info.max_offset() > 0.0 && bar_strip(info).contains(x, y))
            .map(|(id, _)| id);
        if bar != self.scrollbar_hover {
            self.scrollbar_hover = bar;
            changed = true;
        }
        let hover = if bar.is_some() {
            None
        } else {
            frame.hit(x, y).map(|hit| hit.placed.id)
        };
        if hover != self.hover {
            self.set_hover(hover);
            changed = true;
        }
        // A new control under the pointer (a disabled one too): its tooltip waits for the delay
        // again.
        let tip = if bar.is_some() {
            None
        } else {
            frame.tooltip_at(x, y)
        };
        if tip.as_ref().map(|hit| hit.placed.id) != self.tooltip.as_ref().map(|tip| tip.id) {
            let shown = self.tooltip.as_ref().is_some_and(|tip| tip.shown);
            self.tooltip = tip.and_then(|hit| {
                hit.el.tooltip.clone().map(|text| Tooltip {
                    id: hit.placed.id,
                    text,
                    at: (x, y),
                    shown: false,
                })
            });
            changed |= shown;
        }
        (changed, None)
    }

    /// A scrollbar thumb is being dragged.
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// The pointer left the window.
    pub fn pointer_leave(&mut self) -> bool {
        let changed =
            self.hover.is_some() || self.scrollbar_hover.is_some() || self.tooltip.is_some();
        if self.hover.is_some() {
            self.set_hover(None);
        }
        self.scrollbar_hover = None;
        self.tooltip = None;
        changed
    }

    /// The tooltip's delay ran out. Returns whether one appeared. It is the control's under the
    /// pointer (`pointer_move` keeps it so), which needn't be `hover`: a disabled one never is.
    pub fn show_tooltip(&mut self) -> bool {
        match &mut self.tooltip {
            Some(tip) if !tip.shown && self.pressed.is_none() => {
                tip.shown = true;
                true
            }
            _ => false,
        }
    }

    /// A button went down. Returns whether anything shown changed and an optional live message
    /// (for sliders with `on_input`).
    pub fn pointer_down<M: Clone>(
        &mut self,
        frame: &Frame<M>,
        x: f32,
        y: f32,
        button: Button,
    ) -> (bool, Option<M>) {
        self.pointer = (x, y);
        let had_tooltip = self.tooltip.take().is_some_and(|tip| tip.shown) || self.focus_visible;
        self.focus_visible = false;
        if self.open_dropdown.is_some() {
            // Inside the list, the release picks; outside, the list closes and the press is spent.
            if frame
                .dropdown_popup(self)
                .is_some_and(|(rect, ..)| rect.contains(x, y))
            {
                return (had_tooltip, None);
            }
            self.open_dropdown = None;
            self.dropdown_hover = None;
            return (true, None);
        }
        if button == Button::Left
            && let Some((id, info)) = frame.scroll_at(x, y)
            && info.max_offset() > 0.0
            && bar_strip(&info).contains(x, y)
        {
            if let Some(thumb) = thumb_rect(&info, true) {
                let track = info.viewport.h - thumb.h;
                let ratio = if track > 0.0 {
                    info.max_offset() / track
                } else {
                    0.0
                };
                let start_offset = if thumb.contains(thumb.x + 1.0, y) {
                    info.offset
                } else {
                    // A press on the track jumps there.
                    ((y - info.viewport.y - thumb.h / 2.0) * ratio).clamp(0.0, info.max_offset())
                };
                self.scroll.insert(id, start_offset);
                self.drag = Some(ThumbDrag {
                    scroll: id,
                    start_pointer: y,
                    start_offset,
                    ratio,
                });
            }
            return (true, None);
        }
        let hit = frame.hit(x, y);
        let target = hit.as_ref().map(|hit| hit.placed.id);
        if button == Button::Left
            && let Some(hit) = &hit
            && hit.el.on_drag.is_some()
        {
            self.held = target;
        }
        // A press on a slider or 2D pad moves it there, and dragging moves it on.
        let mut live = None;
        if button == Button::Left
            && let Some(hit) = &hit
        {
            match &hit.el.kind {
                Kind::Slider {
                    min, max, on_input, ..
                } => {
                    let value = slider_value_at(hit.placed.rect, x, *min, *max);
                    self.sliding = Some((hit.placed.id, value));
                    live = on_input.as_ref().map(|f| f(value));
                }
                Kind::Pad { on_input, .. } => {
                    let pos = pad_pos(hit.placed.rect, x, y);
                    self.pad = Some((hit.placed.id, pos));
                    live = on_input.as_ref().map(|f| f(pos));
                }
                _ => {}
            }
        }
        let changed = self.pressed != target || had_tooltip || live.is_some();
        self.pressed = target;
        if button == Button::Left && target.is_some() {
            self.focus = target;
        }
        (changed, live)
    }

    /// A button came up: a click or a right-click when it is over the element it went down on.
    pub fn pointer_up<M: Clone>(
        &mut self,
        frame: &Frame<M>,
        x: f32,
        y: f32,
        button: Button,
    ) -> (bool, Option<M>) {
        if self.drag.take().is_some() {
            return (true, None);
        }
        if self.held.take().is_some() {
            self.pressed = None;
            return (true, None);
        }
        if let Some((id, pos)) = self.pad.take() {
            self.pressed = None;
            let message = frame.find(id).and_then(|hit| match &hit.el.kind {
                Kind::Pad { on_change, .. } => Some(on_change(pos)),
                _ => None,
            });
            return (true, message);
        }
        if let Some((id, value)) = self.sliding.take() {
            self.pressed = None;
            let message = frame.find(id).and_then(|hit| match &hit.el.kind {
                Kind::Slider { on_change, .. } => Some(on_change(value)),
                _ => None,
            });
            return (true, message);
        }
        if let Some((rect, items, _, id)) = frame.dropdown_popup(self) {
            if rect.contains(x, y) && button == Button::Left {
                let index = (((y - rect.y - 4.0) / ITEM_HEIGHT).floor().max(0.0) as usize)
                    .min(items.len().saturating_sub(1));
                self.open_dropdown = None;
                self.dropdown_hover = None;
                let message = frame.find(id).and_then(|hit| match &hit.el.kind {
                    Kind::DropDown { on_select, .. } => Some(on_select(index)),
                    _ => None,
                });
                return (true, message);
            }
            return (false, None);
        }
        let pressed = self.pressed.take();
        let Some(hit) = frame.hit(x, y) else {
            return (pressed.is_some(), None);
        };
        if pressed != Some(hit.placed.id) {
            return (pressed.is_some(), None);
        }
        match button {
            // On a menu's light-dismiss backdrop, as with Windows' menus: the menu of what is
            // under it, which replaces this one; with none there, the menu closes.
            Button::Right if hit.el.modal && hit.el.on_click.is_some() => {
                let beneath = frame
                    .hit_beneath(hit.placed.id, x, y)
                    .and_then(|under| under.el.on_context.as_ref().map(|handler| handler((x, y))));
                (
                    true,
                    beneath.or_else(|| hit.el.on_click.as_deref().cloned()),
                )
            }
            Button::Right => (
                true,
                hit.el.on_context.as_ref().map(|handler| handler((x, y))),
            ),
            Button::Left => (true, self.activate(hit.el, hit.placed.id)),
        }
    }

    /// Clicking or pressing Enter on an element.
    fn activate<M: Clone>(&mut self, el: &El<M>, id: u64) -> Option<M> {
        if let Kind::DropDown { selected, .. } = &el.kind {
            self.open_dropdown = Some(id);
            self.dropdown_hover = *selected;
            return None;
        }
        el.on_click.as_deref().cloned()
    }

    /// The wheel turned (`notches` up is positive). Returns whether a view scrolled.
    pub fn wheel<M: Clone>(&mut self, frame: &Frame<M>, x: f32, y: f32, notches: f32) -> bool {
        if self.open_dropdown.is_some() {
            return false;
        }
        let Some((id, info)) = frame.scroll_at(x, y) else {
            return false;
        };
        let offset = (info.offset - notches * WHEEL_STEP).clamp(0.0, info.max_offset());
        if (offset - info.offset).abs() < f32::EPSILON {
            return false;
        }
        self.scroll.insert(id, offset);
        self.tooltip = None;
        true
    }

    /// A key went down.
    pub fn key<M: Clone>(&mut self, frame: &Frame<M>, key: Key) -> KeyResult<M> {
        if let Some((_, items, selected, id)) = frame.dropdown_popup(self) {
            let count = items.len();
            let current = self.dropdown_hover.or(selected);
            match key {
                Key::Escape | Key::Tab { .. } => {
                    self.open_dropdown = None;
                    self.dropdown_hover = None;
                    return KeyResult::Changed;
                }
                Key::Up | Key::Down | Key::Home | Key::End if count > 0 => {
                    self.dropdown_hover = Some(match key {
                        Key::Up => current.map_or(count - 1, |i| i.saturating_sub(1)),
                        Key::Down => current.map_or(0, |i| (i + 1).min(count - 1)),
                        Key::Home => 0,
                        _ => count - 1,
                    });
                    return KeyResult::Changed;
                }
                Key::Enter | Key::Space => {
                    self.open_dropdown = None;
                    let pick = self.dropdown_hover.take();
                    return match (pick, frame.find(id)) {
                        (Some(index), Some(hit)) => match &hit.el.kind {
                            Kind::DropDown { on_select, .. } => {
                                KeyResult::Message(on_select(index))
                            }
                            _ => KeyResult::Changed,
                        },
                        _ => KeyResult::Changed,
                    };
                }
                _ => return KeyResult::Unhandled,
            }
        }
        // A focused slider takes the arrows, Page Up/Down, Home and End.
        if let Some(hit) = self.focus.and_then(|id| frame.find(id))
            && hit.el.enabled
        {
            match &hit.el.kind {
                Kind::Slider {
                    value,
                    min,
                    max,
                    on_change,
                    ..
                } => {
                    if let Some(next) = slider_step(*value, *min, *max, key) {
                        return if next == *value {
                            KeyResult::Changed
                        } else {
                            KeyResult::Message(on_change(next))
                        };
                    }
                }
                Kind::Pad {
                    value,
                    horizontal_only,
                    on_change,
                    ..
                } => {
                    if let Some(next) = pad_step(*value, *horizontal_only, key) {
                        let same =
                            (next.0 - value.0).abs() <= 1e-4 && (next.1 - value.1).abs() <= 1e-4;
                        return if same {
                            KeyResult::Changed
                        } else {
                            KeyResult::Message(on_change(next))
                        };
                    }
                }
                _ => {}
            }
        }
        match key {
            Key::Tab { shift } => {
                let order = frame.focusables();
                if order.is_empty() {
                    return KeyResult::Unhandled;
                }
                let at = self
                    .focus
                    .and_then(|id| order.iter().position(|f| *f == id));
                let next = match (at, shift) {
                    (None, false) => 0,
                    (None, true) => order.len() - 1,
                    (Some(i), false) => (i + 1) % order.len(),
                    (Some(i), true) => (i + order.len() - 1) % order.len(),
                };
                self.focus = Some(order[next]);
                self.focus_visible = true;
                self.scroll_into_view(frame, order[next]);
                KeyResult::Changed
            }
            Key::Enter | Key::Space => {
                // What a dialog or a menu covers doesn't react, even with focus.
                let Some(hit) = self.reachable_focus(frame) else {
                    return KeyResult::Unhandled;
                };
                match self.activate(hit.el, hit.placed.id) {
                    Some(message) => KeyResult::Message(message),
                    None if self.open_dropdown.is_some() => KeyResult::Changed,
                    None => KeyResult::Unhandled,
                }
            }
            Key::Menu => {
                let Some(hit) = self.reachable_focus(frame) else {
                    return KeyResult::Unhandled;
                };
                let Some(handler) = &hit.el.on_context else {
                    return KeyResult::Unhandled;
                };
                // The menu opens at the element's lower-left corner.
                let rect = hit.placed.rect;
                self.menu_owner = Some(hit.placed.id);
                self.menu_shown = false;
                KeyResult::Message(handler((rect.x, rect.bottom())))
            }
            // In an open menu, the arrows move among its items; in a list, they pick the next or
            // previous row.
            Key::Up | Key::Down | Key::Home | Key::End => match self.step_menu(frame, key) {
                Some(result) => result,
                // Past a list's end, or from what isn't a list's row: to the nearest that way.
                None => match self.step_list(frame, key) {
                    KeyResult::Unhandled if matches!(key, Key::Up | Key::Down) => {
                        self.step_spatial(frame, key)
                    }
                    result => result,
                },
            },
            Key::Left | Key::Right => self.step_spatial(frame, key),
            Key::PageUp | Key::PageDown | Key::Escape => KeyResult::Unhandled,
        }
    }

    /// The focused element, when it is enabled and not under a dialog or a menu.
    fn reachable_focus<'a, M: Clone>(&self, frame: &'a Frame<M>) -> Option<Hit<'a, M>> {
        let id = self.focus?;
        if !frame.focusables().contains(&id) {
            return None;
        }
        frame.find(id).filter(|hit| hit.el.enabled)
    }

    /// Moves focus among an open menu's items, round from the last to the first; from outside
    /// them, ↓ goes to the first and ↑ to the last. `None` when no menu is open.
    fn step_menu<M: Clone>(&mut self, frame: &Frame<M>, key: Key) -> Option<KeyResult<M>> {
        let items = frame.menu_items();
        let count = items.len();
        if count == 0 {
            return None;
        }
        let at = self
            .focus
            .and_then(|id| items.iter().position(|item| *item == id));
        let next = match (key, at) {
            (Key::Down, Some(i)) => (i + 1) % count,
            (Key::Up, Some(i)) => (i + count - 1) % count,
            (Key::Up | Key::End, _) => count - 1,
            _ => 0,
        };
        self.focus = Some(items[next]);
        self.focus_visible = true;
        self.scroll_into_view(frame, items[next]);
        Some(KeyResult::Changed)
    }

    /// After a layout: a menu the keyboard opened gives its first item focus, and once it has
    /// closed, focus goes back to the element that opened it.
    pub fn follow_menu<M: Clone>(&mut self, frame: &Frame<M>) {
        let Some(owner) = self.menu_owner else {
            return;
        };
        let items = frame.menu_items();
        if let Some(first) = items.first() {
            if !self.menu_shown {
                self.menu_shown = true;
                self.focus = Some(*first);
                self.focus_visible = true;
            }
            return;
        }
        if self.menu_shown && frame.focusables().contains(&owner) {
            self.focus = Some(owner);
            self.focus_visible = true;
        }
        self.menu_owner = None;
        self.menu_shown = false;
    }

    /// Moves the selection in the list holding the focused row.
    fn step_list<M: Clone>(&mut self, frame: &Frame<M>, key: Key) -> KeyResult<M> {
        let Some(focus) = self.focus else {
            return KeyResult::Unhandled;
        };
        let rows: Vec<u64> = frame
            .focusables()
            .into_iter()
            .filter(|id| {
                frame
                    .find(*id)
                    .is_some_and(|hit| hit.el.role == Role::ListItem)
            })
            .collect();
        let Some(at) = rows.iter().position(|id| *id == focus) else {
            return KeyResult::Unhandled;
        };
        let next = match key {
            Key::Up => at.saturating_sub(1),
            Key::Down => (at + 1).min(rows.len() - 1),
            Key::Home => 0,
            _ => rows.len() - 1,
        };
        if next == at {
            return KeyResult::Unhandled;
        }
        self.focus = Some(rows[next]);
        self.focus_visible = true;
        self.scroll_into_view(frame, rows[next]);
        match frame
            .find(rows[next])
            .and_then(|hit| hit.el.on_click.as_deref().cloned())
        {
            Some(message) => KeyResult::Message(message),
            None => KeyResult::Changed,
        }
    }

    /// Moves focus to the nearest focusable element in an arrow's direction, without picking it;
    /// with nothing focused, to the first on screen: a tile, else a row, else anything.
    fn step_spatial<M: Clone>(&mut self, frame: &Frame<M>, key: Key) -> KeyResult<M> {
        let placed: Vec<(u64, Rect, Rect, Role, bool)> = frame
            .focusables()
            .into_iter()
            .filter_map(|id| {
                let hit = frame.find(id)?;
                let el = hit.el;
                Some((
                    id,
                    hit.placed.rect,
                    hit.placed.clip,
                    el.role,
                    el.first_focus,
                ))
            })
            .collect();
        let from = self
            .focus
            .and_then(|focus| placed.iter().find(|(id, ..)| *id == focus));
        let next = match from {
            Some(&(id, rect, ..)) => {
                let others: Vec<(u64, Rect)> = placed
                    .iter()
                    .filter(|(other, ..)| *other != id)
                    .map(|&(other, rect, ..)| (other, rect))
                    .collect();
                spatial_next(rect, &others, key)
            }
            None => {
                // What the view named first, else a tile, else a row, else anything on screen.
                let shown = |wanted: &dyn Fn(Role, bool) -> bool| {
                    placed
                        .iter()
                        .find(|(_, _, clip, role, first)| {
                            clip.w > 0.0 && clip.h > 0.0 && wanted(*role, *first)
                        })
                        .map(|(id, ..)| *id)
                };
                shown(&|_, first| first)
                    .or_else(|| shown(&|role, _| role == Role::GridItem))
                    .or_else(|| shown(&|role, _| role == Role::ListItem))
                    .or_else(|| shown(&|_, _| true))
            }
        };
        let Some(next) = next else {
            return KeyResult::Unhandled;
        };
        self.focus = Some(next);
        self.focus_visible = true;
        self.scroll_into_view(frame, next);
        KeyResult::Changed
    }

    /// Scrolls the views around an element so all of it shows.
    pub fn scroll_into_view<M: Clone>(&mut self, frame: &Frame<M>, id: u64) {
        let Some(hit) = frame.find(id) else {
            return;
        };
        let rect = hit.placed.rect;
        for (scroll, info) in scrolls_around(&frame.placed, id).unwrap_or_default() {
            let view = info.viewport;
            let offset = if rect.y < view.y {
                info.offset - (view.y - rect.y)
            } else if rect.bottom() > view.bottom() {
                info.offset + (rect.bottom() - view.bottom())
            } else {
                continue;
            };
            self.scroll
                .insert(scroll, offset.clamp(0.0, info.max_offset()));
        }
    }

    /// After a layout: every text box gets its editing state, kept while the view's text is the
    /// one it knows (`TextEdit::sync`); boxes that are gone lose theirs, and their menu,
    /// composition and selection drag.
    pub fn sync_edits<M: Clone>(&mut self, frame: &Frame<M>) {
        fn walk<M>(el: &El<M>, placed: &Placed, out: &mut Vec<(u64, String)>) {
            if let Kind::Edit { text, .. } = &el.kind {
                out.push((placed.id, text.clone()));
            }
            for (child, child_placed) in el.children.iter().zip(&placed.children) {
                walk(child, child_placed, out);
            }
        }
        let mut boxes = Vec::new();
        walk(&frame.root, &frame.placed, &mut boxes);
        for (id, text) in &boxes {
            match self.edits.get_mut(id) {
                Some(state) => {
                    state.edit.sync(text);
                }
                None => {
                    self.edits.insert(
                        *id,
                        EditState {
                            edit: TextEdit::new(text),
                            scroll: 0.0,
                        },
                    );
                }
            }
        }
        self.edits
            .retain(|id, _| boxes.iter().any(|(kept, _)| kept == id));
        let gone = |id: &u64| !self.edits.contains_key(id);
        if self.edit_menu.as_ref().is_some_and(|menu| gone(&menu.id)) {
            self.edit_menu = None;
        }
        if self.composition.as_ref().is_some_and(|c| gone(&c.id)) {
            self.composition = None;
        }
        if self.selecting.as_ref().is_some_and(gone) {
            self.selecting = None;
        }
    }

    /// The text box with the keyboard: focused, enabled, and not under a dialog or a menu.
    pub fn focused_edit<M: Clone>(&self, frame: &Frame<M>) -> Option<u64> {
        let hit = self.reachable_focus(frame)?;
        matches!(hit.el.kind, Kind::Edit { .. }).then_some(hit.placed.id)
    }

    /// Drops what refers to elements that are gone (after the view changed).
    pub fn forget_missing<M: Clone>(&mut self, frame: &Frame<M>) {
        let exists = |id: &u64| frame.find(*id).is_some();
        if !self.focus.as_ref().is_some_and(exists) {
            self.focus = None;
        }
        if !self.open_dropdown.as_ref().is_some_and(exists) {
            self.open_dropdown = None;
            self.dropdown_hover = None;
        }
        if !self.hover.as_ref().is_some_and(exists) {
            self.hover = None;
        }
        // The tooltip goes with its own control, which may be a disabled one, not `hover`.
        if !self.tooltip.as_ref().is_some_and(|tip| exists(&tip.id)) {
            self.tooltip = None;
        }
        if !self.pad.as_ref().is_some_and(|(id, _)| exists(id)) {
            self.pad = None;
        }
    }
}

/// Normalized `(x, y)` in `0.0..=1.0` inside a `Kind::Pad` element.
pub fn pad_pos(rect: Rect, x: f32, y: f32) -> (f32, f32) {
    (
        ((x - rect.x) / rect.w.max(1.0)).clamp(0.0, 1.0),
        ((y - rect.y) / rect.h.max(1.0)).clamp(0.0, 1.0),
    )
}

/// Keyboard stepping for a focused `Kind::Pad`: arrows move in 5% increments (`↑`/`↓` ignored
/// when `horizontal_only` is true), Page Up/Down step horizontally by 15%, and Home/End jump to
/// the left/right edges.
fn pad_step((x, y): (f32, f32), horizontal_only: bool, key: Key) -> Option<(f32, f32)> {
    const STEP: f32 = 0.05;
    const PAGE: f32 = 0.15;
    Some(match key {
        Key::Left => ((x - STEP).clamp(0.0, 1.0), y),
        Key::Right => ((x + STEP).clamp(0.0, 1.0), y),
        Key::Up if !horizontal_only => (x, (y - STEP).clamp(0.0, 1.0)),
        Key::Down if !horizontal_only => (x, (y + STEP).clamp(0.0, 1.0)),
        Key::PageUp => ((x + PAGE).clamp(0.0, 1.0), y),
        Key::PageDown => ((x - PAGE).clamp(0.0, 1.0), y),
        Key::Home => (0.0, y),
        Key::End => (1.0, y),
        _ => return None,
    })
}

/// The tooltip's box near the pointer, inside the window.
pub fn tooltip_rect(at: (f32, f32), size: (f32, f32), window: Rect) -> Rect {
    let (w, h) = (size.0 + 16.0, size.1 + 10.0);
    let mut x = at.0 + 4.0;
    let mut y = at.1 + 22.0;
    if x + w > window.right() - 4.0 {
        x = (window.right() - w - 4.0).max(window.x);
    }
    if y + h > window.bottom() - 4.0 {
        y = (at.1 - h - 6.0).max(window.y);
    }
    Rect::new(x, y, w, h)
}

/// The room a slider keeps on its right for its value ("100%"), and its thumb's size.
pub const SLIDER_VALUE_WIDTH: f32 = 48.0;
pub const SLIDER_THUMB: f32 = 18.0;

/// Where a slider's thumb centre travels within its element: left of the value, keeping half the
/// thumb in at each end.
pub fn slider_track(rect: Rect) -> Rect {
    let width = (rect.w - SLIDER_VALUE_WIDTH - SLIDER_THUMB).max(1.0);
    Rect::new(rect.x + SLIDER_THUMB / 2.0, rect.y, width, rect.h)
}

/// The value of a slider (element `rect`) under the pointer's `x`.
pub fn slider_value_at(rect: Rect, x: f32, min: u32, max: u32) -> u32 {
    let track = slider_track(rect);
    let ratio = ((x - track.x) / track.w).clamp(0.0, 1.0);
    min + (ratio * max.saturating_sub(min) as f32).round() as u32
}

/// The value a key gives a slider: the arrows step by one (Left and Down lower it), Page Up and
/// Page Down by a tenth, Home and End go to the ends; `None` for other keys.
pub fn slider_step(value: u32, min: u32, max: u32, key: Key) -> Option<u32> {
    let page = (max.saturating_sub(min) / 10).max(1);
    Some(match key {
        Key::Left | Key::Down => value.saturating_sub(1).max(min),
        Key::Right | Key::Up => value.saturating_add(1).min(max),
        Key::PageDown => value.saturating_sub(page).max(min),
        Key::PageUp => value.saturating_add(page).min(max),
        Key::Home => min,
        Key::End => max,
        _ => return None,
    })
}

/// The colour of a box in its current state.
pub fn fill_for<M>(el: &El<M>, hover: bool, pressed: bool) -> Option<windows_canvas::ColorF> {
    if el.selected
        && el.role != Role::CheckBox
        && el.fill.is_none()
        && matches!(el.role, Role::ListItem | Role::Tab)
    {
        return Some(theme::selected());
    }
    if el.enabled && pressed {
        el.pressed_fill.or(el.hover_fill).or(el.fill)
    } else if el.enabled && hover {
        el.hover_fill.or(el.fill)
    } else {
        el.fill
    }
}

/// The element nearest `from` in an arrow's direction, among `candidates` (id and rectangle): one
/// beyond `from`'s edge that way (a little overlap allowed), the least far along the arrow plus
/// twice the least off to the side (so the tile straight below wins over a nearer one beside it),
/// then the nearest by centres. ← and → keep to elements level with `from` (the middle of one
/// within the other's height), so the end of a row goes nowhere rather than up a row; ↑ and ↓
/// reach the next row however short it is. `None` when nothing lies that way.
pub fn spatial_next(from: Rect, candidates: &[(u64, Rect)], key: Key) -> Option<u64> {
    const OVERLAP: f32 = 1.0;
    let gap = |a: (f32, f32), b: (f32, f32)| (b.0 - a.1).max(a.0 - b.1).max(0.0);
    let centre = |r: &Rect| (r.x + r.w / 2.0, r.y + r.h / 2.0);
    let (fx, fy) = centre(&from);
    let level = |r: &Rect| {
        let (_, cy) = centre(r);
        (r.y..=r.bottom()).contains(&fy) || (from.y..=from.bottom()).contains(&cy)
    };
    candidates
        .iter()
        .filter(|(_, r)| !matches!(key, Key::Left | Key::Right) || level(r))
        .filter_map(|&(id, r)| {
            let (along, across) = match key {
                Key::Right => (
                    r.x - from.right(),
                    gap((from.y, from.bottom()), (r.y, r.bottom())),
                ),
                Key::Left => (
                    from.x - r.right(),
                    gap((from.y, from.bottom()), (r.y, r.bottom())),
                ),
                Key::Down => (
                    r.y - from.bottom(),
                    gap((from.x, from.right()), (r.x, r.right())),
                ),
                Key::Up => (
                    from.y - r.bottom(),
                    gap((from.x, from.right()), (r.x, r.right())),
                ),
                _ => return None,
            };
            if along < -OVERLAP {
                return None;
            }
            let (cx, cy) = centre(&r);
            let distance = (cx - fx).hypot(cy - fy);
            Some((along.max(0.0) + 2.0 * across, distance, id))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)))
        .map(|(_, _, id)| id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::el::{El, TextSpec, col, dropdown, layers, row, scroll, text};
    use crate::ui::layout::{Layout, Measure};

    struct Fixed;
    impl Measure for Fixed {
        fn text(&self, spec: &TextSpec, _max_width: f32) -> (f32, f32) {
            (spec.text.chars().count() as f32 * 7.0, 16.0)
        }
    }

    fn frame(root: El<&'static str>, ui: &UiState) -> Frame<&'static str> {
        let placed = Layout::new(&Fixed, &ui.scroll).place(&root, ui.window);
        Frame { root, placed }
    }

    fn ui() -> UiState {
        UiState {
            window: Rect::new(0.0, 0.0, 200.0, 200.0),
            ..UiState::default()
        }
    }

    fn click(
        ui: &mut UiState,
        frame: &Frame<&'static str>,
        x: f32,
        y: f32,
    ) -> Option<&'static str> {
        ui.pointer_down(frame, x, y, Button::Left);
        ui.pointer_up(frame, x, y, Button::Left).1
    }

    #[test]
    fn arrows_go_to_the_nearest_element_that_way() {
        // Two rows of 100 x 100 tiles, 10 apart, the second one short; a sidebar row at the left.
        let tile = |column: f32, row: f32| Rect::new(column * 110.0, row * 110.0, 100.0, 100.0);
        let tiles = [
            (1, tile(0.0, 0.0)),
            (2, tile(1.0, 0.0)),
            (3, tile(2.0, 0.0)),
            (4, tile(0.0, 1.0)),
            (5, tile(1.0, 1.0)),
        ];
        let next = |from: u64, key| {
            let rect = tiles.iter().find(|(id, _)| *id == from).unwrap().1;
            let others: Vec<(u64, Rect)> = tiles
                .iter()
                .filter(|(id, _)| *id != from)
                .copied()
                .collect();
            spatial_next(rect, &others, key)
        };
        assert_eq!(next(1, Key::Right), Some(2));
        assert_eq!(next(1, Key::Down), Some(4));
        assert_eq!(next(4, Key::Up), Some(1));
        // The last of a row has nothing further right; under it, the short row's nearest.
        assert_eq!(next(3, Key::Right), None);
        assert_eq!(next(3, Key::Down), Some(5));
        assert_eq!(next(4, Key::Left), None);
        // From a sidebar row into the page: the tile level with it, not the nearer corner one.
        let sidebar = Rect::new(-200.0, 150.0, 150.0, 30.0);
        assert_eq!(spatial_next(sidebar, &tiles, Key::Right), Some(4));
        assert_eq!(spatial_next(sidebar, &tiles, Key::Enter), None);
    }

    #[test]
    fn arrows_move_among_tiles_without_picking_them() {
        let tile = |name: &'static str| {
            col(Vec::new())
                .size(40.0, 40.0)
                .on_click(name)
                .role(Role::GridItem)
        };
        let root = col([
            row([tile("a"), tile("b"), tile("c")]).gap(10.0),
            row([tile("d"), tile("e")]).gap(10.0),
        ])
        .gap(10.0);
        let mut ui = ui();
        let frame = frame(root, &ui);
        let focused = |ui: &UiState| {
            frame
                .find(ui.focus.unwrap())
                .and_then(|hit| hit.el.on_click.as_deref().copied())
        };
        // Nothing focused: the first press focuses the first tile on screen.
        assert_eq!(ui.key(&frame, Key::Right), KeyResult::Changed);
        assert_eq!(focused(&ui), Some("a"));
        assert!(ui.focus_visible);
        assert_eq!(ui.key(&frame, Key::Right), KeyResult::Changed);
        assert_eq!(ui.key(&frame, Key::Down), KeyResult::Changed);
        assert_eq!(focused(&ui), Some("e"));
        // Nothing further that way: focus stays.
        assert_eq!(ui.key(&frame, Key::Right), KeyResult::Unhandled);
        assert_eq!(focused(&ui), Some("e"));
        // Enter picks it.
        assert_eq!(ui.key(&frame, Key::Enter), KeyResult::Message("e"));
    }

    #[test]
    fn disabled_controls_show_their_tooltip_unless_a_layer_covers_them() {
        let root = |dialog: bool| -> El<&'static str> {
            let page = col([
                text("off")
                    .size(60.0, 20.0)
                    .tooltip("not on this PC")
                    .on_click("off")
                    .enabled(false),
                text("on")
                    .size(60.0, 20.0)
                    .tooltip("opens it")
                    .on_click("on"),
                text("plain").size(60.0, 20.0).tooltip("no control"),
            ]);
            let mut children = vec![page];
            if dialog {
                children.push(col([]).grow().modal().on_click("close"));
            }
            layers(children)
        };
        let mut ui = ui();
        let tip = |ui: &UiState| ui.tooltip.as_ref().map(|tip| tip.text.clone());
        let page = frame(root(false), &ui);
        let shown = |ui: &UiState| ui.tooltip.as_ref().is_some_and(|tip| tip.shown);
        // The disabled one: no hover, but its tooltip, shown once the delay runs out, and kept
        // when the view is laid out again meanwhile.
        ui.pointer_move(&page, 10.0, 10.0);
        assert_eq!(ui.hover, None);
        assert_eq!(tip(&ui).as_deref(), Some("not on this PC"));
        ui.forget_missing(&frame(root(false), &ui));
        assert!(ui.show_tooltip() && shown(&ui));
        ui.forget_missing(&frame(root(false), &ui));
        assert!(shown(&ui), "kept through a new layout");
        ui.pointer_move(&page, 10.0, 30.0);
        assert_eq!(tip(&ui).as_deref(), Some("opens it"));
        assert!(!shown(&ui), "a new control's waits for the delay again");
        assert!(ui.show_tooltip() && shown(&ui));
        // Text that isn't a control shows none, as before.
        ui.pointer_move(&page, 10.0, 50.0);
        assert_eq!(tip(&ui), None);
        // Under a dialog's backdrop, none.
        let covered = frame(root(true), &ui);
        ui.pointer_move(&covered, 10.0, 10.0);
        assert_eq!(tip(&ui), None);
    }

    #[test]
    fn watched_elements_near_the_screen_are_reported_by_key() {
        // A 200 × 200 window over a scroll view of 100-high rows: rows 0 and 1 on screen, 2 and 3
        // within one screen below, 4 and on further down.
        let root = || -> El<&'static str> {
            let mut rows: Vec<El<&'static str>> = (0..8)
                .map(|n| {
                    col([text(format!("row {n}"))])
                        .height(100.0)
                        .key(format!("row:{n}"))
                        .watch()
                })
                .collect();
            // Unwatched, and watched without a key: never reported.
            rows.push(col([text("plain")]).height(100.0).key("plain"));
            rows.push(col([text("no key")]).height(100.0).watch());
            scroll("list", col(rows))
        };
        let mut ui = ui();
        let near = |ui: &UiState| {
            let mut keys: Vec<String> = near_keys(&frame(root(), ui), ui.window)
                .into_iter()
                .collect();
            keys.sort();
            keys
        };
        assert_eq!(near(&ui), ["row:0", "row:1", "row:2", "row:3"]);
        // Scrolled down 450: rows 4 to 6 on screen, 2, 3 and 7 within a screen of it.
        let scrolled = frame(root(), &ui);
        let (list, _) = scrolled.scroll_at(10.0, 10.0).unwrap();
        ui.scroll.insert(list, 450.0);
        assert_eq!(
            near(&ui),
            ["row:2", "row:3", "row:4", "row:5", "row:6", "row:7"]
        );
    }

    #[test]
    fn a_slider_follows_the_pointer_and_sends_on_release() {
        use crate::ui::el::slider;
        // 166 wide: the track starts at 9 and is 100 long.
        let root = col([slider("s", 50, (0, 100), "%", |value| {
            &*Box::leak(value.to_string().into_boxed_str())
        })
        .width(166.0)]);
        let mut ui = ui();
        let f = frame(root, &ui);
        ui.pointer_down(&f, 34.0, 15.0, Button::Left);
        assert_eq!(ui.sliding.map(|(_, value)| value), Some(25));
        let (changed, message) = ui.pointer_move(&f, 89.0, 15.0);
        assert!(changed);
        assert_eq!(message, None);
        assert_eq!(ui.sliding.map(|(_, value)| value), Some(80));
        // Past the end: the end.
        ui.pointer_move(&f, 500.0, 15.0);
        assert_eq!(ui.pointer_up(&f, 500.0, 15.0, Button::Left).1, Some("100"));
        assert_eq!(ui.sliding, None);
    }

    #[test]
    fn a_slider_with_on_input_emits_live_updates_and_commits_on_release() {
        use crate::ui::el::slider;
        let root = col([slider("s", 50, (0, 100), "%", |value| {
            &*Box::leak(format!("commit:{value}").into_boxed_str())
        })
        .on_input(|value| &*Box::leak(format!("live:{value}").into_boxed_str()))
        .width(166.0)]);
        let mut ui = ui();
        let f = frame(root, &ui);
        assert_eq!(
            ui.pointer_down(&f, 34.0, 15.0, Button::Left).1,
            Some("live:25")
        );
        // Same value move emits nothing; changed value emits live preview.
        assert_eq!(ui.pointer_move(&f, 34.0, 15.0).1, None);
        assert_eq!(ui.pointer_move(&f, 89.0, 15.0).1, Some("live:80"));
        assert_eq!(
            ui.pointer_up(&f, 89.0, 15.0, Button::Left).1,
            Some("commit:80")
        );
        assert_eq!(ui.sliding, None);
    }

    #[test]
    fn a_focused_slider_steps_with_keys() {
        use crate::ui::el::slider;
        let root = col([slider("s", 50, (0, 100), "%", |value| {
            &*Box::leak(value.to_string().into_boxed_str())
        })]);
        let mut ui = ui();
        let f = frame(root, &ui);
        assert_eq!(ui.key(&f, Key::Tab { shift: false }), KeyResult::Changed);
        assert_eq!(ui.key(&f, Key::Right), KeyResult::Message("51"));
        assert_eq!(ui.key(&f, Key::PageDown), KeyResult::Message("40"));
        assert_eq!(ui.key(&f, Key::End), KeyResult::Message("100"));
        assert_eq!(slider_step(0, 0, 100, Key::Left), Some(0));
        assert_eq!(slider_step(100, 0, 100, Key::PageUp), Some(100));
        assert_eq!(slider_step(5, 0, 100, Key::Enter), None);
    }

    #[test]
    fn a_click_reaches_the_innermost_clickable_element() {
        let root = col([
            text("a").height(20.0).on_click("a"),
            col([text("inner").height(20.0)]).on_click("outer"),
        ]);
        let mut ui = ui();
        let frame = frame(root, &ui);
        assert_eq!(click(&mut ui, &frame, 5.0, 5.0), Some("a"));
        // Text inside a clickable box: the box gets the click.
        assert_eq!(click(&mut ui, &frame, 5.0, 25.0), Some("outer"));
        assert_eq!(click(&mut ui, &frame, 5.0, 150.0), None);
    }

    #[test]
    fn a_release_elsewhere_is_no_click() {
        let root = col([
            text("a").height(20.0).on_click("a"),
            text("b").height(20.0).on_click("b"),
        ]);
        let mut ui = ui();
        let frame = frame(root, &ui);
        ui.pointer_down(&frame, 5.0, 5.0, Button::Left);
        assert_eq!(ui.pointer_up(&frame, 5.0, 25.0, Button::Left).1, None);
    }

    #[test]
    fn disabled_elements_and_whatever_is_under_a_modal_layer_take_no_click() {
        let mut ui = ui();
        let disabled = frame(
            col([col([text("x").height(20.0).on_click("x")]).enabled(false)]),
            &ui,
        );
        assert_eq!(click(&mut ui, &disabled, 5.0, 5.0), None);

        let dialog = frame(
            layers([
                col([text("under").height(200.0).on_click("under")]),
                layers([text("ok").size(40.0, 20.0).on_click("ok").center()]).modal(),
            ]),
            &ui,
        );
        assert_eq!(click(&mut ui, &dialog, 5.0, 5.0), None);
        assert_eq!(click(&mut ui, &dialog, 100.0, 100.0), Some("ok"));
    }

    #[test]
    fn content_scrolled_out_of_view_takes_no_click_and_the_wheel_stops_at_the_ends() {
        let rows: Vec<El<&'static str>> = ["0", "1", "2", "3", "4"]
            .into_iter()
            .map(|n| text(n).height(40.0).on_click(n))
            .collect();
        let root = col([
            scroll("list", col(rows)).height(80.0),
            text("below").height(20.0).on_click("below"),
        ]);
        let mut ui = ui();
        let mut f = frame(root, &ui);
        assert_eq!(click(&mut ui, &f, 5.0, 45.0), Some("1"));
        assert!(ui.wheel(&f, 5.0, 10.0, -1.0));
        f = frame(f.root, &ui);
        assert_eq!(click(&mut ui, &f, 5.0, 5.0), Some("1"));
        // Far down: clamped to the last rows; row 4 shows, nothing leaks below the view.
        assert!(ui.wheel(&f, 5.0, 10.0, -10.0));
        f = frame(f.root, &ui);
        assert_eq!(f.placed.children[0].scroll.unwrap().offset, 120.0);
        assert_eq!(click(&mut ui, &f, 5.0, 45.0), Some("4"));
        assert_eq!(click(&mut ui, &f, 5.0, 85.0), Some("below"));
        assert!(!ui.wheel(&f, 5.0, 10.0, -1.0));
    }

    #[test]
    fn a_drop_down_opens_on_click_and_sends_the_picked_item() {
        let items = vec!["One".to_owned(), "Two".to_owned()];
        let root = col([dropdown(
            "pick",
            items,
            Some(0),
            |i| if i == 0 { "one" } else { "two" },
        )
        .width(100.0)]);
        let mut ui = ui();
        let f = frame(root, &ui);
        assert_eq!(click(&mut ui, &f, 10.0, 10.0), None);
        let (rect, ..) = f.dropdown_popup(&ui).unwrap();
        assert_eq!(rect.y, 32.0);
        // The second item.
        assert_eq!(
            click(&mut ui, &f, 10.0, rect.y + 4.0 + ITEM_HEIGHT + 5.0),
            Some("two")
        );
        assert!(ui.open_dropdown.is_none());
        // Open again, then the keys.
        click(&mut ui, &f, 10.0, 10.0);
        assert_eq!(ui.key(&f, Key::Down), KeyResult::Changed);
        assert_eq!(ui.key(&f, Key::Enter), KeyResult::Message("two"));
    }

    #[test]
    fn tab_cycles_focus_and_enter_activates_it() {
        let root = col([
            text("a").height(20.0).on_click("a"),
            text("b").height(20.0).on_click("b").enabled(false),
            text("c").height(20.0).on_click("c"),
        ]);
        let mut ui = ui();
        let f = frame(root, &ui);
        assert_eq!(ui.key(&f, Key::Tab { shift: false }), KeyResult::Changed);
        assert_eq!(ui.key(&f, Key::Enter), KeyResult::Message("a"));
        ui.key(&f, Key::Tab { shift: false });
        // The disabled one is skipped.
        assert_eq!(ui.key(&f, Key::Enter), KeyResult::Message("c"));
        ui.key(&f, Key::Tab { shift: false });
        assert_eq!(ui.key(&f, Key::Enter), KeyResult::Message("a"));
    }

    #[test]
    fn arrows_select_the_next_row_and_bring_it_into_view() {
        let rows: Vec<El<&'static str>> = ["0", "1", "2", "3"]
            .into_iter()
            .map(|n| text(n).height(40.0).on_click(n).role(Role::ListItem))
            .collect();
        let root = col([scroll("list", col(rows)).height(80.0)]);
        let mut ui = ui();
        let mut f = frame(root, &ui);
        click(&mut ui, &f, 5.0, 45.0);
        assert_eq!(ui.key(&f, Key::Down), KeyResult::Message("2"));
        f = frame(f.root, &ui);
        assert_eq!(f.placed.children[0].scroll.unwrap().offset, 40.0);
        assert_eq!(ui.key(&f, Key::Home), KeyResult::Message("0"));
    }

    /// A row with a menu, and the same row under its open menu (two items over a backdrop).
    fn menu_frames(ui: &UiState) -> (Frame<&'static str>, Frame<&'static str>) {
        let owner = || {
            text("game")
                .height(20.0)
                .key("row")
                .on_click("select")
                .on_context(|_| "open menu")
        };
        let item = |label: &'static str| {
            text(label)
                .height(20.0)
                .on_click(label)
                .role(Role::MenuItem)
        };
        let closed = frame(col([owner()]), ui);
        let open = frame(
            layers([
                col([owner()]),
                layers([
                    col([]).grow().modal().on_click("close"),
                    col([item("play"), text("—").height(4.0), item("hide")]),
                ]),
            ]),
            ui,
        );
        (closed, open)
    }

    #[test]
    fn the_arrows_go_round_a_menu_and_what_it_covers_takes_no_key() {
        let mut ui = ui();
        let (closed, open) = menu_frames(&ui);
        // The row under the menu keeps focus, but Enter doesn't reach it.
        ui.key(&closed, Key::Tab { shift: false });
        assert_eq!(ui.key(&open, Key::Enter), KeyResult::Unhandled);
        assert_eq!(ui.key(&open, Key::Menu), KeyResult::Unhandled);
        // From outside the items, ↓ goes to the first and ↑ to the last; they go round.
        assert_eq!(ui.key(&open, Key::Down), KeyResult::Changed);
        assert_eq!(ui.key(&open, Key::Enter), KeyResult::Message("play"));
        ui.key(&open, Key::Down);
        assert_eq!(ui.key(&open, Key::Enter), KeyResult::Message("hide"));
        ui.key(&open, Key::Down);
        assert_eq!(ui.key(&open, Key::Enter), KeyResult::Message("play"));
        ui.key(&open, Key::Up);
        assert_eq!(ui.key(&open, Key::Enter), KeyResult::Message("hide"));
        ui.focus = None;
        ui.key(&open, Key::Up);
        assert_eq!(ui.key(&open, Key::Enter), KeyResult::Message("hide"));
        // With no menu and nothing of this frame focused, ↓ focuses the first element on screen;
        // it is the only one, so ↓ again goes nowhere.
        assert_eq!(ui.key(&closed, Key::Down), KeyResult::Changed);
        assert_eq!(ui.key(&closed, Key::Down), KeyResult::Unhandled);
    }

    #[test]
    fn the_menu_key_opens_the_focused_elements_menu_and_focus_comes_back() {
        let mut ui = ui();
        let (closed, open) = menu_frames(&ui);
        // Nothing focused: no menu.
        assert_eq!(ui.key(&closed, Key::Menu), KeyResult::Unhandled);
        ui.key(&closed, Key::Tab { shift: false });
        let row = ui.focus;
        assert_eq!(ui.key(&closed, Key::Menu), KeyResult::Message("open menu"));
        // The menu shows: its first item takes focus.
        ui.forget_missing(&open);
        ui.follow_menu(&open);
        assert_eq!(ui.key(&open, Key::Enter), KeyResult::Message("play"));
        // It closed: back on the row.
        ui.forget_missing(&closed);
        ui.follow_menu(&closed);
        assert_eq!(ui.focus, row);
        assert!(ui.focus_visible);
        assert_eq!(ui.key(&closed, Key::Enter), KeyResult::Message("select"));
    }

    #[test]
    fn a_right_click_outside_a_menu_opens_what_is_under_it_or_closes_it() {
        use crate::ui::el::Align;
        let right_click = |ui: &mut UiState, frame: &Frame<&'static str>, x: f32, y: f32| {
            ui.pointer_down(frame, x, y, Button::Right);
            ui.pointer_up(frame, x, y, Button::Right).1
        };
        let rows = || {
            col([
                text("a")
                    .height(20.0)
                    .on_click("a")
                    .on_context(|_| "menu a"),
                text("b")
                    .height(20.0)
                    .on_click("b")
                    .on_context(|_| "menu b"),
                text("plain").height(20.0).on_click("plain"),
            ])
        };
        // A 60 × 40 menu in the lower-right corner: one item, then its panel's own space.
        let panel = col([text("play").height(20.0).on_click("play")])
            .size(60.0, 40.0)
            .halign(Align::End)
            .valign(Align::End)
            .opaque();
        let mut ui = ui();
        let f = frame(
            layers([
                rows(),
                layers([col([]).grow().modal().on_click("close"), panel]),
            ]),
            &ui,
        );
        // Outside the menu: the menu of what is under the pointer, else it closes.
        assert_eq!(right_click(&mut ui, &f, 5.0, 25.0), Some("menu b"));
        assert_eq!(right_click(&mut ui, &f, 5.0, 5.0), Some("menu a"));
        assert_eq!(right_click(&mut ui, &f, 5.0, 45.0), Some("close"));
        assert_eq!(right_click(&mut ui, &f, 5.0, 100.0), Some("close"));
        // A left-click outside only closes it.
        assert_eq!(click(&mut ui, &f, 5.0, 25.0), Some("close"));
        // Its item works; the rest of its panel takes clicks without closing it.
        assert_eq!(click(&mut ui, &f, 150.0, 165.0), Some("play"));
        assert_eq!(click(&mut ui, &f, 150.0, 190.0), None);
        assert_eq!(right_click(&mut ui, &f, 150.0, 190.0), None);
        // A dialog's backdrop has no click: nothing under it reacts, right-click or not.
        let dialog = frame(layers([rows(), layers([col([]).grow().modal()])]), &ui);
        assert_eq!(right_click(&mut ui, &dialog, 5.0, 5.0), None);
    }

    #[test]
    fn a_held_grip_sends_the_pointer_while_it_moves() {
        let root = crate::ui::el::row([
            text("side").width(100.0),
            col([])
                .width(6.0)
                .fill_height()
                .on_drag(|(x, _)| if x > 150.0 { "wide" } else { "narrow" }),
            col([]).fill_width(),
        ]);
        let mut ui = ui();
        let f = frame(root, &ui);
        assert!(!ui.resize_cursor(&f));
        ui.pointer_move(&f, 102.0, 5.0);
        assert!(ui.resize_cursor(&f));
        ui.pointer_down(&f, 102.0, 5.0, Button::Left);
        assert_eq!(ui.pointer_move(&f, 160.0, 5.0).1, Some("wide"));
        assert_eq!(ui.pointer_move(&f, 120.0, 5.0).1, Some("narrow"));
        assert_eq!(ui.pointer_up(&f, 120.0, 5.0, Button::Left).1, None);
        // Released: moving sends nothing.
        assert_eq!(ui.pointer_move(&f, 40.0, 5.0).1, None);
    }

    #[test]
    fn a_hover_fill_fades_in_and_out() {
        let root = col([
            text("a").height(20.0).on_click("a"),
            text("b").height(20.0).on_click("b"),
        ]);
        let mut ui = ui();
        let f = frame(root, &ui);
        ui.pointer_move(&f, 5.0, 5.0);
        let a = f.hit(5.0, 5.0).map(|hit| hit.placed.id).unwrap();
        let start = Instant::now();
        assert!(ui.hover_amount(a, start) < 0.5);
        let later = start + std::time::Duration::from_millis(500);
        assert_eq!(ui.hover_amount(a, later), 1.0);
        // Onto b: a fades out.
        ui.pointer_move(&f, 5.0, 25.0);
        assert!(ui.hover_amount(a, Instant::now()) > 0.5);
        assert_eq!(
            ui.hover_amount(a, Instant::now() + std::time::Duration::from_millis(500)),
            0.0
        );
    }

    #[test]
    fn a_drop_down_list_opens_above_when_there_is_no_room_below() {
        let window = Rect::new(0.0, 0.0, 300.0, 200.0);
        let below = popup_rect(Rect::new(10.0, 20.0, 100.0, 30.0), 3, window);
        assert_eq!(below.y, 52.0);
        let above = popup_rect(Rect::new(10.0, 150.0, 100.0, 30.0), 3, window);
        assert!(above.bottom() <= 150.0);
    }
}

#[cfg(test)]
mod edit_tests {
    use super::*;
    use crate::ui::el::{El, TextSpec, col, edit, layers};
    use crate::ui::layout::{Layout, Measure};

    struct Fixed;
    impl Measure for Fixed {
        fn text(&self, spec: &TextSpec, _max_width: f32) -> (f32, f32) {
            (spec.text.chars().count() as f32 * 7.0, 16.0)
        }
    }

    fn frame(root: El<&'static str>, ui: &UiState) -> Frame<&'static str> {
        let placed = Layout::new(&Fixed, &ui.scroll).place(&root, ui.window);
        Frame { root, placed }
    }

    fn ui() -> UiState {
        UiState {
            window: Rect::new(0.0, 0.0, 300.0, 200.0),
            ..UiState::default()
        }
    }

    fn boxes(name: &'static str, other: &'static str) -> El<&'static str> {
        col([
            edit("name", name, "Name", |_| "changed"),
            edit("other", other, "", |_| "changed"),
        ])
    }

    #[test]
    fn text_boxes_keep_their_state_while_the_view_shows_their_text() {
        let mut ui = ui();
        let first = frame(boxes("Crysis", ""), &ui);
        ui.sync_edits(&first);
        let name = crate::ui::layout::key_id("name");
        assert_eq!(ui.edits.len(), 2);
        assert_eq!(ui.edits[&name].edit.caret(), 6);
        // Typed in: the app gets the text, and the next view gives it back.
        let typed = ui.edits.get_mut(&name).unwrap().edit.insert(" 2");
        assert_eq!(typed.as_deref(), Some("Crysis 2"));
        ui.sync_edits(&frame(boxes("Crysis 2", ""), &ui));
        assert!(ui.edits[&name].edit.can_undo());
        // Reset gave another name: the box starts over.
        ui.sync_edits(&frame(boxes("Crysis Remastered", ""), &ui));
        let state = &ui.edits[&name].edit;
        assert_eq!((state.caret(), state.can_undo()), (17, false));
        // A box gone loses its state, menu and composition.
        ui.edit_menu = Some(EditMenu::new(name, (0.0, 0.0), [true; 4], ui.window));
        ui.composition = Some(Composition {
            id: name,
            text: "か".into(),
            cursor: 3,
        });
        ui.selecting = Some(name);
        ui.sync_edits(&frame(col([edit("other", "", "", |_| "x")]), &ui));
        assert_eq!(ui.edits.len(), 1);
        assert!(ui.edit_menu.is_none() && ui.composition.is_none() && ui.selecting.is_none());
    }

    #[test]
    fn only_a_reachable_enabled_box_has_the_keyboard() {
        let mut ui = ui();
        let name = crate::ui::layout::key_id("name");
        let shown = frame(boxes("", ""), &ui);
        ui.focus = Some(name);
        assert_eq!(ui.focused_edit(&shown), Some(name));
        // Disabled.
        let disabled = frame(col([edit("name", "", "", |_| "x").enabled(false)]), &ui);
        assert_eq!(ui.focused_edit(&disabled), None);
        // Under a dialog (its own layer, as `app_view` makes one).
        let covered = frame(
            layers([boxes("", ""), layers([col([]).grow().modal()])]),
            &ui,
        );
        assert_eq!(ui.focused_edit(&covered), None);
        // Focus on no element.
        ui.focus = Some(1);
        assert_eq!(ui.focused_edit(&shown), None);
    }

    #[test]
    fn the_menu_stays_in_the_window_and_skips_what_cannot_act() {
        let window = Rect::new(0.0, 0.0, 300.0, 200.0);
        let menu = EditMenu::new(1, (40.0, 30.0), [false, true, true, true], window);
        assert_eq!((menu.rect.x, menu.rect.y), (40.0, 30.0));
        assert_eq!(menu.item_at(50.0, 40.0), Some(0));
        assert_eq!(menu.item_at(50.0, 30.0 + 4.0 + 32.0 * 3.0 + 1.0), Some(3));
        assert_eq!(menu.item_at(10.0, 40.0), None);
        // Nothing to cut without a selection.
        assert_eq!(menu.command(0), None);
        assert_eq!(menu.command(2), Some(EditCommand::Paste));
        // Near the right and bottom edges it opens left and up.
        let flipped = EditMenu::new(1, (280.0, 190.0), [true; 4], window);
        assert_eq!(flipped.rect.right(), 280.0);
        assert_eq!(flipped.rect.bottom(), 190.0);
        // The arrows go round the rows that can act.
        let mut menu = menu;
        menu.step(true);
        assert_eq!(menu.hover, Some(1));
        menu.step(false);
        assert_eq!(menu.hover, Some(3));
        menu.hover = Some(3);
        menu.step(true);
        assert_eq!(menu.hover, Some(1));
        assert_eq!(
            edit_inner(Rect::new(10.0, 0.0, 100.0, 30.0)),
            Rect::new(18.0, 0.0, 84.0, 30.0)
        );
    }

    #[test]
    fn a_pad_emits_live_normalized_coords_and_commits_on_release() {
        let label = |tag: &'static str, (x, y): (f32, f32)| -> &'static str {
            match (tag, (x * 100.0).round() as i32, (y * 100.0).round() as i32) {
                ("live", 25, 75) => "live:25,75",
                ("live", 100, 0) => "live:100,0",
                ("commit", 100, 0) => "commit:100,0",
                ("commit", 55, 50) => "commit:55,50",
                ("commit", 50, 45) => "commit:50,45",
                ("commit", 0, 50) => "commit:0,50",
                _ => "other",
            }
        };
        let root = crate::ui::el::col([crate::ui::el::pad(
            "pad",
            (0.5, 0.5),
            |_, _, _| {},
            move |pos| label("commit", pos),
        )
        .on_pad_input(move |pos| label("live", pos))
        .size(100.0, 100.0)
        .halign(crate::ui::el::Align::Start)]);
        let mut ui = ui();
        let f = frame(root, &ui);
        assert_eq!(
            ui.pointer_down(&f, 25.0, 75.0, Button::Left),
            (true, Some("live:25,75"))
        );
        // Dragging past the edge clamps to 0.0..=1.0.
        assert_eq!(
            ui.pointer_move(&f, 150.0, -10.0),
            (true, Some("live:100,0"))
        );
        assert_eq!(
            ui.pointer_up(&f, 150.0, -10.0, Button::Left),
            (true, Some("commit:100,0"))
        );
        // Moving after release emits nothing.
        assert_eq!(ui.pointer_move(&f, 50.0, 50.0).1, None);
        // Focused pad steps with arrows and Home/End (from its current value (0.5, 0.5)).
        assert_eq!(ui.key(&f, Key::Right), KeyResult::Message("commit:55,50"));
        assert_eq!(ui.key(&f, Key::Up), KeyResult::Message("commit:50,45"));
        assert_eq!(ui.key(&f, Key::Home), KeyResult::Message("commit:0,50"));

        // Horizontal-only pad (Hue bar) ignores Up/Down so it never triggers redundant commits.
        let horiz = crate::ui::el::col([crate::ui::el::pad(
            "hue",
            (0.5, 0.5),
            |_, _, _| {},
            move |pos| label("commit", pos),
        )
        .horizontal_only()
        .size(100.0, 20.0)
        .halign(crate::ui::el::Align::Start)]);
        let mut hui = self::ui();
        let hf = frame(horiz, &hui);
        assert_eq!(
            hui.pointer_down(&hf, 50.0, 10.0, Button::Left),
            (true, None)
        );
        assert_eq!(hui.key(&hf, Key::Up), KeyResult::Unhandled);
        assert_eq!(hui.key(&hf, Key::Down), KeyResult::Unhandled);
        assert_eq!(hui.key(&hf, Key::Right), KeyResult::Message("commit:55,50"));
    }
}
