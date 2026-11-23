//! The game page's art (`gm_core::page_art`): the selected game's wide background across the top
//! of its page and its logo, the user's own or the stores' original files, decoded in the
//! background. Every page has the band: without a wide picture it shows the game's cover blurred
//! (`picture::blurred`), without a cover its icon blurred, and until one of those is ready the
//! store's colour.
//!
//! - **One game at a time**: only the selected game's pictures are held. Selecting another drops
//!   them, so its band shows the store's colour until its own are decoded.
//! - **The art** (`request_page_art`, after every update, while the game page shows): when the
//!   selected game changes, one job reads what is on this PC (`page_art::local`: the user's own
//!   first) and sends it decoded (`Art`). When the stores may still have originals, it then asks
//!   them (`page_art::fetch`), once a session for each game, and sends what that found. Failures
//!   show nothing: the next start tries again.
//! - **The blur**: once the art has come without a background, the game's cover (whatever the
//!   Library has: the original or a stand-in), else its icon's best image, is made small and soft
//!   in another job (`Blur`), and again when what it was made from changes (the cover arriving
//!   after the icon, an original after a stand-in, Choose cover). The blur shown stays until the
//!   new one is ready.
//! - **The user's own art** is chosen and dropped in the Artwork dialog (`artwork.rs`, from the
//!   band's button or the game menu); the game's art is then read again (`reload`) while what
//!   shows stays.
//! - **Animated art** (an animated WebP background or logo, the user's own): its first frame shows
//!   until it plays, and it plays whenever the window is in front, unless Settings say animated
//!   covers never play (`game_page.rs`, `ui::animation`, `el::Play::Always`). A background's frames are made no larger than `BACKGROUND_FRAMES`; a
//!   logo's as large as it is drawn (`theme::ART_LOGO_MAX`), and not cut to what shows, as its
//!   frames could each be cut differently.
//! - Pictures are kept only for the game still selected; a stand-in never replaces an original
//!   (an older job's answer arriving late).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use gm_core::page_art::{self, PageArt};
use gm_core::picture;

use crate::shell::ctx::Ctx;
use crate::ui::animation::Animation;
use crate::ui::image::{self, Picture};
use crate::ui::theme;
use crate::{GameManager, Message, Page};

/// The blur's size in pixels (its longer side): drawn stretched across the page, it is all colour.
const BLUR_SIZE: u32 = 48;
/// The most an animated background's frames are made to cover, in pixels: Steam's wide pictures at
/// their largest. A smaller animation keeps its own size.
const BACKGROUND_FRAMES: (u32, u32) = (3840, 1240);

#[derive(Clone)]
pub(crate) enum PageArtMessage {
    /// A game's art, decoded for a load generation; `last` when no better is coming.
    Art(String, u64, ArtPictures, bool),
    /// A game's cover or icon blurred, for a load generation and source; `None` on decode failure.
    Blur(String, u64, BlurSource, Option<Arc<Picture>>),
}

impl From<PageArtMessage> for Message {
    fn from(message: PageArtMessage) -> Self {
        Message::PageArt(message)
    }
}

/// What a blur is made from: the cover's file and source generation (so replacing a custom cover
/// at the same file path still produces a distinct key), or the icon's monotonic revision id (so
/// freed `Arc` addresses can never cause ABA collisions).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BlurSource {
    Cover(PathBuf, u64),
    Icon(u64),
}

/// A game's page art, decoded.
#[derive(Clone, Default)]
pub(crate) struct ArtPictures {
    pub background: Option<Arc<Picture>>,
    pub logo: Option<Arc<Picture>>,
    /// The parts' animations, when they are animated pictures (their pictures are first frames).
    pub background_animation: Option<Arc<Animation>>,
    pub logo_animation: Option<Arc<Animation>>,
}

/// What the band at the top of the game page draws.
pub(crate) struct Shown<'a> {
    /// The game's wide picture, else its cover or icon blurred; `None` while there is none to
    /// draw (the band shows the store's colour).
    pub background: Option<&'a Arc<Picture>>,
    /// The background is the cover or the icon, blurred.
    pub blurred: bool,
    pub logo: Option<&'a Arc<Picture>>,
    /// The background's and the logo's animations, when they are animated pictures.
    pub background_animation: Option<&'a Arc<Animation>>,
    pub logo_animation: Option<&'a Arc<Animation>>,
}

