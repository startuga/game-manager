//! The Library page (the sidebar's Library, and the page the window opens on): every game as a
//! tile.
//!
//! - **Which games**: the sidebar's search and its Sort and filters (`library::shown`), in the
//!   sidebar's sections (`library::sections`): the pinned games first under PINNED, in the order
//!   they were pinned; the others by store, or in one list, in the view's order. A store folded
//!   in the sidebar is folded here too: both headers send `ToggleStore`. While searching every
//!   store shows open, and the headers can't fold. The caption over the count names the filters
//!   or the collection that is on ("LIBRARY · STEAM, GOG").
//! - **A tile**: the game's 200 × 300 cover with rounded corners (`covers.rs`); without one, its
//!   icon made into one as Steam makes covers from wide pictures (the icon across the top part,
//!   its edges drawn out around it and blurred: `picture::capsule`), and its icon on a card until
//!   that is ready. A pin on a dark chip when it is pinned, and its name on one line under it
//!   (whole in the tooltip). An animated cover plays as Settings ▸ Appearance ▸ Animated covers
//!   says: the first on screen up to a limit and the one under the pointer (Automatic), all on
//!   screen (Always), only under the pointer, or never. Under the pointer a light tint goes over all of it
//!   (`hover_overlay`: the picture would hide a fill). A click opens the game's page; a
//!   right-click (or the Menu key) its menu, as in the sidebar (`game_menu.rs`). Tiles are
//!   `Role::GridItem`: the arrows move between them without opening one; Enter opens it.
//! - **The grid**: as many tiles a row as the page's width holds (`library::columns`): 4 at the
//!   window's first size, more when it is wider. A tile's name line has a fixed height
//!   (`NAME_HEIGHT`), so a row's is known (`ROW_HEIGHT`).
//! - **A long list** (over `library::VIRTUAL_FROM` games shown) builds only the rows near the
//!   screen (`library::grid_rows_to_build`, retaining viewport keys across column resizes and page
//!   switches, and clearing them whenever search/filter/sort changes): the others are placeholders
//!   of a row's height keyed by their first game (`ROW_KEY`). Measured at 1,900 games (2026-11-19,
//!   optimized build): about 2,600 elements in the whole window instead of 15,600 on the Library
//!   alone, a scroll step's rebuild about 1.6 ms instead of 15, and 222 MB of private memory
//!   instead of about 450.

use crate::covers::{COVER_HEIGHT, COVER_WIDTH};
use crate::game_menu::MenuMessage;
use crate::library;
use crate::shell::WindowInfo;
use crate::ui::el::{Align, Edges, El, Play, col, glyph, image, layers, row, text};
use crate::ui::theme::{self, glyph as g};
use crate::ui::widgets::{hint, page_header, working};
use crate::{GameManager, Message};
use gm_core::Game;
use gm_core::appearance::AnimatedCovers;

/// The space between tiles: 4 fit across at the window's first size.
const TILE_GAP: f32 = theme::space::L;
/// A tile's name line, its height fixed so a row's height is known before it is laid out.
const NAME_HEIGHT: f32 = 20.0;
/// A row of tiles: the cover, the gap and the name; a row not built is a placeholder this high.
const ROW_HEIGHT: f32 = COVER_HEIGHT + theme::space::S + NAME_HEIGHT;
/// A row's key: this, then its first game's id.
pub(crate) const ROW_KEY: &str = "tiles:";
/// Until the shell says which rows are near the screen, how many a long list builds.
const FIRST_ROWS: usize = 4;

/// A section's header, and whether it is folded.
type Header = (El<Message>, bool);
/// A row's games.
type Line<'a> = Vec<&'a Game>;

