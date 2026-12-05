//! The game page's Upscalers tab (`upscalers_tab`): split cleanly into two segmented sub-views
//! matching ReShade's grammar:
//! - **`This game`**: a summary & batch toolbar card (`Update all` / `Swap all to latest`,
//!   `Restore all`, compact `?` info icon, plus an NVIDIA driver override cross-notice callout when
//!   active) followed by spacious 2-row DLL cards (Row 1: vendor icon, name, semantic status chips,
//!   `Restore original`; Row 2: relative path + folder button, version dropdown, primary `Swap` /
//!   `Update` / `Re-swap`).
//! - **`Downloaded versions`** (`upscaler_versions.rs`): vendor filter pills (`All | NVIDIA | AMD |
//!   Intel`), cache summary, `Refresh list`, `Open cache folder`, and per-kind version cards with
//!   game usage tooltips.
//!
//! `UpscalerState` also holds the NVIDIA overrides tab's driver facts and draft
//! (`dlss_override_view.rs`).

use crate::app_view::Modal;
use crate::async_cache::{AsyncMap, AsyncSlot};
use crate::dlss_override_view::{OverrideDraft, OverrideLibrary};
use crate::mods_view::{ModDialog, ModKind, shown_path};
use crate::shell::ctx::Ctx;
use crate::ui::el::{El, col, dropdown, row, text};
use crate::ui::theme::{self, glyph as g};
use crate::ui::widgets::{
    TabBadge, accent_button, busy_width, button, callout, card, card_header_with, chip, divider,
    error_card, hint, icon_button, icon_square, segmented, working, working_button,
};
use crate::{GameManager, GameTab, Message, Page};
use gm_core::Game;
use gm_core::mods::dlss_override::OverrideState;
use gm_core::mods::upscalers::{self, Available, Catalog, Downloaded, Found, Kind, State};
use gm_core::pc::GpuVendor;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

/// Sentinel row key used while a batch `SwapAll` / `RestoreAll` job is running.
const BATCH_ROW: &str = "*";
/// Size of the vendor-tinted icon square on each upscaler DLL card.
const CARD_ICON_SIZE: f32 = 32.0;

/// Sub-view inside the Upscalers tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum UpscalerView {
    #[default]
    Game,
    Versions,
}

/// What the Upscalers tab and NVIDIA overrides tab hold.
#[derive(Default)]
pub(crate) struct UpscalerState {
    /// The DLLs found in each game's folder, by id, once scanned (generation-guarded).
    pub found: AsyncMap<String, Vec<Found>>,
    /// The tab shows (kept while switching games).
    pub open: bool,
    /// Active sub-view (`This game` or `Downloaded versions`).
    pub view: UpscalerView,
    /// Vendor filter inside `Downloaded versions` (`None` = All).
    pub vendor_filter: Option<GpuVendor>,
    /// The kinds, their versions and the cache, once read (`Err`: what failed).
    pub library: Option<Result<UpscalerLibrary, String>>,
    pub library_pending: bool,
    /// The version picked in each row's drop-down (by `row_key`); the newest otherwise.
    pub choice: HashMap<String, usize>,
    /// The row (or `BATCH_ROW`) whose swap or restore runs; `mod_job` holds the game.
    pub row: Option<String>,
    /// The panel's download running: kind and version.
    pub download: Option<(String, String)>,
    /// Bumped when a panel download starts so unrelated cache refreshes never clear `download`.
    pub download_gen: u64,
    /// The Versions sub-view's kinds shown unfolded, by id.
    pub unfolded: HashSet<String>,
    /// NVIDIA's override settings and the driver's facts, read once at start (`Ok(None)`: no
    /// NVIDIA driver, and no NVIDIA overrides tab).
    pub driver: AsyncSlot<Result<Option<OverrideLibrary>, String>>,
    /// The NVIDIA overrides tab's draft, for the game it was made for.
    pub overrides: Option<OverrideDraft>,
    /// Bumped each time a new override draft is created so older profile reads are dropped.
    pub overrides_gen: u64,
}

impl UpscalerState {
    /// Drops cached per-game DLL scans and invalidates any in-flight scans.
    pub fn clear_found(&mut self) {
        self.found.clear();
    }
}

/// The kinds, every kind's versions (newest first) with what GitHub could not list, and the
/// cache.
#[derive(Clone)]
pub(crate) struct UpscalerLibrary {
    pub catalog: Catalog,
    pub versions: BTreeMap<String, Vec<Available>>,
    pub failed: Vec<String>,
    pub downloaded: Vec<Downloaded>,
}

impl UpscalerLibrary {
    /// The cache's copy of `kind` at `version`, if any.
    pub fn downloaded(&self, kind: &str, version: &str) -> Option<&Downloaded> {
        self.downloaded
            .iter()
            .find(|item| item.kind == kind && item.version == version)
    }

    /// Total bytes stored across all downloaded upscaler versions.
    pub fn total_downloaded_bytes(&self) -> u64 {
        self.downloaded.iter().map(|item| item.size).sum()
    }

