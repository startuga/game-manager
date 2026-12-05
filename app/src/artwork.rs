//! The Artwork dialog (the game menu's Artwork…, and the button on the game page's band): a game's
//! cover, banner (the wide picture at the top of its page), logo and icon in one place, each in a
//! tab (`gm_core::steamgriddb::Kind`), with SteamGridDB's pictures to choose from.
//!
//! - **What shows now** (`Previews`, read and decoded in the background when the dialog opens and
//!   after each change): each part's picture and where it comes from: your pick, SteamGridDB, the
//!   store, the game's files, made from the icon (a cover, `covers.rs`), or none yet.
//! - **Choose a file…** makes a picture the part's own (`covers::set_own`, `page_art::set_own`,
//!   `icon::set_own`); **Use the store's** (the game's, for an icon) drops it. Either way the
//!   Library, the page and the icons take it at once (`saved`).
//! - **SteamGridDB** (with the user's key, Settings ▸ SteamGridDB): the game is found when the
//!   dialog opens (`steamgriddb::find_game`), and another can be searched (a `search_box`: Enter
//!   searches, ✕ goes back to the game's own). Each tab lists its
//!   pictures a page at a time (animated ones first), their previews downloaded and decoded in
//!   `THUMB_JOBS` background jobs, the still ones first (`steamgriddb::preview`: an animated one
//!   is the picture itself), no larger than `THUMB_PIXELS`. A click downloads the picture and
//!   makes it the part's own, noted as SteamGridDB's (`steamgriddb::record`), so it is marked
//!   with a check.
//! - **Closing it** frees its thumbnails (99 MB for Half-Life 2's four tabs, kept until the app
//!   quit before) and stops its thumbnail jobs before their next picture, so SteamGridDB is only
//!   asked while it is open; opening it again decodes them from the disk cache.
//! - **The key** is read from Credential Manager in the background at start (`KeyRead`), kept in
//!   memory only, and never shown. Settings saves or removes it (`steamgriddb_card`: a `field`
//!   with Save, or once saved a `setting_row` with Remove).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gm_core::covers::Cover;
use gm_core::page_art::{self, Part};
use gm_core::steamgriddb::{self as sgdb, Kind, SgdbGame};
use gm_core::{Game, Launch};

use crate::app_view::{wide_dialog, wide_dialog_width};
use crate::shell::WindowInfo;
use crate::shell::ctx::{Ctx, FilePicker};
use crate::ui::el::{Align, El, Role, col, glyph, image, layers, row, spacer, text};
use crate::ui::image::{self, Picture};
use crate::ui::theme::{self, glyph as g};
use crate::ui::widgets::{
    accent_button, busy_width, button, card, card_header, chip, field, hint, link_button,
    search_box, segmented, setting_row, text_box, working, working_button,
};
use crate::{GameManager, Message, Page};

/// The smallest thumbnail of each kind, in DIPs: as many as fit a row.
const COVER_THUMB: f32 = 130.0;
const BANNER_THUMB: f32 = 260.0;
const LOGO_THUMB: f32 = 200.0;
const ICON_THUMB: f32 = 88.0;
/// Banners are Steam's heroes' shape; logos sit on a tile this wide for its height.
const BANNER_SHAPE: f32 = 1920.0 / 620.0;
const LOGO_SHAPE: f32 = 2.1;
/// The current picture's preview, in DIPs.
const PREVIEW_HEIGHT: f32 = 160.0;
/// An icon's preview, in DIPs.
const ICON_PREVIEW: f32 = 96.0;
/// How many jobs download and decode thumbnails at once, and the most pixels a side one keeps.
const THUMB_JOBS: usize = 4;
const THUMB_PIXELS: u32 = 768;

#[derive(Clone)]
pub(crate) enum ArtworkMessage {
    /// Opens the dialog for a game, on a tab.
    Open(String, Kind),
    Close,
    Tab(Kind),
    /// What shows now, read for the dialog and preview generation, and what came from SteamGridDB.
    Previewed {
        dialog_id: u64,
        preview_gen: u64,
        game_id: String,
        previews: Previews,
        chosen: BTreeMap<Kind, u64>,
    },
    /// Choose a file…: the Open dialog.
    ChooseFile,
    Picked(String, Kind, Result<Option<PathBuf>, String>),
    /// Use the store's (the game's, for an icon): the own picture goes.
    UseStore,
    /// A part's own picture was set or dropped, or why not (for the dialog generation that asked).
    Saved {
        dialog_id: u64,
        game_id: String,
        result: Result<Changed, String>,
    },
    /// The key, read from Credential Manager at start.
    KeyRead(Result<Option<String>, String>),
    /// Settings: the key typed, Save, Remove, and the result.
    KeyDraft(String),
    SaveKey,
    RemoveKey,
    KeySaved(Result<Option<String>, String>),
    /// Settings: where a key is made, in the browser.
    OpenKeyPage,
    /// The dialog's game on SteamGridDB, or why not.
    GameFound {
        dialog_id: u64,
        game_id: String,
        result: Result<sgdb::Found, String>,
    },
    /// The search for another game: its text, Enter, the ✕, the games found, one picked.
    Query(String),
    Search,
    ClearSearch,
    Searched {
        dialog_id: u64,
        search_gen: u64,
        result: Result<Vec<SgdbGame>, String>,
    },
    PickGame(SgdbGame),
    /// A page of a game's pictures of a kind, and whether there may be more.
    Listed {
        dialog_id: u64,
        list_gen: u64,
        sgdb_game_id: u64,
        kind: Kind,
        page: u32,
        result: Result<(Vec<sgdb::Picture>, bool), String>,
    },
    /// Show more: the next page.
    More,
    /// A thumbnail, decoded for a dialog generation; `None` when it can't be had.
    Thumb {
        dialog_id: u64,
        picture_id: u64,
        picture: Option<Arc<Picture>>,
    },
    /// A SteamGridDB picture chosen for the tab's part.
    Apply(sgdb::Picture),
    /// No key yet: Settings.
    OpenSettings,
}

impl From<ArtworkMessage> for Message {
    fn from(message: ArtworkMessage) -> Self {
        Message::Artwork(Box::new(message))
    }
}