#[derive(Default)]
pub(crate) struct PageArtState {
    /// The game whose art is held or being looked up.
    game: Option<String>,
    /// Monotonic generation incremented on every game switch or reload; stale replies are dropped.
    generation: u64,
    /// Its art once the first answer came, and whether no better is coming.
    art: Option<(ArtPictures, bool)>,
    /// Its cover or icon blurred, the source and generation it was asked for, and the picture
    /// (the earlier one, or `None`, while the new one is made).
    blur: Option<(BlurSource, u64, Option<Arc<Picture>>)>,
    /// Games whose stores were asked this session.
    fetched: HashSet<String>,
    /// The game's art is to be read again (its own picture changed); what shows stays meanwhile.
    reload: bool,
}

impl PageArtState {
    /// Drops decoded hero/logo pictures and animations when leaving `Page::Game` so ~19 MB
    /// textures and animated WebP threads aren't retained while browsing the Library.
    pub fn clear_pictures(&mut self) {
        self.generation += 1;
        self.game = None;
        self.art = None;
        self.blur = None;
        self.reload = false;
    }

    /// Prunes entries for uninstalled games after a full scan.
    pub fn retain(&mut self, ids: &HashSet<&str>) {
        self.fetched.retain(|id| ids.contains(id.as_str()));
        if self.game.as_deref().is_some_and(|id| !ids.contains(id)) {
            self.clear_pictures();
        }
    }