    /// A version as the drop-downs and the panel show it: the tag's, the DLL's own when it
    /// differs and is known, and the download's size for a release archive not cached yet.
    pub fn label(&self, kind: &str, available: &Available) -> String {
        let version = available.version.to_string();
        match self.downloaded(kind, &version) {
            Some(cached) => match &cached.dll_version {
                Some(dll) => format!("{version} (DLL {dll}), downloaded"),
                None => format!("{version}, downloaded"),
            },
            None => match available.asset {
                Some((_, size)) => format!("{version}, {} download", megabytes(size)),
                None => version,
            },
        }
    }
}

/// A size in megabytes, as shown.
pub(crate) fn megabytes(bytes: u64) -> String {
    format!("{} MB", bytes.div_ceil(1_000_000))
}

#[derive(Clone)]
pub(crate) enum UpscalerMessage {
    /// Switched between `This game` and `Downloaded versions`.
    ViewChosen(UpscalerView),
    /// Vendor filter inside `Downloaded versions`.
    VendorFilter(Option<GpuVendor>),
    /// A kind's section in Downloaded versions was folded or unfolded.
    KindToggled(String),
    /// The kinds, their versions and the cache, or what failed.
    LibraryLoaded(Result<UpscalerLibrary, String>),
    /// A game's upscaler DLLs, by scan generation and id.
    Scanned(u64, String, Vec<Found>),
    /// A row's drop-down: its key and the version's index; `None` is ignored.
    VersionChosen(String, Option<usize>),
    /// Swaps the row's DLLs for the version picked.
    Swap(String),
    /// Puts the game's own DLLs of the row back.
    Restore(String),
    /// Batch updates all outdated/overwritten rows, or swaps all compatible rows to latest.
    SwapAll,
    /// Batch restores all swapped/overwritten rows in this game.
    RestoreAll,
    /// Opens the folder containing a specific upscaler DLL.
    OpenFolder(PathBuf),
    ShowInfo,
    /// Asks GitHub for the version lists again.
    Refresh,
    /// Versions' Download and Delete: kind and version.
    Download(String, String),
    Delete(String, String),
    /// The cache after a download (`Some(download_gen)`), a delete or a mod job (`None`).
    DownloadsChanged {
        download_gen: Option<u64>,
        downloaded: Result<Vec<Downloaded>, String>,
    },
    OpenCacheFolder,
    /// NVIDIA's override settings and the driver's facts, or what failed (`dlss_override_view.rs`).
    DriverLoaded(u64, Result<Option<OverrideLibrary>, String>),
    ShowOverridesInfo,
    /// A game's driver profile for the NVIDIA overrides tab, by draft generation and id (`None`:
    /// no NVIDIA driver).
    OverridesLoaded(u64, String, Result<Option<OverrideState>, String>),
    /// A setting's drop-down in the tab: its id and the index picked (0 is "Original"); `None`
    /// is ignored.
    OverrideChosen(u32, Option<usize>),
    ResetOverrides,
    DiscardOverrides,
    /// The tab's Save.
    SaveOverrides,
}

impl From<UpscalerMessage> for Message {
    fn from(message: UpscalerMessage) -> Self {
        Message::Upscalers(Box::new(message))
    }
}

/// A row's key: its kind and folder, which also name its swap in `mods.json`.
pub(crate) fn row_key(found: &Found) -> String {
    format!("{}|{}", found.kind, found.folder.display())
}

/// Reads the kinds, the version lists (from GitHub when `refresh` or not kept) and the cache.
/// Blocking.
fn load_library(refresh: bool) -> Result<UpscalerLibrary, String> {
    let catalog = upscalers::catalog().map_err(|e| e.to_string())?;
    // Made here, off the UI thread, for Open cache folder.
    if let Ok(folder) = upscalers::cache_folder() {
        let _ = std::fs::create_dir_all(folder);
    }
    let (versions, failed) = upscalers::versions(&catalog, refresh);
    Ok(UpscalerLibrary {
        catalog,
        versions,
        failed,
        downloaded: upscalers::downloaded(),
    })
}

impl GameManager {
    /// Activity indicator for the Upscalers tab: amber when a swapped DLL was overwritten or has a
    /// newer compatible update, count badge when ≥1 DLL is swapped.
    pub(crate) fn upscalers_tab_badge(&self, game: &Game) -> TabBadge {
        let library = match &self.upscalers.library {
            Some(Ok(library)) => Some(library),
            _ => None,
        };
        if let Some(found) = self.upscalers.found.get(&game.id) {
            let needs_attention = found.iter().any(|row| {
                matches!(row.state, State::Replaced)
                    || library
                        .and_then(|lib| {
                            let kind = lib.catalog.kind(&row.kind)?;
                            let versions = lib.versions.get(&row.kind)?;
                            upscalers::update_for(kind, row, versions)
                        })
                        .is_some()
            });
            if needs_attention {
                return TabBadge::Attention;
            }
            let swapped = found
                .iter()
                .filter(|row| matches!(row.state, State::Swapped { .. }))
                .count();
            return if swapped > 0 {
                TabBadge::Count(swapped)
            } else {
                TabBadge::None
            };
        }
        let persisted = self.mods.upscalers(&game.id).len();
        if persisted > 0 {
            TabBadge::Count(persisted)
        } else {
            TabBadge::None
        }
    }