/// What a part's own picture changing means for the rest of the app.
#[derive(Clone)]
pub(crate) enum Changed {
    /// The game's own cover.
    Cover(Cover),
    /// The own cover dropped: it is looked up afresh.
    CoverReset,
    /// The banner or logo: the page's art is read again.
    PageArt,
    /// The icon: read again.
    Icon,
}

/// Where a part's picture comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Yours,
    SteamGridDb,
    Store,
    GameFiles,
    MadeFromIcon,
    Nothing,
}

impl Source {
    fn label(self) -> &'static str {
        match self {
            Source::Yours => "Your pick",
            Source::SteamGridDb => "From SteamGridDB",
            Source::Store => "From the store",
            Source::GameFiles => "From the game's files",
            Source::MadeFromIcon => "Made from the icon",
            Source::Nothing => "None yet",
        }
    }

    /// The user's own: Use the store's can drop it.
    fn own(self) -> bool {
        matches!(self, Source::Yours | Source::SteamGridDb)
    }
}

/// Each part's picture now, and where it comes from.
#[derive(Clone, Default)]
pub(crate) struct Previews {
    parts: BTreeMap<Kind, (Option<Arc<Picture>>, Source)>,
}

impl Previews {
    fn get(&self, kind: Kind) -> (Option<&Arc<Picture>>, Source) {
        self.parts
            .get(&kind)
            .map_or((None, Source::Nothing), |(picture, source)| {
                (picture.as_ref(), *source)
            })
    }
}

/// Looking something up on SteamGridDB.
#[derive(Clone, Default)]
enum Lookup<T> {
    #[default]
    Idle,
    Looking,
    Found(T),
    Failed(String),
}

/// A kind's pictures listed so far.
#[derive(Default)]
struct List {
    pictures: Vec<sgdb::Picture>,
    /// Pages asked for.
    pages: u32,
    more: bool,
    loading: bool,
    error: Option<String>,
}

/// A thumbnail: being made, ready, or not to be had.
enum Thumb {
    Loading,
    Ready(Arc<Picture>),
    Failed,
}

/// The open dialog.
struct Open {
    /// Monotonic id for this dialog instance: replies from an older open are dropped.
    id: u64,
    game: String,
    tab: Kind,
    previews: Option<Previews>,
    preview_gen: u64,
    chosen: BTreeMap<Kind, u64>,
    /// The game on SteamGridDB: `Found(None)` when it has none.
    sgdb_game: Lookup<Option<SgdbGame>>,
    query: String,
    results: Lookup<Vec<SgdbGame>>,
    search_gen: u64,
    lists: HashMap<Kind, List>,
    list_gen: u64,
    /// A picture or file being made a part's own.
    applying: Option<Kind>,
    /// True while the dialog is open: its thumbnail jobs stop once it closes.
    alive: Arc<AtomicBool>,
}

impl Open {
    fn new(id: u64, game: String, tab: Kind) -> Self {
        Self {
            id,
            game,
            tab,
            previews: None,
            preview_gen: 0,
            chosen: BTreeMap::new(),
            sgdb_game: Lookup::Idle,
            query: String::new(),
            results: Lookup::Idle,
            search_gen: 0,
            lists: HashMap::new(),
            list_gen: 0,
            applying: None,
            alive: Arc::new(AtomicBool::new(true)),
        }
    }
}

#[derive(Default)]
pub(crate) struct ArtworkState {
    open: Option<Open>,
    /// Bumped each time the dialog opens so replies from a previous open are dropped.
    next_dialog: u64,
    /// The SteamGridDB key, once read: `Some(None)` when there is none.
    key: Option<Option<String>>,
    /// Settings: the key being typed.
    key_draft: String,
    key_busy: bool,
    /// The open dialog's thumbnails, by picture id. Not small (about half a megabyte each: 215
    /// for Half-Life 2's four tabs took 99 MB), so they go when the dialog closes; opening it
    /// again decodes them from the disk cache (`steamgriddb::preview`), with no request.
    thumbs: HashMap<u64, Thumb>,
}

impl ArtworkState {
    /// Opens the dialog for `game` on `tab`, closing any previous dialog instance first.
    fn open_for(&mut self, game: String, tab: Kind) {
        self.close();
        self.next_dialog += 1;
        self.open = Some(Open::new(self.next_dialog, game, tab));
    }

    /// Closes the dialog: its thumbnails go, and its thumbnail jobs stop before their next
    /// picture.
    fn close(&mut self) {
        if let Some(open) = self.open.take() {
            open.alive.store(false, Ordering::Relaxed);
        }
        self.thumbs.clear();
    }

    /// Closes the dialog if its target game is no longer in `ids`.
    pub fn close_if_game_missing(&mut self, ids: &HashSet<&str>) {
        if self
            .open
            .as_ref()
            .is_some_and(|open| !ids.contains(open.game.as_str()))
        {
            self.close();
        }
    }

    /// A thumbnail made: kept while the same dialog instance still asks for it. Returns whether
    /// the thumbnail was accepted.
    fn thumb_made(&mut self, dialog_id: u64, id: u64, thumb: Thumb) -> bool {
        if self.open.as_ref().is_some_and(|open| open.id == dialog_id)
            && let Some(slot) = self.thumbs.get_mut(&id)
        {
            *slot = thumb;
            return true;
        }
        false
    }

    /// Whether the dialog is open.
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// The game the open dialog is for (its icon is kept whole while it is open, `icons.rs`).
    pub fn game(&self) -> Option<&str> {
        self.open.as_ref().map(|open| open.game.as_str())
    }

    fn key(&self) -> Option<&str> {
        self.key.as_ref().and_then(Option::as_deref)
    }
}

/// A tab's name and what its part is.
fn describe(kind: Kind) -> (&'static str, &'static str) {
    match kind {
        Kind::Cover => ("Cover", "The picture on the game's tile in the Library."),
        Kind::Banner => ("Banner", "The wide picture at the top of the game's page."),
        Kind::Logo => ("Logo", "The title drawn on the banner."),
        Kind::Icon => ("Icon", "The small picture in lists and menus."),
    }
}

/// The page art part a tab sets.
fn page_part(kind: Kind) -> Option<Part> {
    match kind {
        Kind::Banner => Some(Part::Background),
        Kind::Logo => Some(Part::Logo),
        Kind::Cover | Kind::Icon => None,
    }
}