    /// What the game's band draws: its background (its own wide picture, else its cover or icon
    /// blurred) and logo, once decoded.
    pub fn shown(&self, id: &str) -> Shown<'_> {
        if self.game.as_deref() != Some(id) {
            return Shown {
                background: None,
                blurred: false,
                logo: None,
                background_animation: None,
                logo_animation: None,
            };
        }
        let art = self.art.as_ref().map(|(art, _)| art);
        let blur = self
            .blur
            .as_ref()
            .and_then(|(_, _, picture)| picture.as_ref());
        let (background, blurred) = match (art.and_then(|art| art.background.as_ref()), blur) {
            (Some(background), _) => (Some(background), false),
            (None, Some(blur)) => (Some(blur), true),
            (None, None) => (None, false),
        };
        Shown {
            background,
            blurred,
            logo: art.and_then(|art| art.logo.as_ref()),
            background_animation: art
                .filter(|_| !blurred)
                .and_then(|art| art.background_animation.as_ref()),
            logo_animation: art.and_then(|art| art.logo_animation.as_ref()),
        }
    }

    /// A game's art arrived: kept for the current generation and game, unless it is a first answer
    /// and the last one is already here. Returns whether the reply was accepted.
    fn art_arrived(
        &mut self,
        id: &str,
        generation: u64,
        pictures: ArtPictures,
        last: bool,
    ) -> bool {
        if generation != self.generation
            || self.game.as_deref() != Some(id)
            || (!last && self.art.as_ref().is_some_and(|(_, done)| *done))
        {
            return false;
        }
        self.art = Some((pictures, last));
        true
    }

    /// The blur arrived: kept when it matches the current generation, game, and source asked for.
    /// Returns whether the reply was accepted.
    fn blur_arrived(
        &mut self,
        id: &str,
        generation: u64,
        source: BlurSource,
        picture: Option<Arc<Picture>>,
    ) -> bool {
        if generation != self.generation || self.game.as_deref() != Some(id) {
            return false;
        }
        if let Some((asked, asked_gen, kept)) = &mut self.blur
            && *asked == source
            && *asked_gen == generation
        {
            *kept = picture;
            return true;
        }
        false
    }

    /// The game's own picture changed: its art is read again, and any older in-flight replies are
    /// invalidated.
    pub(crate) fn reload(&mut self, id: &str) {
        if self.game.as_deref() == Some(id) {
            self.generation += 1;
            self.reload = true;
            if let Some((_, last)) = &mut self.art {
                *last = false;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn seed_background_for_test(&mut self, id: &str, picture: Arc<Picture>) {
        let generation = self.generation;
        self.game = Some(id.to_owned());
        self.art_arrived(
            id,
            generation,
            ArtPictures {
                background: Some(picture),
                background_animation: None,
                logo: None,
                logo_animation: None,
            },
            true,
        );
    }
}

impl GameManager {
    /// Looks the selected game's page art up when the game changed (or its own art did), and
    /// blurs its cover or icon when the art came without a background (see the module's doc).
    /// Blocking work runs in the background.
    pub(crate) fn request_page_art(&mut self, context: &Ctx<Message>) {
        if self.page != Page::Game {
            return;
        }
        let Some(id) = self.selected.as_deref() else {
            return;
        };
        let other_game = self.page_art.game.as_deref() != Some(id);
        if other_game || self.page_art.reload {
            let Some(game) = self.selected_game().cloned() else {
                return;
            };
            let state = &mut self.page_art;
            state.generation += 1;
            let generation = state.generation;
            if other_game {
                state.game = Some(game.id.clone());
                state.art = None;
                state.blur = None;
            }
            state.reload = false;
            let fetch = state.fetched.insert(game.id.clone());
            let scale = context.scale();
            context.spawn_stream(move |send| {
                let (art, ask) = page_art::local(&game);
                let last = !(ask && fetch);
                send(
                    PageArtMessage::Art(game.id.clone(), generation, decode(&art, scale), last)
                        .into(),
                );
                if last {
                    return;
                }
                // Nothing new (none, or a request that failed: the next start asks again) leaves
                // what was sent.
                if let Ok(found) = page_art::fetch(&game)
                    && found != art
                {
                    send(
                        PageArtMessage::Art(game.id, generation, decode(&found, scale), true)
                            .into(),
                    );
                }
            });
            return;
        }
        // The blur, while the art has no background of its own: the cover, else the icon.
        let wants_blur = self
            .page_art
            .art
            .as_ref()
            .is_some_and(|(art, _)| art.background.is_none());
        if !wants_blur {
            return;
        }
        let cover_entry = self.covers.file_with_gen(id);
        let cover = cover_entry.map(|(path, _)| path.to_path_buf());
        let icon_entry = self.icons.bytes_with_id(id);
        let icon = icon_entry.map(|(bytes, _)| Arc::clone(bytes));
        let source = match (cover_entry, icon_entry) {
            (Some((path, cover_gen)), _) => BlurSource::Cover(path.to_path_buf(), cover_gen),
            (None, Some((_, icon_id))) => BlurSource::Icon(icon_id),
            (None, None) => return,
        };
        let state = &mut self.page_art;
        if state
            .blur
            .as_ref()
            .is_some_and(|(asked, asked_gen, picture)| {
                *asked == source && (*asked_gen == state.generation || picture.is_some())
            })
        {
            return;
        }
        let generation = state.generation;
        // The blur shown stays until the new one is ready.
        let shown = state.blur.take().and_then(|(_, _, picture)| picture);
        state.blur = Some((source.clone(), generation, shown));
        let game_id = id.to_owned();
        context.spawn_background(move || {
            let picture = match (&source, cover, icon) {
                (BlurSource::Cover(..), Some(cover), _) => std::fs::read(cover)
                    .ok()
                    .and_then(|bytes| image::decode_blurred(&bytes, BLUR_SIZE)),
                (BlurSource::Icon(_), _, Some(icon)) => {
                    image::decode_blurred_icon(&icon, BLUR_SIZE)
                }
                _ => None,
            };
            PageArtMessage::Blur(game_id, generation, source, picture.map(Arc::new)).into()
        });
    }

    pub(crate) fn handle_page_art(&mut self, message: PageArtMessage, context: &Ctx<Message>) {
        let accepted = match message {
            PageArtMessage::Art(id, generation, pictures, last) => {
                self.page_art.art_arrived(&id, generation, pictures, last)
            }
            PageArtMessage::Blur(id, generation, source, picture) => {
                self.page_art.blur_arrived(&id, generation, source, picture)
            }
        };
        if !accepted {
            context.quiet();
        }
    }
}

/// The art's files decoded at full size, a still logo cut to what shows, and the animations of
/// animated ones (their frames made for the window's `scale`); a part that can't be read is left
/// out.
fn decode(art: &PageArt, scale: f32) -> ArtPictures {
    let read = |part: &Option<page_art::Art>| std::fs::read(&part.as_ref()?.file).ok();
    // An animation is played from its file.
    let animation =
        |part: &Option<page_art::Art>, size| Animation::open(&part.as_ref()?.file, size);
    let background_bytes = read(&art.background);
    let background = background_bytes
        .as_deref()
        .and_then(image::decode_cover)
        .map(Arc::new);
    let background_animation = background_bytes
        .filter(|bytes| background.is_some() && picture::is_animated(bytes))
        .and_then(|_| animation(&art.background, BACKGROUND_FRAMES));
    let (logo, logo_animation) = match read(&art.logo) {
        Some(bytes) if picture::is_animated(&bytes) => {
            let logo = image::decode_cover(&bytes).map(Arc::new);
            // Its frames as large as the logo is drawn.
            let size = logo.as_ref().map_or((1, 1), |logo| {
                let (most_w, most_h) = theme::ART_LOGO_MAX;
                let (w, h) = (logo.width.max(1) as f32, logo.height.max(1) as f32);
                let fit = (most_w / w).min(most_h / h) * scale;
                ((w * fit).round() as u32, (h * fit).round() as u32)
            });
            let logo_animation = logo.as_ref().and_then(|_| animation(&art.logo, size));
            (logo, logo_animation)
        }
        Some(bytes) => (image::decode_logo(&bytes).map(Arc::new), None),
        None => (None, None),
    };
    ArtPictures {
        background,
        logo,
        background_animation,
        logo_animation,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture() -> Arc<Picture> {
        Arc::new(Picture {
            width: 1,
            height: 1,
            pixels: vec![0; 4],
        })
    }

    fn state(game: &str) -> PageArtState {
        PageArtState {
            game: Some(game.to_owned()),
            ..PageArtState::default()
        }
    }

    fn with_background(background: Option<Arc<Picture>>) -> ArtPictures {
        ArtPictures {
            background,
            ..ArtPictures::default()
        }
    }

    #[test]
    fn the_background_is_the_games_own_else_its_cover_or_icon_blurred() {
        let mut state = state("steam:220");
        // Every page has its band: nothing to draw yet is the store's colour.
        assert!(state.shown("steam:220").background.is_none());
        // Art without a background: the blur, once made.
        let logo = picture();
        state.art_arrived(
            "steam:220",
            0,
            ArtPictures {
                logo: Some(Arc::clone(&logo)),
                ..ArtPictures::default()
            },
            false,
        );
        assert!(state.shown("steam:220").background.is_none());
        let icon = BlurSource::Icon(7);
        state.blur = Some((icon.clone(), 0, None));
        // A blur of another source (the cover came since) is not kept.
        state.blur_arrived(
            "steam:220",
            0,
            BlurSource::Cover(PathBuf::from("old.jpg"), 1),
            Some(picture()),
        );
        assert!(state.shown("steam:220").background.is_none());
        state.blur_arrived("steam:220", 0, icon, Some(picture()));
        let shown = state.shown("steam:220");
        assert!(shown.blurred && shown.background.is_some());
        assert!(shown.logo.is_some_and(|l| Arc::ptr_eq(l, &logo)));
        // The game's own background, once found, wins over the blur.
        let background = picture();
        state.art_arrived(
            "steam:220",
            0,
            with_background(Some(Arc::clone(&background))),
            true,
        );
        let shown = state.shown("steam:220");
        assert!(
            !shown.blurred
                && shown
                    .background
                    .is_some_and(|b| Arc::ptr_eq(b, &background))
        );
        // Another game's page shows none of it.
        assert!(state.shown("steam:400").background.is_none());
    }

    #[test]
    fn late_answers_never_replace_better_ones_but_a_reload_does() {
        let mut state = state("gog:1");
        let original = picture();
        state.art_arrived(
            "gog:1",
            0,
            with_background(Some(Arc::clone(&original))),
            true,
        );
        // A first answer of an older job (a stand-in) arriving after the stores' is dropped.
        state.art_arrived("gog:1", 0, with_background(Some(picture())), false);
        assert!(
            state
                .shown("gog:1")
                .background
                .is_some_and(|b| Arc::ptr_eq(b, &original))
        );
        // Another game's answers are dropped too.
        state.art_arrived("gog:2", 0, ArtPictures::default(), true);
        assert!(state.shown("gog:1").background.is_some());
        // The user chose their own: reload bumps generation so stale fetches are dropped.
        state.reload("gog:1");
        assert!(state.reload);
        state.art_arrived("gog:1", 0, with_background(Some(picture())), true);
        assert!(
            state
                .shown("gog:1")
                .background
                .is_some_and(|b| Arc::ptr_eq(b, &original))
        );
        let mine = picture();
        let gen_now = state.generation;
        state.art_arrived(
            "gog:1",
            gen_now,
            with_background(Some(Arc::clone(&mine))),
            false,
        );
        assert!(
            state
                .shown("gog:1")
                .background
                .is_some_and(|b| Arc::ptr_eq(b, &mine))
        );
    }

    #[test]
    fn reload_during_in_flight_blur_re_requests_blur_instead_of_leaving_it_missing() {
        use crate::{GameManager, Store, test_game};

        let ctx = Ctx::headless();
        let mut app = GameManager::for_test();
        let game = test_game("steam:220", "Half-Life 2", Store::Steam);
        app.games = vec![game];
        app.selected = Some("steam:220".into());
        app.page = Page::Game;
        app.add_cover(
            "steam:220".into(),
            gm_core::covers::Cover {
                file: PathBuf::from("cover.jpg"),
                stand_in: false,
                own: true,
            },
        );

        // Initial art arrives without a background; blur is requested at generation 1.
        app.request_page_art(&ctx);
        let gen1 = app.page_art.generation;
        app.handle_page_art(
            PageArtMessage::Art("steam:220".into(), gen1, ArtPictures::default(), true),
            &ctx,
        );
        let _ = ctx.take_spawn_counts();
        app.request_page_art(&ctx);
        assert_eq!(ctx.take_spawn_counts().0, 1, "initial blur spawned");

        // User changes logo (no background) while the blur is still decoding -> reload bumps gen.
        app.page_art.reload("steam:220");
        app.request_page_art(&ctx);
        let gen2 = app.page_art.generation;
        assert!(gen2 > gen1);

        // Old gen1 blur arrives and is dropped as stale.
        let cover_gen = app.covers.file_with_gen("steam:220").unwrap().1;
        app.handle_page_art(
            PageArtMessage::Blur(
                "steam:220".into(),
                gen1,
                BlurSource::Cover(PathBuf::from("cover.jpg"), cover_gen),
                Some(picture()),
            ),
            &ctx,
        );
        assert!(app.page_art.shown("steam:220").background.is_none());

        // Reloaded art arrives still with no background -> blur MUST be requested again at gen2.
        app.handle_page_art(
            PageArtMessage::Art("steam:220".into(), gen2, ArtPictures::default(), true),
            &ctx,
        );
        let _ = ctx.take_spawn_counts();
        app.request_page_art(&ctx);
        assert_eq!(ctx.take_spawn_counts().0, 1, "blur re-requested at gen2");

        let fresh = picture();
        app.handle_page_art(
            PageArtMessage::Blur(
                "steam:220".into(),
                gen2,
                BlurSource::Cover(PathBuf::from("cover.jpg"), cover_gen),
                Some(Arc::clone(&fresh)),
            ),
            &ctx,
        );
        assert!(
            app.page_art
                .shown("steam:220")
                .background
                .is_some_and(|b| Arc::ptr_eq(b, &fresh))
        );

        // A logo-only reload after the blur already completed reuses the existing cover blur.
        app.page_art.reload("steam:220");
        app.request_page_art(&ctx);
        let gen3 = app.page_art.generation;
        app.handle_page_art(
            PageArtMessage::Art("steam:220".into(), gen3, ArtPictures::default(), true),
            &ctx,
        );
        let _ = ctx.take_spawn_counts();
        app.request_page_art(&ctx);
        assert_eq!(
            ctx.take_spawn_counts().0,
            0,
            "completed blur for same cover generation must not be recomputed"
        );

        // Replacing the custom cover at the exact same path bumps cover generation -> re-blurs!
        app.add_cover(
            "steam:220".into(),
            gm_core::covers::Cover {
                file: PathBuf::from("cover.jpg"),
                stand_in: false,
                own: true,
            },
        );
        let cover_gen2 = app.covers.file_with_gen("steam:220").unwrap().1;
        assert!(cover_gen2 > cover_gen);
        let _ = ctx.take_spawn_counts();
        app.request_page_art(&ctx);
        assert_eq!(
            ctx.take_spawn_counts().0,
            1,
            "replacing custom cover at the same path must re-trigger blur"
        );
    }
}