    pub(crate) fn handle_upscalers(&mut self, message: UpscalerMessage, context: &Ctx<Message>) {
        match message {
            UpscalerMessage::ViewChosen(view) => {
                self.upscalers.view = view;
            }
            UpscalerMessage::VendorFilter(vendor) => {
                self.upscalers.vendor_filter = vendor;
                // Auto-expand every kind of the chosen vendor for immediate inspection.
                if let (Some(vendor), Some(Ok(library))) = (vendor, &self.upscalers.library) {
                    for kind in &library.catalog.kinds {
                        if kind.gpu_vendor() == vendor {
                            self.upscalers.unfolded.insert(kind.id.clone());
                        }
                    }
                }
            }
            UpscalerMessage::KindToggled(kind) => {
                if !self.upscalers.unfolded.remove(&kind) {
                    self.upscalers.unfolded.insert(kind);
                }
            }
            UpscalerMessage::LibraryLoaded(library) => {
                self.upscalers.library_pending = false;
                if let (Some(vendor), Ok(lib)) = (self.upscalers.vendor_filter, &library) {
                    for kind in &lib.catalog.kinds {
                        if kind.gpu_vendor() == vendor {
                            self.upscalers.unfolded.insert(kind.id.clone());
                        }
                    }
                }
                self.upscalers.library = Some(library);
            }
            UpscalerMessage::Scanned(generation, id, found) => {
                if !self.upscalers.found.finish(id, generation, found) {
                    context.quiet();
                }
            }
            UpscalerMessage::VersionChosen(key, Some(index)) => {
                self.upscalers.choice.insert(key, index);
            }
            UpscalerMessage::VersionChosen(_, None) => {}
            UpscalerMessage::Swap(key) => {
                let Some((game, found)) = self.upscaler_row(&key) else {
                    return;
                };
                let Some(available) = self.chosen_version(&key, &found).cloned() else {
                    return;
                };
                if !self.begin_mod_job(&game.id, ModKind::Upscaler) {
                    return;
                }
                self.upscalers.row = Some(key);
                context.spawn_background(move || {
                    Message::ModJobDone(
                        upscalers::swap(&game, &found, &available).map_err(|e| e.to_string()),
                    )
                });
            }
            UpscalerMessage::Restore(key) => {
                let Some((game, found)) = self.upscaler_row(&key) else {
                    return;
                };
                if !self.begin_mod_job(&game.id, ModKind::Upscaler) {
                    return;
                }
                self.upscalers.row = Some(key);
                context.spawn_background(move || {
                    Message::ModJobDone(
                        upscalers::restore(&game, &found.kind, &found.folder)
                            .map_err(|e| e.to_string()),
                    )
                });
            }
            UpscalerMessage::SwapAll => {
                let Some(game) = self.selected_game().cloned() else {
                    return;
                };
                let (items, _) = self.batch_swap_targets(&game);
                if items.is_empty() || !self.begin_mod_job(&game.id, ModKind::Upscaler) {
                    return;
                }
                // Batch swap always installs the newest compatible version (index 0), so clear any
                // older per-row dropdown selections on the affected rows.
                for (found, _) in &items {
                    self.upscalers.choice.remove(&row_key(found));
                }
                self.upscalers.row = Some(BATCH_ROW.to_owned());
                context.spawn_background(move || {
                    Message::ModJobDone(
                        upscalers::swap_many(&game, &items).map_err(|e| e.to_string()),
                    )
                });
            }
            UpscalerMessage::RestoreAll => {
                let Some(game) = self.selected_game().cloned() else {
                    return;
                };
                let items: Vec<(String, PathBuf)> =
                    self.upscalers.found.get(&game.id).map_or_default(|found| {
                        found
                            .iter()
                            .filter(|row| !matches!(row.state, State::Game))
                            .map(|row| (row.kind.clone(), row.folder.clone()))
                            .collect()
                    });
                if items.is_empty() || !self.begin_mod_job(&game.id, ModKind::Upscaler) {
                    return;
                }
                self.upscalers.row = Some(BATCH_ROW.to_owned());
                context.spawn_background(move || {
                    Message::ModJobDone(
                        upscalers::restore_many(&game, &items).map_err(|e| e.to_string()),
                    )
                });
            }
            UpscalerMessage::OpenFolder(folder) => {
                self.spawn_open_folder(folder, None, context);
            }
            UpscalerMessage::ShowInfo => self.modal = Some(Modal::Mod(ModDialog::UpscalerInfo)),
            UpscalerMessage::Refresh => self.load_upscaler_library(true, context),
            UpscalerMessage::Download(kind, version) => {
                if self.upscalers.download.is_some() {
                    return;
                }
                let Some(Ok(library)) = &self.upscalers.library else {
                    return;
                };
                let (Some(found_kind), Some(available)) = (
                    library.catalog.kind(&kind).cloned(),
                    library.versions.get(&kind).and_then(|versions| {
                        versions
                            .iter()
                            .find(|available| available.version.to_string() == version)
                            .cloned()
                    }),
                ) else {
                    return;
                };
                self.upscalers.download_gen += 1;
                let download_gen = self.upscalers.download_gen;
                self.upscalers.download = Some((kind, version));
                context.spawn_background(move || {
                    let done = upscalers::download(&found_kind, &available)
                        .map(|()| upscalers::downloaded())
                        .map_err(|e| e.to_string());
                    UpscalerMessage::DownloadsChanged {
                        download_gen: Some(download_gen),
                        downloaded: done,
                    }
                    .into()
                });
            }
            UpscalerMessage::Delete(kind, version) => {
                context.spawn_background(move || {
                    let done = upscalers::delete_download(&kind, &version)
                        .map(|()| upscalers::downloaded())
                        .map_err(|e| e.to_string());
                    UpscalerMessage::DownloadsChanged {
                        download_gen: None,
                        downloaded: done,
                    }
                    .into()
                });
            }
            UpscalerMessage::DownloadsChanged {
                download_gen,
                downloaded,
            } => {
                if download_gen == Some(self.upscalers.download_gen) {
                    self.upscalers.download = None;
                }
                match downloaded {
                    Ok(downloaded) => {
                        if let Some(Ok(library)) = &mut self.upscalers.library {
                            library.downloaded = downloaded;
                        }
                    }
                    Err(e) => self.error = Some(e),
                }
            }
            UpscalerMessage::OpenCacheFolder => {
                if let Err(error) = context.spawn_shell(|| {
                    Message::ShellDone(
                        upscalers::cache_folder()
                            .and_then(|folder| gm_core::open_folder(&folder, None))
                            .map_err(|e| e.to_string()),
                    )
                }) {
                    self.error = Some(format!("Could not start shell worker: {error}"));
                }
            }
            message @ (UpscalerMessage::DriverLoaded(..)
            | UpscalerMessage::ShowOverridesInfo
            | UpscalerMessage::OverridesLoaded(..)
            | UpscalerMessage::OverrideChosen(..)
            | UpscalerMessage::ResetOverrides
            | UpscalerMessage::DiscardOverrides
            | UpscalerMessage::SaveOverrides) => self.handle_overrides(message, context),
        }
    }