/// An error for the dialog: SteamGridDB refusing the key says so.
fn sgdb_error(error: &gm_core::Error) -> String {
    match error {
        gm_core::Error::Http { status: 401, .. } | gm_core::Error::Http { status: 403, .. } => {
            "SteamGridDB refused the key: check it in Settings.".to_owned()
        }
        error => format!("SteamGridDB: {error}"),
    }
}

/// Makes `file` the game's own `kind`. Blocking.
fn set_own(game: &Game, kind: Kind, file: &std::path::Path) -> gm_core::Result<Changed> {
    match (kind, page_part(kind)) {
        (Kind::Cover, _) => gm_core::covers::set_own(&game.id, file).map(Changed::Cover),
        (Kind::Icon, _) => gm_core::icon::set_own(&game.id, file).map(|()| Changed::Icon),
        (_, Some(part)) => page_art::set_own(&game.id, part, file).map(|()| Changed::PageArt),
        (_, None) => Ok(Changed::PageArt),
    }
}

/// Drops the game's own `kind`. Blocking.
fn clear_own(game: &Game, kind: Kind) -> gm_core::Result<Changed> {
    match (kind, page_part(kind)) {
        (Kind::Cover, _) => gm_core::covers::clear_own(game).map(|()| Changed::CoverReset),
        (Kind::Icon, _) => gm_core::icon::clear_own(&game.id).map(|()| Changed::Icon),
        (_, Some(part)) => page_art::clear_own(&game.id, part).map(|()| Changed::PageArt),
        (_, None) => Ok(Changed::PageArt),
    }
}

impl GameManager {
    /// Reads the SteamGridDB key at start, in the background.
    pub(crate) fn read_sgdb_key(context: &Ctx<Message>) {
        context.spawn_background(|| {
            ArtworkMessage::KeyRead(sgdb::key().map_err(|e| e.to_string())).into()
        });
    }

    /// Reads and decodes what each part shows now, for the open dialog (again when its icons have
    /// been read anew, `icons.rs`).
    pub(crate) fn request_previews(&mut self, context: &Ctx<Message>) {
        let Some(open) = &mut self.artwork.open else {
            return;
        };
        let Some(game) = self.games.iter().find(|game| game.id == open.game).cloned() else {
            return;
        };
        open.preview_gen += 1;
        let (dialog_id, preview_gen) = (open.id, open.preview_gen);
        let cover = self.covers.file(&game.id).map(PathBuf::from);
        let own_cover = self.covers.is_own(&game.id);
        let icon = self.icons.bytes(&game.id).cloned();
        let icon_px = (ICON_PREVIEW * context.scale()).round() as u32;
        context.spawn_background(move || {
            let chosen = sgdb::chosen(&game.id);
            let mine = |kind: Kind| {
                if chosen.contains_key(&kind) {
                    Source::SteamGridDb
                } else {
                    Source::Yours
                }
            };
            let mut parts = BTreeMap::new();
            let decoded = |file: &std::path::Path, logo: bool| {
                let bytes = std::fs::read(file).ok()?;
                let picture = if logo {
                    image::decode_logo(&bytes)
                } else {
                    image::decode_cover(&bytes)
                };
                picture.map(Arc::new)
            };
            // The cover: the user's, the store's, else made from the icon.
            let cover = match cover {
                Some(file) => {
                    let source = if own_cover {
                        mine(Kind::Cover)
                    } else {
                        Source::Store
                    };
                    (decoded(&file, false), source)
                }
                None => match icon
                    .as_deref()
                    .and_then(|bytes| image::decode_capsule(bytes))
                {
                    Some(capsule) => (Some(Arc::new(capsule)), Source::MadeFromIcon),
                    None => (None, Source::Nothing),
                },
            };
            parts.insert(Kind::Cover, cover);
            // The banner and the logo, as the page has them on this PC.
            let (art, _) = page_art::local(&game);
            for (kind, part, logo) in [
                (Kind::Banner, art.background, false),
                (Kind::Logo, art.logo, true),
            ] {
                let preview = match part {
                    Some(part) => {
                        let source = if part.own { mine(kind) } else { Source::Store };
                        (decoded(&part.file, logo), source)
                    }
                    None => (None, Source::Nothing),
                };
                parts.insert(kind, preview);
            }
            // The icon.
            let icon_preview = match icon {
                Some(bytes) => {
                    let source = if gm_core::icon::is_own(&game.id) {
                        mine(Kind::Icon)
                    } else {
                        Source::GameFiles
                    };
                    let picture = image::decode_icon(&bytes, icon_px).map(Arc::new);
                    (picture, source)
                }
                None => (None, Source::Nothing),
            };
            parts.insert(Kind::Icon, icon_preview);
            ArtworkMessage::Previewed {
                dialog_id,
                preview_gen,
                game_id: game.id,
                previews: Previews { parts },
                chosen,
            }
            .into()
        });
    }

    /// Finds the open dialog's game on SteamGridDB, when there is a key.
    fn find_sgdb_game(&mut self, context: &Ctx<Message>) {
        let Some(key) = self.artwork.key().map(str::to_owned) else {
            return;
        };
        let Some(open) = &mut self.artwork.open else {
            return;
        };
        if !matches!(open.sgdb_game, Lookup::Idle) {
            return;
        }
        let Some(game) = self.games.iter().find(|game| game.id == open.game).cloned() else {
            return;
        };
        let dialog_id = open.id;
        open.sgdb_game = Lookup::Looking;
        context.spawn_background(move || {
            let result = sgdb::find_game(&key, &game).map_err(|e| sgdb_error(&e));
            ArtworkMessage::GameFound {
                dialog_id,
                game_id: game.id,
                result,
            }
            .into()
        });
    }

    /// Lists the next page of the open tab's pictures, when none is being listed.
    fn list_pictures(&mut self, context: &Ctx<Message>) {
        let Some(key) = self.artwork.key().map(str::to_owned) else {
            return;
        };
        let Some(open) = &mut self.artwork.open else {
            return;
        };
        let Lookup::Found(Some(game)) = &open.sgdb_game else {
            return;
        };
        let (dialog_id, list_gen, sgdb_game_id, kind) = (open.id, open.list_gen, game.id, open.tab);
        let list = open.lists.entry(kind).or_default();
        if list.loading || (list.pages > 0 && !list.more) {
            return;
        }
        list.loading = true;
        let page = list.pages;
        context.spawn_background(move || {
            let result = sgdb::pictures(&key, kind, sgdb_game_id, page).map_err(|e| sgdb_error(&e));
            ArtworkMessage::Listed {
                dialog_id,
                list_gen,
                sgdb_game_id,
                kind,
                page,
                result,
            }
            .into()
        });
    }