impl GameManager {
    pub(crate) fn library_page(
        &self,
        window: &WindowInfo,
        visible: &[usize],
        sections: &[library::Section],
    ) -> El<Message> {
        let total = library::total(&self.games, &self.view);
        let shown = if visible.len() == total {
            library::games_label(total)
        } else {
            format!("{} of {}", visible.len(), library::games_label(total))
        };
        let caption = match library::describe(&self.view) {
            Some(what) => format!("Library · {what}"),
            None => "Library".to_owned(),
        };
        let header = page_header(&caption, shown, None, Vec::new());
        if self.games.is_empty() {
            return col([
                header,
                if self.scanning {
                    working("Looking for installed games…")
                } else {
                    hint("No games found yet. Add one, or drop its .exe or shortcut here.")
                },
            ])
            .gap(theme::space::L);
        }
        if visible.is_empty() {
            let nothing = library::empty_hint(&self.view, &self.query);
            return col([header, hint(nothing)]).gap(theme::space::L);
        }
        let columns = library::columns(self.page_width(window), COVER_WIDTH, TILE_GAP);
        // The sidebar's sections, folded as there, each in rows of `columns` tiles.
        let sections: Vec<(Header, Vec<Line>)> = sections
            .iter()
            .map(|section| {
                let header = self.section_header("library-", section);
                let games: Vec<&Game> = section.games.iter().map(|&i| &self.games[i]).collect();
                let lines = games.chunks(columns).map(<[&Game]>::to_vec).collect();
                (header, lines)
            })
            .collect();
        // A long list builds only the rows near the screen (`library::rows_to_build`), the others
        // placeholders of a row's height with its key.
        let line_key = |line: &[&Game]| {
            format!(
                "{ROW_KEY}{}",
                line.first().map_or("", |game| game.id.as_str())
            )
        };
        let flat_lines: Vec<Vec<&Game>> = sections
            .iter()
            .filter(|((_, folded), _)| !folded)
            .flat_map(|(_, lines)| lines.iter().cloned())
            .collect();
        let keys: Vec<String> = flat_lines.iter().map(|line| line_key(line)).collect();
        let long = visible.len() > library::VIRTUAL_FROM;
        let near_rows = if self.near_rows.iter().any(|k| k.starts_with(ROW_KEY)) {
            &self.near_rows
        } else {
            &self.library_near_rows
        };
        let mut build = library::grid_rows_to_build(
            &flat_lines,
            &keys,
            near_rows,
            &self.library_near_games,
            long,
            FIRST_ROWS,
        )
        .into_iter();
        let mut rows = vec![header];
        for ((header, folded), lines) in sections {
            rows.push(header);
            if folded {
                continue;
            }
            for line in lines {
                let key = line_key(&line);
                rows.push(if build.next().unwrap_or(true) {
                    row(line.iter().map(|game| self.tile(game)))
                        .gap(TILE_GAP)
                        .halign(Align::Start)
                        .key(key)
                        .watch()
                } else {
                    col(Vec::new()).height(ROW_HEIGHT).key(key).watch()
                });
            }
        }
        col(rows).gap(theme::space::M)
    }

    /// A game's tile: its cover (or its icon made into one), a pin on a dark chip when it is
    /// pinned, and its name on one line under it. A click opens its page.
    fn tile(&self, game: &Game) -> El<Message> {
        let id = game.id.clone();
        let cover_play = match self.appearance.animated_covers {
            AnimatedCovers::Automatic => Some(Play::Limited),
            AnimatedCovers::Always => Some(Play::Always),
            AnimatedCovers::Hovered => Some(Play::OnHover),
            AnimatedCovers::Never => None,
        };
        // Decoded while the tile is near the screen (`.watch()`), else its icon meanwhile.
        let picture = match (self.covers.picture(&game.id), self.covers.capsule(&game.id)) {
            (Some(cover), _) => Some(("cover", cover)),
            (None, capsule) => capsule.map(|capsule| ("capsule", capsule)),
        };
        let art = match picture {
            Some((kind, picture)) => image(format!("{kind}:{}", game.id), picture.clone())
                .cover()
                .radius(theme::RADIUS_CARD)
                // An animated cover plays as Settings say.
                .animate(
                    self.covers
                        .animation(&game.id)
                        .filter(|_| kind == "cover" && cover_play.is_some()),
                    cover_play.unwrap_or(Play::OnHover),
                ),
            None => row([self.icon(game, crate::icons::LARGE)])
                .justify(Align::Center)
                .bg(theme::card())
                .stroke(theme::card_stroke(), 1.0)
                .radius(theme::RADIUS_CARD),
        };
        let mut cover = vec![art.size(COVER_WIDTH, COVER_HEIGHT)];
        if game.pinned.is_some() {
            let chip = row([glyph(g::PIN, 11.0).color(theme::accent())])
                .pad(theme::space::S)
                .bg(theme::OVER_PICTURE_CHIP)
                .radius(theme::RADIUS_CHIP);
            cover.push(
                col([chip])
                    .pad(theme::space::S)
                    .halign(Align::End)
                    .valign(Align::Start),
            );
        }
        col([
            layers(cover).size(COVER_WIDTH, COVER_HEIGHT),
            // One line, cut with "…"; the tooltip has it whole.
            text(game.name.clone())
                .padding(Edges::new(theme::space::XS, 0.0, theme::space::XS, 0.0))
                .height(NAME_HEIGHT),
        ])
        .gap(theme::space::S)
        .width(COVER_WIDTH)
        .radius(theme::RADIUS_CARD)
        .hover_overlay(theme::OVER_PICTURE_HOVER)
        .role(crate::ui::el::Role::GridItem)
        .key(format!("{}{}", crate::covers::TILE_KEY, game.id))
        .watch()
        .name(game.name.clone())
        .tooltip(game.name.clone())
        .on_click(Message::Select(Some(game.id.clone())))
        .on_context(move |at| MenuMessage::Open(id.clone(), at).into())
    }
}