    /// After a mod job: the rows' state may have changed, and a swap may have downloaded; saved
    /// overrides are read back from the profile (a new draft).
    pub(crate) fn upscaler_job_done(&mut self, context: &Ctx<Message>) {
        self.upscalers.clear_found();
        self.upscalers.row = None;
        self.upscalers.overrides = None;
        if matches!(self.upscalers.library, Some(Ok(_))) {
            context.spawn_background(|| {
                UpscalerMessage::DownloadsChanged {
                    download_gen: None,
                    downloaded: Ok(upscalers::downloaded()),
                }
                .into()
            });
        }
    }

    fn load_upscaler_library(&mut self, refresh: bool, context: &Ctx<Message>) {
        if self.upscalers.library_pending {
            return;
        }
        self.upscalers.library_pending = true;
        context
            .spawn_background(move || UpscalerMessage::LibraryLoaded(load_library(refresh)).into());
    }

    /// While the Upscalers or NVIDIA overrides tab is open: the library once, and the selected
    /// game's DLLs.
    pub(crate) fn request_upscalers(&mut self, context: &Ctx<Message>) {
        if self.page != Page::Game || !self.upscalers.open {
            return;
        }
        if self.upscalers.library.is_none() {
            self.load_upscaler_library(false, context);
        }
        self.request_driver(context);
        let Some(id) = self.selected.as_deref() else {
            return;
        };
        if !self.upscalers.found.needs_fetch(id) {
            return;
        }
        let Some(game) = self.selected_game().cloned() else {
            return;
        };
        let Some(generation) = self.upscalers.found.begin(game.id.clone()) else {
            return;
        };
        let mods = self.mods.clone();
        context.spawn_background(move || {
            let found = upscalers::catalog()
                .map_or_default(|catalog| upscalers::scan(&game, &catalog, &mods));
            UpscalerMessage::Scanned(generation, game.id, found).into()
        });
    }

    /// The selected game and its row with `key`.
    fn upscaler_row(&self, key: &str) -> Option<(Game, Found)> {
        let game = self.selected_game()?;
        let found = self
            .upscalers
            .found
            .get(&game.id)?
            .iter()
            .find(|found| row_key(found) == key)?;
        Some((game.clone(), found.clone()))
    }