    /// Downloads and decodes the thumbnails of `pictures` not had yet, each sent when ready.
    fn load_thumbs(&mut self, pictures: &[sgdb::Picture], context: &Ctx<Message>) {
        let wanted: Vec<sgdb::Picture> = pictures
            .iter()
            .filter(|picture| !self.artwork.thumbs.contains_key(&picture.id))
            .cloned()
            .collect();
        let Some((dialog_id, alive)) = self
            .artwork
            .open
            .as_ref()
            .map(|open| (open.id, Arc::clone(&open.alive)))
        else {
            return;
        };
        if wanted.is_empty() {
            return;
        }
        for picture in &wanted {
            self.artwork.thumbs.insert(picture.id, Thumb::Loading);
        }
        // The still ones first: an animated one downloads the picture itself.
        let (animated, still): (Vec<_>, Vec<_>) =
            wanted.into_iter().partition(|picture| picture.animated);
        // Dealt out in turn, so the first rows fill first.
        let mut lists = vec![Vec::new(); THUMB_JOBS];
        for (index, picture) in still.into_iter().chain(animated).enumerate() {
            lists[index % THUMB_JOBS].push(picture);
        }
        for list in lists.into_iter().filter(|list| !list.is_empty()) {
            let alive = Arc::clone(&alive);
            context.spawn_stream(move |send| {
                for picture in list {
                    // Closed: no more downloads, as SteamGridDB is only asked while it is open.
                    if !alive.load(Ordering::Relaxed) {
                        break;
                    }
                    let thumb = sgdb::preview(&picture)
                        .and_then(|bytes| image::decode_thumbnail(&bytes, THUMB_PIXELS))
                        .map(Arc::new);
                    send(
                        ArtworkMessage::Thumb {
                            dialog_id,
                            picture_id: picture.id,
                            picture: thumb,
                        }
                        .into(),
                    );
                }
            });
        }
    }

    /// The open dialog's game.
    fn artwork_game(&self) -> Option<Game> {
        let open = self.artwork.open.as_ref()?;
        self.games.iter().find(|game| game.id == open.game).cloned()
    }