    /// The versions that fit the row's DLLs, newest first (a Streamline 1 game gets no Streamline
    /// 2).
    fn offered_versions(&self, found: &Found) -> Vec<&Available> {
        let Some(Ok(library)) = &self.upscalers.library else {
            return Vec::new();
        };
        match (
            library.catalog.kind(&found.kind),
            library.versions.get(&found.kind),
        ) {
            (Some(kind), Some(versions)) => kind.offered(found, versions),
            _ => Vec::new(),
        }
    }

    /// The version picked in the row `key` (the newest that fits until one is picked).
    fn chosen_version(&self, key: &str, found: &Found) -> Option<&Available> {
        let offered = self.offered_versions(found);
        let index = self.upscalers.choice.get(key).copied().unwrap_or(0);
        offered.get(index).or_else(|| offered.first()).copied()
    }

    /// Rows eligible for `SwapAll`: prioritizes rows with updates or overwritten swaps (`true`),
    /// falling back to all compatible rows not yet on the newest version (`false`).
    fn batch_swap_targets(&self, game: &Game) -> (Vec<(Found, Available)>, bool) {
        let (Some(found), Some(Ok(library))) =
            (self.upscalers.found.get(&game.id), &self.upscalers.library)
        else {
            return (Vec::new(), false);
        };
        let mut updates = Vec::new();
        let mut swappable = Vec::new();
        for row in found {
            if !row.x64 {
                continue;
            }
            let (Some(kind), Some(versions)) = (
                library.catalog.kind(&row.kind),
                library.versions.get(&row.kind),
            ) else {
                continue;
            };
            let offered = kind.offered(row, versions);
            let Some(&newest) = offered.first() else {
                continue;
            };
            if let Some(update) = upscalers::update_for(kind, row, versions) {
                updates.push((row.clone(), update.clone()));
            } else if matches!(row.state, State::Replaced) {
                updates.push((row.clone(), newest.clone()));
            }
            let already_newest = matches!(
                &row.state,
                State::Swapped { version, .. } if *version == newest.version.to_string()
            );
            if !already_newest {
                swappable.push((row.clone(), newest.clone()));
            }
        }
        if !updates.is_empty() {
            (updates, true)
        } else {
            (swappable, false)
        }
    }

    /// The Upscalers tab: `[ This game | Downloaded versions ]` toggle, then the active sub-view.
    pub(crate) fn upscalers_tab(&self, game: &Game) -> El<Message> {
        let game_label = match self.upscalers.found.get(&game.id) {
            Some(found) => format!("This game ({})", found.len()),
            None => "This game".to_owned(),
        };
        let versions_label = match &self.upscalers.library {
            Some(Ok(library)) => format!(
                "Downloaded versions ({})",
                megabytes(library.total_downloaded_bytes())
            ),
            _ => "Downloaded versions".to_owned(),
        };
        let subview_bar = segmented(vec![
            (
                game_label,
                self.upscalers.view == UpscalerView::Game,
                UpscalerMessage::ViewChosen(UpscalerView::Game).into(),
            ),
            (
                versions_label,
                self.upscalers.view == UpscalerView::Versions,
                UpscalerMessage::ViewChosen(UpscalerView::Versions).into(),
            ),
        ]);
        let body = match self.upscalers.view {
            UpscalerView::Game => self.upscalers_game_view(game),
            UpscalerView::Versions => self.versions_page(),
        };
        col([subview_bar, body]).gap(theme::space::L)
    }

    /// Sub-View A (`This game`): Summary & batch toolbar card, NVIDIA override cross-notice, and
    /// spacious 2-row upscaler DLL cards.
    fn upscalers_game_view(&self, game: &Game) -> El<Message> {
        let found = self.upscalers.found.get(&game.id);
        let library = match &self.upscalers.library {
            Some(Ok(library)) => Some(library),
            _ => None,
        };
        let busy = self.mods_busy();
        let batch_working = self.upscalers.row.as_deref() == Some(BATCH_ROW)
            && matches!(self.mod_job, Some((_, ModKind::Upscaler)));
        let (batch_targets, is_updates) = self.batch_swap_targets(game);
        let restorable_count = found.map_or(0, |rows| {
            rows.iter()
                .filter(|row| !matches!(row.state, State::Game))
                .count()
        });
        let swapped_count = found.map_or(0, |rows| {
            rows.iter()
                .filter(|row| matches!(row.state, State::Swapped { .. }))
                .count()
        });
        let update_count = found.map_or(0, |rows| {
            rows.iter()
                .filter(|row| {
                    library
                        .and_then(|lib| {
                            let kind = lib.catalog.kind(&row.kind)?;
                            let versions = lib.versions.get(&row.kind)?;
                            upscalers::update_for(kind, row, versions)
                        })
                        .is_some()
                })
                .count()
        });

        let summary = match found {
            None => "Looking for upscaler DLLs in this game's folder…".to_owned(),
            Some(rows) if rows.is_empty() => {
                "No DLSS, FSR 3.1+, XeSS or Streamline DLLs found in this game's folder.".to_owned()
            }
            Some(rows) => {
                let mut parts = vec![format!(
                    "{} {} found",
                    rows.len(),
                    if rows.len() == 1 { "DLL" } else { "DLLs" }
                )];
                if swapped_count > 0 {
                    parts.push(format!("{swapped_count} swapped"));
                }
                if update_count > 0 {
                    parts.push(format!(
                        "{update_count} {} available",
                        if update_count == 1 {
                            "update"
                        } else {
                            "updates"
                        }
                    ));
                }
                parts.join(" · ")
            }
        };

        let mut actions = Vec::new();
        if batch_working {
            actions.push(working_button());
        } else if is_updates && !batch_targets.is_empty() {
            actions.push(
                busy_width(accent_button(format!("Update all ({})", batch_targets.len())))
                    .enabled(!busy)
                    .tooltip("Update all outdated or overwritten upscaler DLLs to their newest compatible versions")
                    .on_click(UpscalerMessage::SwapAll.into()),
            );
        } else if batch_targets.len() >= 2 {
            actions.push(
                busy_width(button(format!(
                    "Swap all to latest ({})",
                    batch_targets.len()
                )))
                .enabled(!busy)
                .tooltip("Swap every compatible upscaler DLL to the newest vendor version")
                .on_click(UpscalerMessage::SwapAll.into()),
            );
        }
        if restorable_count > 0 {
            actions.push(
                button("Restore all")
                    .enabled(!busy)
                    .tooltip("Put the game's original upscaler DLLs back")
                    .on_click(UpscalerMessage::RestoreAll.into()),
            );
        }
        actions.push(
            icon_button(g::INFO, "Upscalers information")
                .enabled(!self.dialog_open())
                .on_click(UpscalerMessage::ShowInfo.into()),
        );

        let mut summary_rows = vec![card_header_with(
            g::CHIP,
            theme::cyan(),
            "Upscalers",
            Some(hint(summary)),
            actions,
        )];
        let has_nvidia_overrides = self
            .mods
            .dlss_override(&game.id)
            .is_some_and(|record| !record.choice.is_empty());
        if self.nvidia_tab_shown() && has_nvidia_overrides {
            summary_rows.push(callout(
                g::NVIDIA,
                theme::green(),
                "NVIDIA driver overrides are active for this game. Driver-level DLSS DLL \
                 overrides take precedence over swapped DLLs.",
                Some(button("Open NVIDIA overrides →").on_click(Message::Tab(GameTab::Nvidia))),
            ));
        }

        let mut cards = vec![card(summary_rows)];
        if let Some(Ok(library)) = &self.upscalers.library
            && !library.failed.is_empty()
        {
            cards.push(error_card(
                g::CHIP,
                theme::cyan(),
                "Some versions could not be listed",
                library.failed.join("; "),
            ));
        }
        if let Some(Err(error)) = &self.upscalers.library {
            cards.push(error_card(
                g::CHIP,
                theme::cyan(),
                "The versions could not be read",
                error.clone(),
            ));
        }
        match found {
            None => cards.push(working("Looking for upscaler DLLs…")),
            Some(rows) if rows.is_empty() => {}
            Some(rows) => {
                cards.extend(rows.iter().map(|found| self.upscaler_card(game, found)));
            }
        }
        col(cards).gap(theme::space::L)
    }