    pub(crate) fn handle_artwork(&mut self, message: ArtworkMessage, context: &Ctx<Message>) {
        match message {
            ArtworkMessage::Open(id, tab) => {
                if !self.games.iter().any(|game| game.id == id) {
                    return;
                }
                self.artwork.open_for(id, tab);
                self.request_previews(context);
                self.find_sgdb_game(context);
            }
            ArtworkMessage::Close => self.artwork.close(),
            ArtworkMessage::Tab(tab) => {
                if let Some(open) = &mut self.artwork.open {
                    open.tab = tab;
                }
                self.list_pictures(context);
            }
            ArtworkMessage::Previewed {
                dialog_id,
                preview_gen,
                game_id: id,
                previews,
                chosen,
            } => {
                if let Some(open) = &mut self.artwork.open
                    && open.id == dialog_id
                    && open.preview_gen == preview_gen
                    && open.game == id
                {
                    open.previews = Some(previews);
                    open.chosen = chosen;
                } else {
                    context.quiet();
                }
            }
            ArtworkMessage::ChooseFile => {
                let (Some(game), Some(open)) = (self.artwork_game(), &self.artwork.open) else {
                    return;
                };
                if open.applying.is_some() {
                    return;
                }
                let kind = open.tab;
                let (name, _) = describe(kind);
                let extensions: &[&str] = if kind == Kind::Icon {
                    &["ico", "png", "jpg", "jpeg", "webp", "bmp"]
                } else {
                    &["jpg", "jpeg", "png", "webp", "bmp"]
                };
                // Owned by the app's window, which is disabled while the dialog is open.
                self.picking = true;
                let id = game.id.clone();
                FilePicker::new()
                    .title(format!(
                        "Choose a {} for {}",
                        name.to_lowercase(),
                        game.name
                    ))
                    .filter_extensions("Pictures", extensions.iter().copied())
                    .filter_all()
                    .request(context, move |picked| {
                        let picked = picked.map_err(|e| format!("could not choose a picture: {e}"));
                        ArtworkMessage::Picked(id, kind, picked).into()
                    });
            }
            ArtworkMessage::Picked(id, kind, Ok(Some(file))) => {
                self.picking = false;
                let Some(game) = self.games.iter().find(|game| game.id == id).cloned() else {
                    return;
                };
                let dialog_id = match &mut self.artwork.open {
                    Some(open) if open.game == id => {
                        if open.applying.is_some() {
                            return;
                        }
                        open.applying = Some(kind);
                        open.id
                    }
                    _ => 0,
                };
                // Reading and checking the picture are blocking work.
                context.spawn_background(move || {
                    let saved = set_own(&game, kind, &file).and_then(|changed| {
                        sgdb::record(&game.id, kind, None)?;
                        Ok(changed)
                    });
                    ArtworkMessage::Saved {
                        dialog_id,
                        game_id: game.id,
                        result: saved.map_err(|e| e.to_string()),
                    }
                    .into()
                });
            }
            ArtworkMessage::Picked(_, _, Ok(None)) => self.picking = false,
            ArtworkMessage::Picked(_, _, Err(e)) => {
                self.picking = false;
                self.error = Some(e);
            }
            ArtworkMessage::UseStore => {
                let (Some(game), Some(open)) = (self.artwork_game(), &mut self.artwork.open) else {
                    return;
                };
                if open.applying.is_some() {
                    return;
                }
                let (dialog_id, kind) = (open.id, open.tab);
                open.applying = Some(kind);
                context.spawn_background(move || {
                    let saved = clear_own(&game, kind).and_then(|changed| {
                        sgdb::record(&game.id, kind, None)?;
                        Ok(changed)
                    });
                    ArtworkMessage::Saved {
                        dialog_id,
                        game_id: game.id,
                        result: saved.map_err(|e| e.to_string()),
                    }
                    .into()
                });
            }
            ArtworkMessage::Apply(picture) => {
                let (Some(game), Some(open)) = (self.artwork_game(), &mut self.artwork.open) else {
                    return;
                };
                if open.applying.is_some() {
                    return;
                }
                let (dialog_id, kind) = (open.id, open.tab);
                open.applying = Some(kind);
                context.spawn_background(move || {
                    let saved = sgdb::download(&picture)
                        .and_then(|file| set_own(&game, kind, &file))
                        .and_then(|changed| {
                            sgdb::record(&game.id, kind, Some(picture.id))?;
                            Ok(changed)
                        });
                    ArtworkMessage::Saved {
                        dialog_id,
                        game_id: game.id,
                        result: saved.map_err(|e| e.to_string()),
                    }
                    .into()
                });
            }
            ArtworkMessage::Saved {
                dialog_id,
                game_id: id,
                result: saved,
            } => {
                if let Some(open) = &mut self.artwork.open
                    && open.id == dialog_id
                {
                    open.applying = None;
                }
                match saved {
                    Ok(Changed::Cover(cover)) => {
                        self.add_cover(id.clone(), cover);
                        self.decode_near_covers(context);
                    }
                    Ok(Changed::CoverReset) => {
                        // Without its own, the game's cover is looked up afresh.
                        self.covers.forget(&id);
                        self.load_covers(true, false, context);
                    }
                    Ok(Changed::PageArt) => self.page_art.reload(&id),
                    Ok(Changed::Icon) => {
                        if let Some(game) = self.games.iter().find(|game| game.id == id).cloned() {
                            self.icons.forget(&id);
                            self.load_icons(vec![game], false, context);
                        }
                    }
                    Err(e) => self.error = Some(format!("Artwork: {e}")),
                }
                if self
                    .artwork
                    .open
                    .as_ref()
                    .is_some_and(|open| open.game == id)
                {
                    self.request_previews(context);
                }
            }
            ArtworkMessage::KeyRead(Ok(key)) => {
                self.artwork.key = Some(key);
                self.find_sgdb_game(context);
            }
            ArtworkMessage::KeyRead(Err(e)) => {
                self.artwork.key = Some(None);
                self.error = Some(format!("SteamGridDB key: {e}"));
            }
            ArtworkMessage::KeyDraft(draft) => self.artwork.key_draft = draft,
            ArtworkMessage::SaveKey => {
                let key = self.artwork.key_draft.trim().to_owned();
                if key.is_empty() || self.artwork.key_busy {
                    return;
                }
                self.artwork.key_busy = true;
                context.spawn_background(move || {
                    let saved = sgdb::set_key(&key).map(|()| Some(key));
                    ArtworkMessage::KeySaved(saved.map_err(|e| e.to_string())).into()
                });
            }
            ArtworkMessage::RemoveKey => {
                if self.artwork.key_busy {
                    return;
                }
                self.artwork.key_busy = true;
                context.spawn_background(|| {
                    let removed = sgdb::remove_key().map(|()| None);
                    ArtworkMessage::KeySaved(removed.map_err(|e| e.to_string())).into()
                });
            }
            ArtworkMessage::KeySaved(saved) => {
                self.artwork.key_busy = false;
                match saved {
                    Ok(key) => {
                        self.artwork.key = Some(key);
                        self.artwork.key_draft.clear();
                    }
                    Err(e) => self.error = Some(format!("SteamGridDB key: {e}")),
                }
            }
            ArtworkMessage::OpenKeyPage => {
                if let Err(error) = context.spawn_shell(|| {
                    Message::ShellDone(
                        gm_core::launch(&Launch::Uri(sgdb::KEY_PAGE.to_owned()))
                            .map_err(|e| format!("Could not open SteamGridDB: {e}")),
                    )
                }) {
                    self.error = Some(format!("Could not open SteamGridDB: {error}"));
                }
            }
            ArtworkMessage::GameFound {
                dialog_id,
                game_id: id,
                result: found,
            } => {
                let Some(open) = &mut self.artwork.open else {
                    context.quiet();
                    return;
                };
                if open.id != dialog_id
                    || open.game != id
                    || !matches!(open.sgdb_game, Lookup::Looking)
                {
                    context.quiet();
                    return;
                }
                match found {
                    Ok(sgdb::Found::Game(game)) => open.sgdb_game = Lookup::Found(Some(game)),
                    // No game by its name: what was found, to choose from.
                    Ok(sgdb::Found::Choices(games)) => {
                        open.sgdb_game = Lookup::Found(None);
                        open.query = game_name(&self.games, &id);
                        open.results = Lookup::Found(games);
                    }
                    Err(e) => open.sgdb_game = Lookup::Failed(e),
                }
                self.list_pictures(context);
            }
            ArtworkMessage::Query(query) => {
                if let Some(open) = &mut self.artwork.open {
                    open.query = query;
                }
            }
            ArtworkMessage::Search => {
                let Some(key) = self.artwork.key().map(str::to_owned) else {
                    return;
                };
                let Some(open) = &mut self.artwork.open else {
                    return;
                };
                let query = open.query.trim().to_owned();
                if query.is_empty() {
                    return;
                }
                open.search_gen += 1;
                let (dialog_id, search_gen) = (open.id, open.search_gen);
                open.results = Lookup::Looking;
                context.spawn_background(move || {
                    let result = sgdb::search(&key, &query).map_err(|e| sgdb_error(&e));
                    ArtworkMessage::Searched {
                        dialog_id,
                        search_gen,
                        result,
                    }
                    .into()
                });
            }
            ArtworkMessage::ClearSearch => {
                if let Some(open) = &mut self.artwork.open {
                    open.search_gen += 1;
                    open.query.clear();
                    open.results = Lookup::Idle;
                }
            }
            ArtworkMessage::Searched {
                dialog_id,
                search_gen,
                result: found,
            } => {
                if let Some(open) = &mut self.artwork.open
                    && open.id == dialog_id
                    && open.search_gen == search_gen
                    && matches!(open.results, Lookup::Looking)
                {
                    open.results = match found {
                        Ok(games) => Lookup::Found(games),
                        Err(e) => Lookup::Failed(e),
                    };
                } else {
                    context.quiet();
                }
            }
            ArtworkMessage::PickGame(game) => {
                if let Some(open) = &mut self.artwork.open {
                    open.search_gen += 1;
                    open.list_gen += 1;
                    let previous =
                        std::mem::replace(&mut open.alive, Arc::new(AtomicBool::new(true)));
                    previous.store(false, Ordering::Relaxed);
                    open.sgdb_game = Lookup::Found(Some(game));
                    open.results = Lookup::Idle;
                    open.query.clear();
                    open.lists.clear();
                    self.artwork.thumbs.clear();
                }
                self.list_pictures(context);
            }
            ArtworkMessage::Listed {
                dialog_id,
                list_gen,
                sgdb_game_id: game,
                kind,
                page,
                result: listed,
            } => {
                let Some(open) = &mut self.artwork.open else {
                    context.quiet();
                    return;
                };
                // Kept only for the dialog, selection and page currently shown.
                if open.id != dialog_id || open.list_gen != list_gen {
                    context.quiet();
                    return;
                }
                if !matches!(&open.sgdb_game, Lookup::Found(Some(found)) if found.id == game) {
                    context.quiet();
                    return;
                }
                let list = open.lists.entry(kind).or_default();
                if list.pages != page {
                    context.quiet();
                    return;
                }
                list.loading = false;
                match listed {
                    Ok((pictures, more)) => {
                        list.pages = page + 1;
                        list.more = more;
                        list.error = None;
                        list.pictures.extend(pictures.iter().cloned());
                        self.load_thumbs(&pictures, context);
                    }
                    Err(e) => list.error = Some(e),
                }
            }
            ArtworkMessage::More => self.list_pictures(context),
            ArtworkMessage::Thumb {
                dialog_id,
                picture_id: id,
                picture: thumb,
            } => {
                let thumb = match thumb {
                    Some(picture) => Thumb::Ready(picture),
                    None => Thumb::Failed,
                };
                if !self.artwork.thumb_made(dialog_id, id, thumb) {
                    context.quiet();
                }
            }
            ArtworkMessage::OpenSettings => {
                self.artwork.close();
                self.go_to(Page::Settings, context);
            }
        }
    }

    /// The Artwork dialog, while it is open.
    pub(crate) fn artwork_dialog(&self, window: &WindowInfo) -> Option<El<Message>> {
        let open = self.artwork.open.as_ref()?;
        let game = self.games.iter().find(|game| game.id == open.game)?;
        // The card's padding, and the body's room for its scroll bar (`app_view::dialog_card`).
        let width = wide_dialog_width(window) - 2.0 * theme::space::XL - theme::space::M;
        let tabs = segmented(
            Kind::ALL
                .iter()
                .map(|&kind| {
                    let (name, _) = describe(kind);
                    (name, open.tab == kind, ArtworkMessage::Tab(kind).into())
                })
                .collect(),
        );
        let body = vec![
            tabs,
            self.artwork_current(open, game),
            self.artwork_sgdb(open, game, width),
        ];
        Some(wide_dialog(
            window,
            &format!("Artwork of {}", game.name),
            body,
            ("Done", ArtworkMessage::Close.into()),
        ))
    }

    /// The tab's part now: its picture, where it comes from, and its buttons.
    fn artwork_current(&self, open: &Open, game: &Game) -> El<Message> {
        let kind = open.tab;
        let (name, line) = describe(kind);
        let (picture, source) = open
            .previews
            .as_ref()
            .map_or((None, Source::Nothing), |previews| previews.get(kind));
        let (w, h) = match kind {
            Kind::Cover => (PREVIEW_HEIGHT * 2.0 / 3.0, PREVIEW_HEIGHT),
            Kind::Banner => (PREVIEW_HEIGHT * BANNER_SHAPE, PREVIEW_HEIGHT),
            Kind::Logo => (PREVIEW_HEIGHT * LOGO_SHAPE, PREVIEW_HEIGHT),
            Kind::Icon => (PREVIEW_HEIGHT, PREVIEW_HEIGHT),
        };
        let key = format!("artwork-now:{kind:?}:{}", game.id);
        let ground = row([])
            .size(w, h)
            .bg(theme::DARK.base)
            .radius(theme::RADIUS_CARD);
        let shown = match (picture, kind) {
            (Some(picture), Kind::Cover | Kind::Banner) => image(key, Arc::clone(picture))
                .cover()
                .radius(theme::RADIUS_CARD)
                .size(w, h),
            (Some(picture), Kind::Logo) => layers([
                ground,
                row([image(key, Arc::clone(picture)).size(w * 0.85, h * 0.7)])
                    .justify(Align::Center)
                    .size(w, h),
            ]),
            (Some(picture), Kind::Icon) => layers([
                ground,
                row([image(key, Arc::clone(picture)).size(ICON_PREVIEW, ICON_PREVIEW)])
                    .justify(Align::Center)
                    .size(w, h),
            ]),
            (None, _) => layers([
                ground,
                row([glyph(g::PICTURE, theme::ICON_SIZE * 2.0).color(theme::DARK.text_tertiary)])
                    .justify(Align::Center)
                    .size(w, h),
            ]),
        };
        let tint = if source.own() {
            theme::accent()
        } else {
            theme::text_secondary()
        };
        let busy = open.applying.is_some();
        let store = if kind == Kind::Icon {
            "Use the game's"
        } else {
            "Use the store's"
        };
        let actions = row([
            accent_button("Choose a file…")
                .enabled(!busy && !self.picking)
                .on_click(ArtworkMessage::ChooseFile.into()),
            button(store)
                .enabled(!busy && source.own())
                .on_click(ArtworkMessage::UseStore.into()),
        ])
        .gap(theme::space::S);
        let mut about = vec![
            text(name).text_size(theme::TEXT_SUBTITLE).bold(),
            row([chip(source.label(), tint)]),
            hint(line),
            actions,
        ];
        if busy {
            about.push(working("Saving…"));
        }
        card([row([shown, col(about).gap(theme::space::S).fill_width()])
            .gap(theme::space::L)
            .valign(Align::Start)])
    }