    /// Two-row upscaler DLL card:
    /// - Row 1: Vendor icon square, name, semantic status chips, and `Restore original`.
    /// - Row 2: Relative path + folder button on the left; version dropdown + primary action right.
    fn upscaler_card(&self, game: &Game, found: &Found) -> El<Message> {
        let key = row_key(found);
        let library = match &self.upscalers.library {
            Some(Ok(library)) => Some(library),
            _ => None,
        };
        let kind = library.and_then(|library| library.catalog.kind(&found.kind));
        let name = kind.map_or(found.kind.as_str(), |kind| kind.name.as_str());
        let vendor = kind.map(Kind::gpu_vendor);
        let tint = match vendor {
            Some(GpuVendor::Nvidia) => theme::green(),
            Some(GpuVendor::Amd) => theme::red(),
            Some(GpuVendor::Intel) => theme::blue(),
            Some(GpuVendor::Other) | None => theme::slate(),
        };
        let version = found.version.as_deref().unwrap_or("unknown");
        let listed = library
            .and_then(|library| library.versions.get(&found.kind))
            .is_some_and(|versions| !versions.is_empty());
        let versions = self.offered_versions(found);
        let update = kind
            .zip(library.and_then(|library| library.versions.get(&found.kind)))
            .and_then(|(kind, versions)| upscalers::update_for(kind, found, versions))
            .map(|available| available.version.to_string());

        let mut status_chips = Vec::new();
        match &found.state {
            State::Game => {
                status_chips.push(chip(format!("Original · {version}"), theme::slate()));
            }
            State::Swapped {
                version: sdk,
                original,
            } => {
                let swapped = match &found.version {
                    Some(dll) if dll != sdk => format!("{dll} (SDK {sdk})"),
                    _ => sdk.clone(),
                };
                status_chips.push(chip(format!("Swapped · {swapped}"), theme::green()));
                if let Some(original) = original {
                    status_chips.push(hint(format!("was {original}")));
                }
            }
            State::Replaced => {
                status_chips.push(chip(
                    format!("Overwritten by game update · {version}"),
                    theme::amber(),
                ));
            }
        }
        if let Some(ver) = &update {
            status_chips.push(chip(format!("Update: {ver}"), theme::green()));
        }

        let incompat_note = if !found.x64 {
            Some("32-bit DLL: only 64-bit vendor builds are offered.".to_owned())
        } else if listed && versions.is_empty() {
            let major = found
                .game_version()
                .and_then(upscalers::Version::parse)
                .and_then(|version| version.major());
            Some(match major {
                Some(major) => {
                    format!("Only {major}.x versions are compatible, and none are listed.")
                }
                None => "Version is unknown, so compatibility cannot be verified.".to_owned(),
            })
        } else {
            None
        };

        let chosen = self
            .upscalers
            .choice
            .get(&key)
            .copied()
            .filter(|index| *index < versions.len())
            .unwrap_or(0);
        let items: Vec<String> = versions
            .iter()
            .map(|available| {
                library.map_or_else(
                    || available.version.to_string(),
                    |library| library.label(&found.kind, available),
                )
            })
            .collect();
        let has_versions = !items.is_empty();
        let busy = self.mods_busy();
        let restorable = !matches!(found.state, State::Game);

        let mut identity_lines = vec![
            row([
                text(name).text_size(theme::TEXT_SUBTITLE).bold(),
                row(status_chips).gap(theme::space::S),
            ])
            .gap(theme::space::S),
        ];
        if let Some(note) = incompat_note {
            identity_lines.push(hint(note));
        }

        let mut row1_parts = vec![
            icon_square(g::CHIP, tint, CARD_ICON_SIZE),
            col(identity_lines).gap(theme::space::XXS).fill_width(),
        ];
        if restorable {
            row1_parts.push(
                button("Restore original")
                    .enabled(!busy)
                    .name(format!("Restore the game's {name}"))
                    .tooltip("Put the game's original DLL back")
                    .on_click(UpscalerMessage::Restore(key.clone()).into()),
            );
        }
        let row1 = row(row1_parts).gap(theme::space::M);

        let picker = {
            let key = key.clone();
            let items = if has_versions {
                items
            } else if listed {
                vec!["No version fits this one".to_owned()]
            } else {
                vec!["No version listed".to_owned()]
            };
            dropdown(
                format!("upscaler:{key}"),
                items,
                Some(chosen),
                move |index| UpscalerMessage::VersionChosen(key.clone(), Some(index)).into(),
            )
            .enabled(has_versions && !busy && found.x64)
            .name(format!("Version of {name}"))
            .width(theme::SETTING_CONTROL_WIDTH)
        };
        let already = matches!(
            &found.state,
            State::Swapped { version, .. }
                if versions
                    .get(chosen)
                    .is_some_and(|available| available.version.to_string() == *version)
        );
        let working_here = self.upscalers.row.as_deref() == Some(key.as_str())
            && matches!(self.mod_job, Some((_, ModKind::Upscaler)));
        let action_label = if matches!(found.state, State::Replaced) {
            "Re-swap"
        } else if update.is_some() && !already {
            "Update"
        } else {
            "Swap"
        };
        let swap = if working_here {
            working_button()
        } else {
            busy_width(accent_button(action_label))
                .enabled(has_versions && !busy && found.x64 && !already)
                .name(format!("{action_label} {name}"))
                .tooltip(if already {
                    "This version is already in the game"
                } else {
                    "Download the selected version if needed and swap it in"
                })
                .on_click(UpscalerMessage::Swap(key).into())
        };

        let place = format!(
            "{} · {}",
            found.files.join(", "),
            shown_path(game, &found.folder)
        );
        let location = row([
            hint(place),
            icon_button(g::FOLDER, format!("Open folder for {name}"))
                .on_click(UpscalerMessage::OpenFolder(found.folder.clone()).into()),
        ])
        .gap(theme::space::XS)
        .fill_width();

        let row2 = row([location, picker, swap]).gap(theme::space::S);
        card([row1, divider(), row2])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::App;
    use gm_core::mods::ModsFile;
    use gm_core::mods::upscalers::Version;

    #[test]
    fn megabytes_and_library_labels_format_cached_and_remote_versions() {
        assert_eq!(megabytes(1), "1 MB");
        assert_eq!(megabytes(12_500_000), "13 MB");

        let library = UpscalerLibrary {
            catalog: Catalog::default(),
            versions: BTreeMap::new(),
            failed: Vec::new(),
            downloaded: vec![Downloaded {
                kind: "dlss".into(),
                version: "3.8.10".into(),
                files: vec!["nvngx_dlss.dll".into()],
                size: 45_000_000,
                dll_version: Some("3.8.10.0".into()),
            }],
        };
        assert_eq!(library.total_downloaded_bytes(), 45_000_000);
        let cached_avail = Available {
            tag: "3.8.10".into(),
            version: Version::parse("3.8.10").unwrap(),
            asset: Some(("https://example.invalid/dlss.zip".into(), 45_000_000)),
        };
        assert_eq!(
            library.label("dlss", &cached_avail),
            "3.8.10 (DLL 3.8.10.0), downloaded"
        );
        let remote_avail = Available {
            tag: "3.9.0".into(),
            version: Version::parse("3.9.0").unwrap(),
            asset: Some(("https://example.invalid/dlss.zip".into(), 50_200_000)),
        };
        assert_eq!(
            library.label("dlss", &remote_avail),
            "3.9.0, 51 MB download"
        );
    }

    #[test]
    fn stale_scan_is_ignored_and_unrelated_mod_job_keeps_active_download() {
        let ctx = Ctx::headless();
        let mut app = GameManager::for_test();
        let old_gen = app.upscalers.found.begin("steam:10".into()).unwrap();

        // Invalidate scans (e.g., after rescan or mod job), then deliver the older scan.
        app.upscalers.clear_found();
        app.update(
            UpscalerMessage::Scanned(old_gen, "steam:10".into(), Vec::new()).into(),
            &ctx,
        );
        assert!(!app.upscalers.found.contains_key("steam:10"));

        // Matching generation is accepted.
        let cur_gen = app.upscalers.found.begin("steam:10".into()).unwrap();
        app.update(
            UpscalerMessage::Scanned(cur_gen, "steam:10".into(), Vec::new()).into(),
            &ctx,
        );
        assert!(app.upscalers.found.contains_key("steam:10"));

        // An active Versions-panel download must survive an unrelated ModJobDone and its
        // cache refresh (`download_gen: None`), clearing only on its own generation completion.
        app.upscalers.download_gen = 7;
        app.upscalers.download = Some(("dlss".into(), "3.8.10".into()));
        app.update(Message::ModJobDone(Ok(ModsFile::default())), &ctx);
        assert_eq!(
            app.upscalers.download,
            Some(("dlss".into(), "3.8.10".into()))
        );
        app.update(
            UpscalerMessage::DownloadsChanged {
                download_gen: None,
                downloaded: Ok(Vec::new()),
            }
            .into(),
            &ctx,
        );
        assert_eq!(
            app.upscalers.download,
            Some(("dlss".into(), "3.8.10".into()))
        );
        app.update(
            UpscalerMessage::DownloadsChanged {
                download_gen: Some(7),
                downloaded: Ok(Vec::new()),
            }
            .into(),
            &ctx,
        );
        assert!(app.upscalers.download.is_none());
    }

    #[test]
    fn batch_swap_clears_stale_per_row_version_choices() {
        use gm_core::Store;
        use gm_core::mods::upscalers::Version;

        let ctx = Ctx::headless();
        let mut app = GameManager::for_test();
        let game = crate::test_game("steam:10", "Demo", Store::Steam);
        app.games = vec![game];
        app.selected = Some("steam:10".into());

        let folder = PathBuf::from(r"C:\Games\Demo");
        let found = Found {
            kind: "dlss".into(),
            folder,
            files: vec!["nvngx_dlss.dll".into()],
            version: Some("3.7.0".into()),
            x64: true,
            state: State::Swapped {
                version: "3.7.0".into(),
                original: Some("3.5.0".into()),
            },
        };
        let dlss_key = row_key(&found);
        let other_key = r"dlss|C:\Games\Other".to_owned();
        app.upscalers.choice.insert(dlss_key.clone(), 1);
        app.upscalers.choice.insert(other_key.clone(), 1);

        let gen_id = app.upscalers.found.begin("steam:10".into()).unwrap();
        app.update(
            UpscalerMessage::Scanned(gen_id, "steam:10".into(), vec![found]).into(),
            &ctx,
        );
        let mut versions = BTreeMap::new();
        versions.insert(
            "dlss".into(),
            vec![
                Available {
                    tag: "3.10.2".into(),
                    version: Version::parse("3.10.2").unwrap(),
                    asset: None,
                },
                Available {
                    tag: "3.9.1".into(),
                    version: Version::parse("3.9.1").unwrap(),
                    asset: None,
                },
            ],
        );
        let catalog = upscalers::catalog_from_file(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../config/upscalers.json"),
        )
        .unwrap();
        app.upscalers.library = Some(Ok(UpscalerLibrary {
            catalog,
            versions,
            failed: Vec::new(),
            downloaded: Vec::new(),
        }));

        app.update(UpscalerMessage::SwapAll.into(), &ctx);
        assert!(!app.upscalers.choice.contains_key(&dlss_key));
        assert_eq!(app.upscalers.choice.get(&other_key), Some(&1));
    }
}