    /// SteamGridDB's pictures for the tab, and the search for another game.
    fn artwork_sgdb(&self, open: &Open, game: &Game, width: f32) -> El<Message> {
        let subtitle = match (&self.artwork.key, &open.sgdb_game) {
            (Some(None), _) => "Covers, banners, logos and icons people made.".to_owned(),
            (_, Lookup::Found(Some(found))) => format!("Pictures for {}", found.name),
            (_, Lookup::Found(None)) => format!("No game named {} there", game.name),
            _ => format!("Pictures for {}", game.name),
        };
        // Enter searches; its ✕ (or Escape) goes back to the game's own pictures.
        let search = search_box(
            "artwork:search",
            &open.query,
            "Search another game",
            "Search another game on SteamGridDB",
            |query| ArtworkMessage::Query(query).into(),
            ArtworkMessage::Search.into(),
            ArtworkMessage::ClearSearch.into(),
        );
        let header = row([
            col([
                text("From SteamGridDB")
                    .text_size(theme::TEXT_SUBTITLE)
                    .bold(),
                hint(subtitle),
            ])
            .gap(theme::space::XXS)
            .fill_width(),
            search
                .width((width * 0.45).max(260.0))
                .enabled(self.artwork.key().is_some()),
        ])
        .gap(theme::space::L);
        let content = match (&self.artwork.key, &open.results, &open.sgdb_game) {
            (None, _, _) => working("Reading your SteamGridDB key…"),
            (Some(None), _, _) => col([
                hint(
                    "SteamGridDB needs your own API key: add it in Settings, then choose from its \
                     pictures here.",
                )
                .wrap(),
                row(
                    [
                        button("Add a key in Settings")
                            .on_click(ArtworkMessage::OpenSettings.into()),
                    ],
                ),
            ])
            .gap(theme::space::S),
            (_, Lookup::Looking, _) => working("Searching SteamGridDB…"),
            (_, Lookup::Failed(e), _) => hint(e.clone()).wrap(),
            (_, Lookup::Found(games), _) => search_results(games),
            (_, Lookup::Idle, Lookup::Idle | Lookup::Looking) => {
                working("Looking for the game on SteamGridDB…")
            }
            (_, Lookup::Idle, Lookup::Failed(e)) => hint(e.clone()).wrap(),
            (_, Lookup::Idle, Lookup::Found(None)) => {
                hint("SteamGridDB has no game by this name: search another one.").wrap()
            }
            (_, Lookup::Idle, Lookup::Found(Some(_))) => self.picture_grid(open, width),
        };
        col([header, content]).gap(theme::space::M)
    }

    /// The tab's pictures as a grid, with Show more while there may be more.
    fn picture_grid(&self, open: &Open, width: f32) -> El<Message> {
        let kind = open.tab;
        let Some(list) = open.lists.get(&kind) else {
            return working("Listing SteamGridDB's pictures…");
        };
        if list.pictures.is_empty() {
            return match (&list.error, list.loading) {
                (Some(e), _) => hint(e.clone()).wrap(),
                (None, true) => working("Listing SteamGridDB's pictures…"),
                (None, false) => {
                    let (name, _) = describe(kind);
                    hint(format!(
                        "SteamGridDB has no {} for this game yet.",
                        name.to_lowercase()
                    ))
                }
            };
        }
        let (smallest, shape) = match kind {
            Kind::Cover => (COVER_THUMB, 2.0 / 3.0),
            Kind::Banner => (BANNER_THUMB, BANNER_SHAPE),
            Kind::Logo => (LOGO_THUMB, LOGO_SHAPE),
            Kind::Icon => (ICON_THUMB, 1.0),
        };
        let gap = theme::space::M;
        let columns = (((width + gap) / (smallest + gap)).floor() as usize).max(1);
        let tile_w = (width - gap * (columns as f32 - 1.0)) / columns as f32;
        let tile_h = tile_w / shape;
        let chosen = open.chosen.get(&kind).copied();
        let mut rows: Vec<El<Message>> = list
            .pictures
            .chunks(columns)
            .map(|line| {
                row(line
                    .iter()
                    .map(|picture| self.thumb_tile(picture, kind, (tile_w, tile_h), chosen)))
                .gap(gap)
                .halign(Align::Start)
            })
            .collect();
        if list.loading {
            rows.push(working("Listing more…"));
        } else if list.more {
            rows.push(row([
                button("Show more").on_click(ArtworkMessage::More.into())
            ]));
        }
        if let Some(e) = &list.error {
            rows.push(hint(e.clone()).wrap());
        }
        col(rows).gap(gap)
    }

    /// One SteamGridDB picture: its thumbnail (on a dark tile for logos and icons), a check when it
    /// is the one chosen, a chip when it is animated. A click chooses it.
    fn thumb_tile(
        &self,
        picture: &sgdb::Picture,
        kind: Kind,
        (w, h): (f32, f32),
        chosen: Option<u64>,
    ) -> El<Message> {
        let key = format!("sgdb-thumb:{}", picture.id);
        let ground = row([])
            .size(w, h)
            .bg(theme::DARK.base)
            .radius(theme::RADIUS_CARD);
        let mut tile = vec![ground];
        match self.artwork.thumbs.get(&picture.id) {
            Some(Thumb::Ready(thumb)) => tile.push(match kind {
                Kind::Cover | Kind::Banner => image(key, Arc::clone(thumb))
                    .cover()
                    .radius(theme::RADIUS_CARD)
                    .size(w, h),
                Kind::Logo | Kind::Icon => {
                    let fit = if kind == Kind::Logo { 0.82 } else { 0.7 };
                    row([image(key, Arc::clone(thumb)).size(w * fit, h * fit)])
                        .justify(Align::Center)
                        .size(w, h)
                }
            }),
            Some(Thumb::Failed) => tile.push(
                row([glyph(g::PICTURE, theme::ICON_SIZE).color(theme::DARK.text_tertiary)])
                    .justify(Align::Center)
                    .size(w, h),
            ),
            Some(Thumb::Loading) | None => {}
        }
        let selected = chosen == Some(picture.id);
        let mut marks = Vec::new();
        if picture.animated {
            marks.push(chip("Animated", theme::DARK.text));
        }
        if !marks.is_empty() || selected {
            let mut corner = vec![row(marks).fill_width()];
            if selected {
                corner.push(
                    row([glyph(g::CHECK, 12.0).color(theme::text_on_accent())])
                        .pad(theme::space::XS)
                        .bg(theme::accent())
                        .radius(theme::RADIUS_CHIP),
                );
            }
            // Along the top: a row alone would centre them in the tile's height.
            tile.push(
                col([row(corner).fill_width()])
                    .pad(theme::space::S)
                    .size(w, h)
                    .valign(Align::Start),
            );
        }
        let mut name = format!("{}×{}", picture.width, picture.height);
        if picture.animated {
            name.push_str(", animated");
        }
        if let Some(author) = picture
            .author
            .as_ref()
            .filter(|author| !author.name.is_empty())
        {
            name.push_str(&format!(", by {}", author.name));
        }
        // The chosen one's outline, over the picture (an element's own stroke is under its
        // children).
        if selected {
            tile.push(
                row([])
                    .size(w, h)
                    .stroke(theme::accent(), 2.0)
                    .radius(theme::RADIUS_CARD),
            );
        }
        layers(tile)
            .size(w, h)
            .radius(theme::RADIUS_CARD)
            .hover_overlay(theme::OVER_PICTURE_HOVER)
            .role(Role::Button)
            .name(format!("Choose this picture ({name})"))
            .tooltip(name)
            .on_click(ArtworkMessage::Apply(picture.clone()).into())
    }

    /// Settings ▸ SteamGridDB: the user's API key, saved in Credential Manager.
    pub(crate) fn steamgriddb_card(&self) -> El<Message> {
        let header = card_header(
            g::PICTURE,
            theme::cyan(),
            "SteamGridDB",
            "Covers, banners, logos and icons people made, to choose from in a game's Artwork.",
        );
        let busy = self.artwork.key_busy;
        // While saved: a setting row with Remove; else a field and the form's buttons.
        let content = match &self.artwork.key {
            None => working("Reading your key…"),
            Some(Some(_)) => setting_row(
                "API key",
                "Saved, encrypted for your Windows account (Credential Manager).",
                Some(if busy {
                    working_button()
                } else {
                    busy_width(button("Remove")).on_click(ArtworkMessage::RemoveKey.into())
                }),
            ),
            Some(None) => col([
                field(
                    "API key",
                    text_box(
                        "settings:sgdb-key",
                        self.artwork.key_draft.clone(),
                        "Paste your SteamGridDB API key",
                        "SteamGridDB API key",
                        |draft| ArtworkMessage::KeyDraft(draft).into(),
                    )
                    .on_enter(ArtworkMessage::SaveKey.into()),
                    "Make one in your SteamGridDB profile, under Preferences ▸ API.",
                ),
                row([
                    link_button("Open SteamGridDB's API page")
                        .on_click(ArtworkMessage::OpenKeyPage.into()),
                    spacer(),
                    if busy {
                        working_button()
                    } else {
                        busy_width(accent_button("Save"))
                            .enabled(!self.artwork.key_draft.trim().is_empty())
                            .on_click(ArtworkMessage::SaveKey.into())
                    },
                ])
                .gap(theme::space::S),
            ])
            .gap(theme::space::S),
        };
        card([header, content])
    }
}

/// A game's name, by id.
fn game_name(games: &[Game], id: &str) -> String {
    games
        .iter()
        .find(|game| game.id == id)
        .map_or_default(|game| game.name.clone())
}

/// The games a search found, each a button that shows its pictures.
fn search_results(games: &[SgdbGame]) -> El<Message> {
    if games.is_empty() {
        return hint("SteamGridDB found no game by that name.");
    }
    let mut rows = vec![hint("Choose the game:")];
    for found in games {
        let mut label = found.name.clone();
        if let Some(year) = found
            .release_date
            .and_then(gm_core::local_time::year_of_unix)
        {
            label.push_str(&format!(" ({year})"));
        }
        rows.push(row([
            button(label).on_click(ArtworkMessage::PickGame(found.clone()).into())
        ]));
    }
    col(rows).gap(theme::space::XS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_years_come_from_seconds() {
        // Tomb Raider: Underworld, 2008-11-21.
        assert_eq!(gm_core::local_time::year_of_unix(1_227_225_600), Some(2008));
        assert_eq!(gm_core::local_time::year_of_unix(0), Some(1970));
        assert_eq!(gm_core::local_time::year_of_unix(951_782_400), Some(2000)); // 2000-02-29
        assert_eq!(gm_core::local_time::year_of_unix(-3_000_000_000), None);
    }

    #[test]
    fn a_part_says_where_it_comes_from() {
        assert!(Source::Yours.own() && Source::SteamGridDb.own());
        assert!(!Source::Store.own() && !Source::MadeFromIcon.own());
        let previews = Previews::default();
        assert_eq!(previews.get(Kind::Logo).1, Source::Nothing);
        assert_eq!(Source::SteamGridDb.label(), "From SteamGridDB");
    }

    #[test]
    fn closing_the_dialog_frees_its_thumbnails_and_stops_their_jobs() {
        let thumb = || {
            Thumb::Ready(Arc::new(Picture {
                width: 2,
                height: 2,
                pixels: vec![0; 16],
            }))
        };
        let mut state = ArtworkState::default();
        state.open_for("steam:220".into(), Kind::Banner);
        let first_id = state.open.as_ref().unwrap().id;
        let alive = Arc::clone(&state.open.as_ref().unwrap().alive);
        state.thumbs.insert(1, Thumb::Loading);
        state.thumbs.insert(2, Thumb::Loading);
        state.thumb_made(first_id, 1, thumb());
        assert!(matches!(state.thumbs.get(&1), Some(Thumb::Ready(_))));
        state.close();
        assert!(state.open.is_none() && state.thumbs.is_empty());
        assert!(!alive.load(Ordering::Relaxed), "its jobs stop");
        // A thumbnail made after it closed is dropped.
        state.thumb_made(first_id, 2, thumb());
        assert!(state.thumbs.is_empty());
        // Reopening gets a new dialog id, so a thumbnail from the previous open is ignored.
        state.open_for("steam:220".into(), Kind::Banner);
        let second_id = state.open.as_ref().unwrap().id;
        assert_ne!(first_id, second_id);
        state.thumbs.insert(2, Thumb::Loading);
        state.thumb_made(first_id, 2, thumb());
        assert!(matches!(state.thumbs.get(&2), Some(Thumb::Loading)));
        state.thumb_made(second_id, 2, thumb());
        assert!(matches!(state.thumbs.get(&2), Some(Thumb::Ready(_))));
    }
}
