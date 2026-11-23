//! The ReShade tab's Shaders and Add-ons views (ReShade's shader packs and add-ons).
//!
//! - **Shaders** edits a `ShadersDraft`, UI-free and unit-tested: whole packs (a card each: its
//!   check, a fold header with its name, its description), or single effects of a pack
//!   (unfolding it lists them, downloading the pack first). The search is a `search_box`. Every pack can be left out, Lilium's
//!   too. Discard changes (or leaving the view) drops the draft; Deploy saves the selection and
//!   brings it to the games (`reshade::deploy`). The Profiles card (load one, Save, New), Export,
//!   Import and the custom folder (a `folder_button`) are in the column beside the list, each
//!   button at its own width.
//! - **Add-ons** lists every add-on in one card, each a `setting_row`: its name and what it does
//!   (its version once downloaded), How to use (a `link_button`) and an On/Off `switch`. Custom
//!   add-on files go in the folder its `folder_button` opens. A switch takes effect with Apply, or
//!   when the view is left (another view, tab or game, or My PC): the choice is saved and
//!   deployed like the shaders.
//! - **The panel** (`ReshadePanel`) holds a view's game and draft. `main.rs` opens it when the
//!   view shows and leaves it (`leave_reshade_view`) when anything else does. Deploy, Discard
//!   changes and Apply close it; the view then opens it again, once a Deploy has finished, so it
//!   shows what was saved. A list that fails to load sends the tab back to its ReShade view.
//!
//! **Apply to** (a `setting_row` at the top of each view): each view shows and applies either the own choice of the selected game ("Only
//! <game>", the first item and the default; `ReshadeSettings::games`), or the shared choice ("All
//! games with ReShade", leaving out the games with their own). A game without its own choice
//! shows the shared one. "Use all games' selection" drops the game's own choice and deploys the
//! shared one to it.

use crate::mods_view::ModKind;
use crate::shell::ctx::Ctx;
use crate::shell::ctx::FilePicker;
use crate::ui::el::{Align, El, col, dropdown, glyph, row, text};
use crate::ui::theme::{self, glyph as g};
use crate::ui::widgets::{
    accent_button, busy_width, button, card, card_header, check_button, divider, fold_header,
    folder_button, hint, icon_button, link_button, remove_button, search_box, setting_row,
    subtle_button, switch, text_box, working,
};
use crate::{GameManager, Message, ReshadeView};
use gm_core::mods::reshade::{self, DeployTo};
use gm_core::mods::reshade_addons::{self, Addon};
use gm_core::mods::reshade_settings::{self, Part, ReshadeSettings};
use gm_core::mods::shader_packs::{self, Catalog, Category, Pick, Selection};
use std::collections::{BTreeSet, HashMap};

/// The user's own shaders, listed like a pack.
pub(crate) const CUSTOM: &str = "__custom__";
/// The profiles column's width.
const PROFILES_WIDTH: f32 = 260.0;

/// What the Shaders panel reads from the disk.
#[derive(Clone)]
pub(crate) struct ShaderLibrary {
    pub catalog: Catalog,
    pub settings: ReshadeSettings,
    /// Each cached pack's effects (`Shaders\Bloom.fx`), by id; `CUSTOM` holds the user's own.
    pub effects: HashMap<String, Vec<String>>,
}

/// The library, read in the background (the custom folder is made, for Open Custom Folder).
/// Blocking.
pub(crate) fn load_library() -> Result<ShaderLibrary, String> {
    if let Ok(custom) = shader_packs::custom_dir() {
        for top in [shader_packs::SHADERS, shader_packs::TEXTURES] {
            let _ = std::fs::create_dir_all(custom.join(top));
        }
    }
    let catalog = shader_packs::catalog().map_err(|e| e.to_string())?;
    let settings = reshade_settings::load().map_err(|e| e.to_string())?;
    let mut effects: HashMap<String, Vec<String>> = catalog
        .packs
        .iter()
        .filter(|pack| shader_packs::is_cached(&pack.id))
        .map(|pack| (pack.id.clone(), shader_packs::effects(&pack.id)))
        .collect();
    effects.insert(CUSTOM.to_owned(), shader_packs::custom_effects());
    Ok(ShaderLibrary {
        catalog,
        settings,
        effects,
    })
}

/// What the Addons panel reads: every add-on, the user's choices, and what is cached.
#[derive(Clone)]
pub(crate) struct AddonLibrary {
    pub addons: Vec<Addon>,
    pub settings: ReshadeSettings,
    /// The cached add-ons, by id, with their version when they have one.
    pub cached: HashMap<String, Option<String>>,
}

/// The add-on list, read in the background (the custom folder is made, for its link). Blocking:
/// one web request.
pub(crate) fn load_addons() -> Result<AddonLibrary, String> {
    if let Ok(folder) = reshade_addons::custom_dir() {
        let _ = std::fs::create_dir_all(folder);
    }
    let addons = reshade_addons::list().map_err(|e| e.to_string())?;
    let settings = reshade_settings::load().map_err(|e| e.to_string())?;
    let cached = addons
        .iter()
        .filter(|addon| reshade_addons::is_cached(addon))
        .map(|addon| (addon.id.clone(), reshade_addons::version(addon)))
        .collect();
    Ok(AddonLibrary {
        addons,
        settings,
        cached,
    })
}

/// The open panel.
pub(crate) struct ReshadePanel {
    /// The game selected when the panel opened (id, name), for "Only <game>". Another game
    /// selected leaves the panel (`leave_reshade_view`), and the view opens one for it.
    pub game: Option<(String, String)>,
    /// The panel shows and applies the game's own choice, not the shared one.
    pub only_game: bool,
    pub kind: PanelKind,
}

pub(crate) enum PanelKind {
    /// Shaders; `None` while the library loads.
    Shaders(Option<ShadersDraft>),
    /// Addons: the ids switched on; `None` while the list loads.
    Addons(Option<BTreeSet<String>>),
}

impl ReshadePanel {
    /// A panel for `game` when one is selected (its own choice), else for every game.
    fn new(game: Option<(String, String)>, kind: PanelKind) -> Self {
        Self {
            only_game: game.is_some(),
            game,
            kind,
        }
    }

    /// The id of the game whose own choice the panel shows; `None` for the shared one.
    fn target(&self) -> Option<&str> {
        self.game
            .as_ref()
            .filter(|_| self.only_game)
            .map(|(id, _)| id.as_str())
    }

    fn part(&self) -> Part {
        match self.kind {
            PanelKind::Shaders(_) => Part::Shaders,
            PanelKind::Addons(_) => Part::Addons,
        }
    }

    fn shaders_draft(&mut self) -> Option<&mut ShadersDraft> {
        match &mut self.kind {
            PanelKind::Shaders(Some(draft)) => Some(draft),
            _ => None,
        }
    }
}

/// The shader selection the panel shows for `target` (a game's id, else the shared one).
fn shown_shaders(library: &ShaderLibrary, target: Option<&str>) -> Selection {
    match target {
        Some(id) => library.settings.shaders_for(id, &library.catalog),
        None => library.settings.selection(&library.catalog),
    }
}

/// The add-ons the panel shows switched on for `target`.
fn shown_addons(settings: &ReshadeSettings, target: Option<&str>) -> BTreeSet<String> {
    target
        .map_or(settings.addons.as_slice(), |id| settings.addons_for(id))
        .iter()
        .cloned()
        .collect()
}

/// The shaders being chosen.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ShadersDraft {
    pub selection: Selection,
    pub search: String,
    /// The packs whose effects are listed (`CUSTOM` too).
    pub expanded: BTreeSet<String>,
    /// The profile being renamed, and the name typed so far.
    pub renaming: Option<(String, String)>,
    /// What Export or Import did, shown under the profiles.
    pub note: Option<String>,
}

impl ShadersDraft {
    pub(crate) fn new(selection: Selection) -> Self {
        Self {
            selection,
            ..Self::default()
        }
    }

    fn pick(&self, id: &str) -> Option<&Pick> {
        if id == CUSTOM {
            self.selection.custom.as_ref()
        } else {
            self.selection.packs.get(id)
        }
    }

    fn set(&mut self, id: &str, pick: Option<Pick>) {
        if id == CUSTOM {
            self.selection.custom = pick;
        } else if let Some(pick) = pick {
            self.selection.packs.insert(id.to_owned(), pick);
        } else {
            self.selection.packs.remove(id);
        }
    }

    /// A pack's box: on, off, or `None` when some of its `effects` are picked.
    pub(crate) fn state(&self, id: &str, effects: &[String]) -> Option<bool> {
        match self.pick(id) {
            None => Some(false),
            Some(Pick { files: None }) => Some(true),
            Some(Pick { files: Some(files) }) => {
                let all = !effects.is_empty()
                    && effects
                        .iter()
                        .all(|effect| files.iter().any(|file| file.eq_ignore_ascii_case(effect)));
                all.then_some(true)
            }
        }
    }

    pub(crate) fn check_pack(&mut self, id: &str, on: bool) {
        self.set(id, on.then(Pick::default));
    }

    /// Whether the effect `file` of the pack is picked.
    pub(crate) fn takes(&self, id: &str, file: &str) -> bool {
        self.pick(id).is_some_and(|pick| pick.takes(file))
    }

    /// Picks or leaves out one of a pack's `effects`. All of them picked is the whole pack; none
    /// leaves the pack out.
    pub(crate) fn check_effect(&mut self, id: &str, file: &str, on: bool, effects: &[String]) {
        let mut files: Vec<String> = match self.pick(id) {
            None => Vec::new(),
            Some(Pick { files: None }) => effects.to_vec(),
            Some(Pick { files: Some(files) }) => files.clone(),
        };
        files.retain(|picked| !picked.eq_ignore_ascii_case(file));
        if on {
            files.push(file.to_owned());
        }
        let all = !effects.is_empty()
            && effects.iter().all(|effect| {
                files
                    .iter()
                    .any(|picked| picked.eq_ignore_ascii_case(effect))
            });
        let pick = if files.is_empty() {
            None
        } else if all {
            Some(Pick::default())
        } else {
            files.sort();
            Some(Pick { files: Some(files) })
        };
        self.set(id, pick);
    }

    pub(crate) fn deselect_all(&mut self) {
        self.selection.packs.clear();
        self.selection.custom = None;
    }
}

/// Whether `text` contains the search, ignoring case.
fn matches(text: &str, search: &str) -> bool {
    text.to_lowercase().contains(&search.to_lowercase())
}

/// An effect's name as listed (`Bloom.fx` for `Shaders\Bloom.fx`).
fn effect_name(file: &str) -> &str {
    file.trim_prefix(r"Shaders\")
}

impl GameManager {
    /// Leaves the Shaders or Add-ons view: a changed add-on choice is saved and deployed, as
    /// Apply does; a shader draft is dropped, as Discard changes does.
    pub(crate) fn leave_reshade_view(&mut self, context: &Ctx<Message>) {
        let addons = match &self.reshade_panel {
            Some(panel) => matches!(panel.kind, PanelKind::Addons(_)),
            None => return,
        };
        if addons {
            self.apply_addons(context);
        } else {
            self.reshade_panel_gen += 1;
            self.reshade_panel = None;
        }
    }

    /// Opens the Shaders (`shaders`) or Addons (`addons`) view's panel for the selected game, and
    /// reads what it lists.
    pub(crate) fn open_reshade_panel(&mut self, key: &str, context: &Ctx<Message>) {
        let game = self
            .selected_game()
            .map(|game| (game.id.clone(), game.name.clone()));
        self.reshade_panel_gen += 1;
        let generation = self.reshade_panel_gen;
        match key {
            "shaders" => {
                self.reshade_panel = Some(ReshadePanel::new(game, PanelKind::Shaders(None)));
                context.spawn_background(move || {
                    Message::ShaderLibraryLoaded(generation, load_library())
                });
            }
            "addons" => {
                self.reshade_panel = Some(ReshadePanel::new(game, PanelKind::Addons(None)));
                context.spawn_background(move || {
                    Message::AddonLibraryLoaded(generation, load_addons())
                });
            }
            _ => {}
        }
    }

    /// "Apply to" and "Use all games' selection", in either panel.
    pub(crate) fn handle_target(&mut self, message: Message, context: &Ctx<Message>) {
        match message {
            Message::ReshadeTargetChosen(Some(index)) => {
                let Some(panel) = &mut self.reshade_panel else {
                    return;
                };
                // With a game selected, its item is first.
                panel.only_game = index == 0 && panel.game.is_some();
                let target = panel.target().map(str::to_owned);
                match &mut panel.kind {
                    PanelKind::Shaders(Some(draft)) => {
                        if let Some(Ok(library)) = &self.shader_library {
                            draft.selection = shown_shaders(library, target.as_deref());
                        }
                    }
                    PanelKind::Addons(Some(enabled)) => {
                        if let Some(Ok(library)) = &self.addon_library {
                            *enabled = shown_addons(&library.settings, target.as_deref());
                        }
                    }
                    _ => {}
                }
            }
            Message::UseSharedChoice => {
                let Some(panel) = &self.reshade_panel else {
                    return;
                };
                let Some(id) = panel.target().map(str::to_owned) else {
                    return;
                };
                let settings = match panel.part() {
                    Part::Shaders => self
                        .shader_library
                        .as_ref()
                        .and_then(|library| Some(&library.as_ref().ok()?.settings)),
                    Part::Addons => self
                        .addon_library
                        .as_ref()
                        .and_then(|library| Some(&library.as_ref().ok()?.settings)),
                };
                let Some(mut settings) = settings.cloned() else {
                    return;
                };
                match panel.part() {
                    Part::Shaders => settings.set_own_shaders(&id, None),
                    Part::Addons => settings.set_own_addons(&id, None),
                }
                self.save_and_deploy(settings, DeployTo::Game(id), context);
            }
            _ => {}
        }
    }

    /// Closes the panel, then saves `settings` and deploys them to `to` in the background. Both
    /// panels' copies of the settings take them, so neither brings back an older choice.
    pub(crate) fn save_and_deploy(
        &mut self,
        settings: ReshadeSettings,
        to: DeployTo,
        context: &Ctx<Message>,
    ) {
        if let Some(Ok(library)) = &mut self.shader_library {
            library.settings = settings.clone();
        }
        if let Some(Ok(library)) = &mut self.addon_library {
            library.settings = settings.clone();
        }
        self.reshade_panel_gen += 1;
        self.reshade_panel = None;
        let id = match &to {
            DeployTo::Game(id) => id.clone(),
            DeployTo::Sharing(_) => String::new(),
        };
        // Another job runs (e.g. leaving the Add-ons view while an install runs): hold the one
        // pending deploy until `ModJobDone` (the UI keeps the panel closed until it finishes).
        if !self.begin_mod_job(&id, ModKind::Deploy) {
            self.queued_deploy = Some((settings, to));
            return;
        }
        let games = self.games.clone();
        context.spawn_background(move || {
            let done =
                reshade_settings::save(&settings).and_then(|()| reshade::deploy(&games, &to));
            Message::ModJobDone(done.map_err(|e| e.to_string()))
        });
    }

    /// The Addons panel's messages.
    pub(crate) fn handle_addons(&mut self, message: Message, context: &Ctx<Message>) {
        match message {
            Message::AddonLibraryLoaded(generation, loaded) => {
                if generation != self.reshade_panel_gen {
                    context.quiet();
                    return;
                }
                match (&loaded, &mut self.reshade_panel) {
                    (Ok(library), Some(panel)) if matches!(panel.kind, PanelKind::Addons(None)) => {
                        panel.kind = PanelKind::Addons(Some(shown_addons(
                            &library.settings,
                            panel.target(),
                        )));
                    }
                    (Err(error), _) => {
                        self.error = Some(format!("ReShade add-ons: {error}"));
                        self.reshade_panel_gen += 1;
                        self.reshade_panel = None;
                        // Not opened again until asked.
                        self.reshade_view = ReshadeView::Install;
                    }
                    _ => {}
                }
                self.addon_library = Some(loaded);
            }
            Message::AddonSwitched(id, on) => {
                if let Some(ReshadePanel {
                    kind: PanelKind::Addons(Some(enabled)),
                    ..
                }) = &mut self.reshade_panel
                {
                    if on {
                        enabled.insert(id);
                    } else {
                        enabled.remove(&id);
                    }
                }
            }
            Message::OpenAddonFolder => {
                self.error = reshade_addons::custom_dir()
                    .and_then(|folder| gm_core::open_folder(&folder, None))
                    .err()
                    .map(|e| e.to_string());
            }
            Message::CloseAddons => self.apply_addons(context),
            _ => {}
        }
    }

    /// Closes the Addons panel; a changed choice is saved and deployed to the games it applies to.
    fn apply_addons(&mut self, context: &Ctx<Message>) {
        self.reshade_panel_gen += 1;
        let panel = self.reshade_panel.take();
        let (Some(panel), Some(Ok(library))) = (panel, &self.addon_library) else {
            return;
        };
        let target = panel.target().map(str::to_owned);
        let PanelKind::Addons(Some(enabled)) = panel.kind else {
            return;
        };
        if enabled == shown_addons(&library.settings, target.as_deref()) {
            return;
        }
        let mut settings = library.settings.clone();
        let chosen: Vec<String> = enabled.into_iter().collect();
        let to = match target {
            Some(id) => {
                settings.set_own_addons(&id, Some(chosen));
                DeployTo::Game(id)
            }
            None => {
                settings.addons = chosen;
                DeployTo::Sharing(Part::Addons)
            }
        };
        self.save_and_deploy(settings, to, context);
    }

    /// The Shaders panel's messages.
    pub(crate) fn handle_shaders(&mut self, message: Message, context: &Ctx<Message>) {
        let library = self
            .shader_library
            .as_ref()
            .and_then(|library| library.as_ref().ok());
        let draft = self
            .reshade_panel
            .as_mut()
            .and_then(ReshadePanel::shaders_draft);
        match message {
            Message::ShaderLibraryLoaded(generation, loaded) => {
                if generation != self.reshade_panel_gen {
                    context.quiet();
                    return;
                }
                if let (Ok(library), Some(panel)) = (&loaded, &mut self.reshade_panel)
                    && matches!(panel.kind, PanelKind::Shaders(None))
                {
                    panel.kind = PanelKind::Shaders(Some(ShadersDraft::new(shown_shaders(
                        library,
                        panel.target(),
                    ))));
                }
                if let Err(error) = &loaded {
                    self.error = Some(format!("ReShade shaders: {error}"));
                    self.reshade_panel_gen += 1;
                    self.reshade_panel = None;
                    // Not opened again until asked.
                    self.reshade_view = ReshadeView::Install;
                }
                self.shader_library = Some(loaded);
            }
            Message::ShaderPackChecked(id, Some(on)) => {
                if let Some(draft) = draft {
                    draft.check_pack(&id, on);
                }
            }
            Message::ShaderEffectChecked(id, file, Some(on)) => {
                let effects = library
                    .and_then(|library| library.effects.get(&id))
                    .cloned()
                    .unwrap_or_default();
                if let Some(draft) = draft {
                    draft.check_effect(&id, &file, on, &effects);
                }
            }
            Message::ShaderPackExpanded(id) => {
                let Some(draft) = draft else {
                    return;
                };
                if !draft.expanded.remove(&id) {
                    draft.expanded.insert(id.clone());
                    self.download_pack(&id, context);
                }
            }
            Message::ShaderExpandAll => {
                let Some(library) = library else {
                    return;
                };
                let mut ids: Vec<String> = library
                    .catalog
                    .packs
                    .iter()
                    .map(|pack| pack.id.clone())
                    .collect();
                ids.push(CUSTOM.to_owned());
                let Some(draft) = draft else {
                    return;
                };
                if ids.iter().all(|id| draft.expanded.contains(id)) {
                    draft.expanded.clear();
                } else {
                    draft.expanded.extend(ids.iter().cloned());
                    for id in &ids {
                        self.download_pack(id, context);
                    }
                }
            }
            Message::ShaderDeselectAll => {
                if let Some(draft) = draft {
                    draft.deselect_all();
                }
            }
            Message::ShaderSearch(text) => {
                if let Some(draft) = draft {
                    draft.search = text;
                }
            }
            Message::ShaderPackDownloaded(id, effects) => {
                self.packs_downloading.remove(&id);
                match effects {
                    Ok(effects) => {
                        self.pack_errors.remove(&id);
                        if let Some(Ok(library)) = &mut self.shader_library {
                            library.effects.insert(id, effects);
                        }
                    }
                    Err(error) => {
                        self.pack_errors.insert(id, error);
                    }
                }
            }
            Message::ProfileLoad(name) => {
                let shaders = library.and_then(|library| {
                    library
                        .settings
                        .profiles
                        .iter()
                        .find(|profile| profile.name == name)
                        .map(|profile| profile.shaders.clone())
                });
                if let (Some(draft), Some(shaders)) = (draft, shaders) {
                    draft.selection = shaders;
                    self.change_profiles(context, |settings, _| settings.profile = Some(name));
                }
            }
            Message::ProfileRename(name) => {
                if let Some(draft) = draft {
                    draft.renaming = (!name.is_empty()).then(|| (name.clone(), name));
                }
            }
            Message::ProfileRenameText(text) => {
                if let Some(draft) = draft
                    && let Some((_, typed)) = &mut draft.renaming
                {
                    *typed = text;
                }
            }
            Message::ProfileRenamed => {
                let Some((old, new)) = draft.and_then(|draft| draft.renaming.take()) else {
                    return;
                };
                self.change_profiles(context, move |settings, draft| {
                    if !settings.rename_profile(&old, &new) {
                        draft.note = Some(format!(
                            "\u{201c}{}\u{201d} cannot be a profile's name: it is blank or taken.",
                            new.trim()
                        ));
                    }
                });
            }
            Message::ProfileDelete(name) => {
                self.change_profiles(context, |settings, _| settings.delete_profile(&name));
            }
            Message::ProfileSave => {
                self.change_profiles(context, |settings, draft| {
                    settings.save_profile(draft.selection.clone());
                });
            }
            Message::ProfileNew => {
                self.change_profiles(context, |settings, draft| {
                    settings.new_profile(draft.selection.clone());
                });
            }
            Message::ProfilesSaved(Err(error)) => self.error = Some(error),
            Message::ProfilesSaved(Ok(())) => {}
            Message::ExportShaders => {
                let (Some(draft), Some(library)) = (draft, library) else {
                    return;
                };
                draft.note = Some("Zipping the selected shaders…".to_owned());
                let (catalog, selection) = (library.catalog.clone(), draft.selection.clone());
                context.spawn_background(move || {
                    let done =
                        shader_packs::export(&catalog, &selection).and_then(|(zip, failed)| {
                            gm_core::clipboard::put_file(&zip)?;
                            Ok((zip, failed))
                        });
                    Message::ShadersExported(done.map_err(|e| e.to_string()))
                });
            }
            Message::ShadersExported(done) => {
                if let Some(draft) = draft {
                    draft.note = Some(match done {
                        Ok((zip, failed)) if failed.is_empty() => format!(
                            "{} is on the clipboard: paste it into Discord or a folder to share.",
                            zip.file_name()
                                .map_or_default(|name| name.to_string_lossy())
                        ),
                        Ok((_, failed)) => format!(
                            "The ZIP is on the clipboard, without what could not be downloaded:\n{}",
                            failed.join("\n")
                        ),
                        Err(error) => format!("Export failed: {error}"),
                    });
                }
            }
            Message::ImportShaders => {
                self.picking = true;
                FilePicker::new()
                    .title("Choose a ZIP of ReShade shaders to import")
                    .filter_extensions("ZIP archives", ["zip"])
                    .request(context, |picked| {
                        Message::ImportPicked(
                            picked.map_err(|e| format!("could not choose a file: {e}")),
                        )
                    });
            }
            Message::ImportPicked(picked) => {
                self.picking = false;
                match picked {
                    Ok(Some(zip)) => {
                        if let Some(draft) = draft {
                            draft.note = Some("Importing…".to_owned());
                        }
                        context.spawn_background(move || {
                            let done = shader_packs::import(&zip)
                                .map(|count| (count, shader_packs::custom_effects()));
                            Message::ShadersImported(done.map_err(|e| e.to_string()))
                        });
                    }
                    Ok(None) => {}
                    Err(error) => self.error = Some(error),
                }
            }
            Message::ShadersImported(done) => {
                let note = match done {
                    Ok((count, effects)) => {
                        if let Some(Ok(library)) = &mut self.shader_library {
                            library.effects.insert(CUSTOM.to_owned(), effects);
                        }
                        format!("Imported {count} files into Custom Shaders.")
                    }
                    Err(error) => format!("Import failed: {error}"),
                };
                if let Some(draft) = self
                    .reshade_panel
                    .as_mut()
                    .and_then(ReshadePanel::shaders_draft)
                {
                    draft.note = Some(note);
                }
            }
            Message::OpenCustomFolder => {
                self.error = shader_packs::custom_dir()
                    .and_then(|folder| gm_core::open_folder(&folder, None))
                    .err()
                    .map(|e| e.to_string());
            }
            Message::DeployShaders => self.deploy_shaders(context),
            // Escape on the Addons panel closes it like its Close button: the switches apply.
            Message::CloseReshadePanel
                if self
                    .reshade_panel
                    .as_ref()
                    .is_some_and(|panel| panel.part() == Part::Addons) =>
            {
                self.apply_addons(context);
            }
            Message::CloseReshadePanel => {
                self.reshade_panel_gen += 1;
                self.reshade_panel = None;
            }
            _ => {}
        }
    }

    /// Changes the profiles (in the library's settings, with the draft at hand) and saves them in
    /// the background. The shader selection saved stays the deployed one until Deploy.
    fn change_profiles(
        &mut self,
        context: &Ctx<Message>,
        change: impl FnOnce(&mut ReshadeSettings, &mut ShadersDraft),
    ) {
        let (Some(draft), Some(Ok(library))) = (
            self.reshade_panel
                .as_mut()
                .and_then(ReshadePanel::shaders_draft),
            &mut self.shader_library,
        ) else {
            return;
        };
        change(&mut library.settings, draft);
        let profiles = library.settings.profiles.clone();
        let profile = library.settings.profile.clone();
        context.spawn_background(move || {
            let saved = reshade_settings::update(|settings| {
                settings.profiles = profiles;
                settings.profile = profile;
            })
            .map(|_| ())
            .map_err(|e| e.to_string());
            Message::ProfilesSaved(saved)
        });
    }

    /// Downloads a pack that is not cached, to list its effects.
    fn download_pack(&mut self, id: &str, context: &Ctx<Message>) {
        let Some(Ok(library)) = &self.shader_library else {
            return;
        };
        if id == CUSTOM || library.effects.contains_key(id) || self.packs_downloading.contains(id) {
            return;
        }
        let catalog = library.catalog.clone();
        let id = id.to_owned();
        self.packs_downloading.insert(id.clone());
        context.spawn_background(move || {
            let effects = catalog
                .pack(&id)
                .ok_or_else(|| format!("{id} is not in the pack list"))
                .and_then(|pack| {
                    shader_packs::ensure(&catalog, pack, false).map_err(|e| e.to_string())
                })
                .map(|_| shader_packs::effects(&id));
            Message::ShaderPackDownloaded(id, effects)
        });
    }

    /// Saves the selection (the shared one, or the game's own) and deploys it to the games it
    /// applies to.
    fn deploy_shaders(&mut self, context: &Ctx<Message>) {
        let (Some(panel), Some(Ok(library))) = (&self.reshade_panel, &self.shader_library) else {
            return;
        };
        let PanelKind::Shaders(Some(draft)) = &panel.kind else {
            return;
        };
        let mut settings = library.settings.clone();
        let selection = draft.selection.clone();
        let to = match panel.target() {
            Some(id) => {
                settings.set_own_shaders(id, Some(selection));
                DeployTo::Game(id.to_owned())
            }
            None => {
                settings.shaders = Some(selection);
                DeployTo::Sharing(Part::Shaders)
            }
        };
        self.save_and_deploy(settings, to, context);
    }
}

impl GameManager {
    /// The Shaders or Add-ons view, while its panel is open.
    pub(crate) fn reshade_page(&self) -> Option<El<Message>> {
        let panel = self.reshade_panel.as_ref()?;
        Some(match &panel.kind {
            PanelKind::Shaders(draft) => self.shaders_page(panel, draft.as_ref()),
            PanelKind::Addons(enabled) => self.addons_page(panel, enabled.as_ref()),
        })
    }

    /// "Apply to", and under it what applying does: for every game with ReShade (but those with
    /// their own choice), or for the selected game alone (with "Use all games' …" when it has its
    /// own). The view's name is the pill above it.
    fn target_header(
        &self,
        panel: &ReshadePanel,
        settings: Option<&ReshadeSettings>,
    ) -> El<Message> {
        // "Only <game>" first, as the default.
        let mut items = Vec::new();
        if let Some((_, name)) = &panel.game {
            items.push(format!("Only {name}"));
        }
        items.push("All games with ReShade".to_owned());
        let selected = usize::from(panel.game.is_some() && !panel.only_game);
        let apply_to = dropdown("reshade:apply-to", items, Some(selected), |i| {
            Message::ReshadeTargetChosen(Some(i))
        })
        .enabled(panel.game.is_some() && settings.is_some())
        .name("Apply to")
        .width(theme::SETTING_CONTROL_WIDTH);
        let mut rows = vec![setting_row(
            "Apply to",
            "Every game with ReShade, or the selected game alone",
            Some(apply_to),
        )];
        if let Some(settings) = settings {
            rows.push(self.target_line(panel, settings));
        }
        col(rows).gap(theme::space::S)
    }

    /// What applying the page's choice does, for its target.
    fn target_line(&self, panel: &ReshadePanel, settings: &ReshadeSettings) -> El<Message> {
        let part = panel.part();
        let has_reshade = |id: &str| {
            self.mods
                .reshade(id)
                .is_some_and(|state| state.installed.is_some())
        };
        // What applying is called at the start of a sentence, and inside one.
        let (what, applying, applying_inside) = match part {
            Part::Shaders => ("selection", "Deploy", "Deploy"),
            Part::Addons => ("add-ons", "Apply", "Apply"),
        };
        let (line, use_shared) = match (panel.target(), &panel.game) {
            (Some(id), Some((_, name))) => {
                let own = settings.has_own(id, part);
                let line = match (has_reshade(id), own) {
                    (false, _) => format!(
                        "ReShade is not installed in {name}: {applying_inside} saves its own \
                         {what} for its install."
                    ),
                    (true, true) => {
                        format!("{name} has its own {what}, which {applying_inside} updates.")
                    }
                    (true, false) => format!(
                        "{applying} gives {name} its own {what}, which deploying to all games then \
                         leaves alone."
                    ),
                };
                (line, own)
            }
            _ => {
                let own = settings
                    .games
                    .keys()
                    .filter(|id| has_reshade(id) && settings.has_own(id, part))
                    .count();
                let except = match own {
                    0 => String::new(),
                    1 => format!(", except the one with its own {what}"),
                    n => format!(", except the {n} with their own {what}"),
                };
                let line = match part {
                    Part::Shaders => {
                        format!("Deploy puts this selection into every game with ReShade{except}.")
                    }
                    Part::Addons => format!(
                        "Apply, or leaving Add-ons, puts the add-ons switched on next to the \
                         program of every game with ReShade{except}."
                    ),
                };
                (line, false)
            }
        };
        let line = match part {
            Part::Shaders => line,
            Part::Addons => format!("{line} Games with the No Addons build get none."),
        };
        let mut parts = vec![hint(line).fill_width()];
        if use_shared {
            let label = match part {
                Part::Shaders => "Use all games' selection",
                Part::Addons => "Use all games' add-ons",
            };
            parts.push(
                button(label)
                    .tooltip("Drop this game's own choice and deploy the one all games share")
                    .on_click(Message::UseSharedChoice),
            );
        }
        row(parts).gap(theme::space::M)
    }

    /// The Add-ons view: the custom folder's link, a card per add-on, and Apply.
    fn addons_page(&self, panel: &ReshadePanel, enabled: Option<&BTreeSet<String>>) -> El<Message> {
        let library = self
            .addon_library
            .as_ref()
            .and_then(|library| library.as_ref().ok());
        let settings = library
            .filter(|_| enabled.is_some())
            .map(|library| &library.settings);
        let mut rows = vec![
            self.target_header(panel, settings),
            row([folder_button("Open custom folder")
                .name("Place custom add-on files here")
                .tooltip("Place custom .addon64/.addon32 files here")
                .on_click(Message::OpenAddonFolder)]),
        ];
        match (enabled, library) {
            (Some(enabled), Some(library)) => {
                let mut lines = vec![card_header(
                    g::PUZZLE,
                    theme::violet(),
                    "Add-ons",
                    "ReShade's add-ons: switched on, they go next to ReShade.",
                )];
                lines.extend(
                    library
                        .addons
                        .iter()
                        .map(|addon| addon_row(addon, enabled.contains(&addon.id), library)),
                );
                rows.push(card(lines));
            }
            _ => rows.push(working("Reading the add-on list…")),
        }
        rows.push(
            row([busy_width(accent_button("Apply"))
                .enabled(enabled.is_some())
                .tooltip("Save the add-ons switched on and put them next to ReShade")
                .on_click(Message::CloseAddons)])
            .justify(Align::End),
        );
        col(rows).gap(theme::space::L)
    }

    /// The Shaders view: the list of packs beside the profiles, then Deploy and Discard changes.
    fn shaders_page(&self, panel: &ReshadePanel, draft: Option<&ShadersDraft>) -> El<Message> {
        let library = self
            .shader_library
            .as_ref()
            .and_then(|library| library.as_ref().ok());
        let settings = library
            .filter(|_| draft.is_some())
            .map(|library| &library.settings);
        let header = self.target_header(panel, settings);
        let body = match (draft, library) {
            (Some(draft), Some(library)) => row([
                self.shader_list(draft, library)
                    .fill_width()
                    .valign(Align::Start),
                profiles_column(draft, library)
                    .width(PROFILES_WIDTH)
                    .valign(Align::Start),
            ])
            .gap(theme::space::XL),
            _ => working("Reading the shader packs…"),
        };
        let deploy_tip = match &panel.game {
            Some((_, name)) if panel.only_game => {
                format!("Save the selection as {name}'s own and put it into {name}")
            }
            _ => "Save the selection and put it into every game with ReShade that has no \
                  selection of its own"
                .to_owned(),
        };
        let buttons = row([
            busy_width(accent_button("Deploy"))
                .enabled(draft.is_some())
                .tooltip(deploy_tip)
                .on_click(Message::DeployShaders),
            busy_width(button("Discard changes"))
                .enabled(draft.is_some())
                .tooltip("Go back to the saved selection")
                .on_click(Message::CloseReshadePanel),
        ])
        .gap(theme::space::S)
        .justify(Align::End);
        col([header, body, buttons]).gap(theme::space::L)
    }

    /// The toolbar and the packs by category.
    fn shader_list(&self, draft: &ShadersDraft, library: &ShaderLibrary) -> El<Message> {
        let all_ids = library.catalog.packs.len() + 1;
        let expand_label = if draft.expanded.len() >= all_ids {
            "Collapse all"
        } else {
            "Expand all"
        };
        let toolbar = row([
            button(expand_label).on_click(Message::ShaderExpandAll),
            button("Deselect all").on_click(Message::ShaderDeselectAll),
            search_box(
                "shaders:search",
                draft.search.as_str(),
                "Search packs or shaders…",
                "Search packs or shaders",
                Message::ShaderSearch,
                Message::ShaderSearch(draft.search.clone()),
                Message::ShaderSearch(String::new()),
            )
            .fill_width(),
        ])
        .gap(theme::space::S);

        let mut rows: Vec<El<Message>> = vec![toolbar];
        for category in [Category::Essential, Category::Recommended] {
            self.category_rows(&mut rows, category, draft, library);
        }
        // The user's own shaders sit between Recommended and Extra.
        let custom = library.effects.get(CUSTOM).cloned().unwrap_or_default();
        let custom_shown = draft.search.is_empty()
            || matches("General", &draft.search)
            || custom.iter().any(|file| matches(file, &draft.search));
        if custom_shown {
            rows.push(section_heading("Custom Shaders"));
            rows.push(self.pack_row(
                CUSTOM,
                "General",
                "Your own shaders, in Game Manager's custom folder",
                &custom,
                true,
                draft,
            ));
        }
        self.category_rows(&mut rows, Category::Extra, draft, library);
        if rows.len() == 1 {
            rows.push(hint("No pack or shader matches the search."));
        }
        col(rows).gap(theme::space::S)
    }

    /// A category's heading and the packs in it that match the search, by name.
    fn category_rows(
        &self,
        rows: &mut Vec<El<Message>>,
        category: Category,
        draft: &ShadersDraft,
        library: &ShaderLibrary,
    ) {
        let mut packs: Vec<_> = library
            .catalog
            .packs
            .iter()
            .filter(|pack| pack.category == category)
            .filter(|pack| {
                let effects = library.effects.get(&pack.id).map_or_default(Vec::as_slice);
                draft.search.is_empty()
                    || matches(&pack.name, &draft.search)
                    || matches(&pack.description, &draft.search)
                    || effects.iter().any(|file| matches(file, &draft.search))
            })
            .collect();
        if packs.is_empty() {
            return;
        }
        packs.sort_by_key(|pack| pack.name.to_lowercase());
        rows.push(section_heading(category.label()));
        for pack in packs {
            let effects = library.effects.get(&pack.id).cloned();
            let cached = effects.is_some();
            rows.push(self.pack_row(
                &pack.id,
                &pack.name,
                &pack.description,
                &effects.unwrap_or_default(),
                cached,
                draft,
            ));
        }
    }

    /// One pack: its box, name, ✓ when cached, ▶ for its effects, and its description; when
    /// expanded, its effects with their own boxes.
    fn pack_row(
        &self,
        id: &str,
        name: &str,
        description: &str,
        effects: &[String],
        cached: bool,
        draft: &ShadersDraft,
    ) -> El<Message> {
        let state = draft.state(id, effects);
        let expanded = draft.expanded.contains(id)
            || (!draft.search.is_empty()
                && effects.iter().any(|file| matches(file, &draft.search)));
        let downloading = self.packs_downloading.contains(id);
        let check = check_button(
            state,
            name,
            Message::ShaderPackChecked(id.to_owned(), Some(state != Some(true))),
        )
        .valign(Align::Start);
        let mut detail = Vec::new();
        if cached && id != CUSTOM {
            detail.push(
                glyph(g::CHECK, 12.0)
                    .color(theme::green())
                    .tooltip("Downloaded"),
            );
        }
        if downloading {
            detail.push(working("Downloading…"));
        }
        let header = fold_header(
            expanded,
            text(name).text_size(theme::TEXT_SUBTITLE).weight(600),
            Some(row(detail).gap(theme::space::S)),
            Message::ShaderPackExpanded(id.to_owned()),
        )
        .name(format!("Effects of {name}"));
        let mut lines = vec![header, hint(description)];
        if expanded {
            let shown: Vec<&String> = effects
                .iter()
                .filter(|file| {
                    draft.search.is_empty()
                        || matches(file, &draft.search)
                        || matches(name, &draft.search)
                })
                .collect();
            if let Some(error) = self.pack_errors.get(id) {
                lines.push(hint(format!("Could not download it: {error}")));
            } else if downloading || (!cached && id != CUSTOM) {
                lines.push(working("Downloading the pack to list its shaders…"));
            } else if shown.is_empty() {
                lines.push(hint(if id == CUSTOM {
                    "No shaders in the custom folder yet."
                } else {
                    "This pack has no effects."
                }));
            }
            let boxes: Vec<El<Message>> = shown
                .into_iter()
                .map(|file| {
                    crate::ui::widgets::checkbox(
                        effect_name(file),
                        draft.takes(id, file),
                        Message::ShaderEffectChecked(
                            id.to_owned(),
                            file.clone(),
                            Some(!draft.takes(id, file)),
                        ),
                    )
                })
                .collect();
            if !boxes.is_empty() {
                lines.push(col(boxes).gap(0.0));
            }
        }
        card([row([check, col(lines).gap(theme::space::XS).fill_width()]).gap(theme::space::S)])
    }
}

/// A category's heading in the shader list, as every section is labelled.
fn section_heading(label: &str) -> El<Message> {
    crate::ui::widgets::section_label(label).padding(crate::ui::el::Edges::new(
        0.0,
        theme::space::M,
        0.0,
        theme::space::XXS,
    ))
}

/// Profiles (each with ✎ and ✕; Save, New), Export and Import, and Open custom folder.
fn profiles_column(draft: &ShadersDraft, library: &ShaderLibrary) -> El<Message> {
    // Buttons at their own width, never stretched across the column.
    let action = |icon: &str, label: &str, message: Message| {
        crate::ui::widgets::icon_text_button(icon, label).on_click(message)
    };
    let mut rows: Vec<El<Message>> = vec![card_header(
        g::SAVE,
        theme::blue(),
        "Profiles",
        "Selections kept by name",
    )];
    let current = library.settings.profile.as_deref();
    if library.settings.profiles.is_empty() {
        rows.push(hint("No profiles yet: Save keeps the selection as one."));
    }
    for profile in &library.settings.profiles {
        let name = profile.name.clone();
        let line = match &draft.renaming {
            Some((old, typed)) if *old == profile.name => row([
                text_box(
                    "profile:rename",
                    typed.as_str(),
                    "",
                    format!("New name for {name}"),
                    Message::ProfileRenameText,
                )
                .fill_width(),
                icon_button(g::CHECK, "Rename").on_click(Message::ProfileRenamed),
                icon_button(g::CLOSE, "Keep the name")
                    .on_click(Message::ProfileRename(String::new())),
            ])
            .gap(theme::space::XS),
            _ => {
                // The current profile is ticked.
                let tick = if current == Some(profile.name.as_str()) {
                    g::CHECK
                } else {
                    ""
                };
                row([
                    subtle_button(tick, name.as_str())
                        .name(format!("Load {name}"))
                        .tooltip("Use this profile's selection")
                        .on_click(Message::ProfileLoad(name.clone()))
                        .fill_width(),
                    icon_button(g::EDIT, format!("Rename {name}"))
                        .on_click(Message::ProfileRename(name.clone())),
                    remove_button(format!("Delete {name}")).on_click(Message::AskFirst(
                        crate::mods_view::Confirm {
                            title: format!("Delete the profile {name}?"),
                            text: "The profile and the selection it keeps are deleted. The \
                                   shaders themselves stay where they are."
                                .to_owned(),
                            action: "Delete",
                            then: Box::new(Message::ProfileDelete(name.clone())),
                        },
                    )),
                ])
                .gap(theme::space::XXS)
            }
        };
        rows.push(line);
    }
    rows.extend([
        row([
            action(g::SAVE, "Save", Message::ProfileSave).tooltip(
                "Save the selection into the current profile (a new one when there is none)",
            ),
            action(g::ADD, "New", Message::ProfileNew)
                .tooltip("Save the selection as a new profile"),
        ])
        .gap(theme::space::S),
        divider(),
        row([
            action(g::EXPORT, "Export", Message::ExportShaders).tooltip(
                "Zip the selected shader files and copy the archive to your clipboard. Paste it \
                 into Discord or a folder to share.",
            ),
            action(g::IMPORT, "Import", Message::ImportShaders)
                .tooltip("Add the shaders of a ZIP to your own, under Custom Shaders"),
        ])
        .gap(theme::space::S),
        divider(),
        row([folder_button("Open custom folder")
            .tooltip("Your own shaders and textures go here; they show as Custom Shaders")
            .on_click(Message::OpenCustomFolder)]),
    ]);
    if let Some(note) = &draft.note {
        rows.push(hint(note.clone()));
    }
    card(rows)
}

/// One add-on as a setting row: its name, what it does (and its version once downloaded), and at
/// the right How to use and its switch.
fn addon_row(addon: &Addon, on: bool, library: &AddonLibrary) -> El<Message> {
    let mut description = addon.description.clone();
    if let Some(version) = library.cached.get(&addon.id) {
        match version {
            Some(version) => description.push_str(&format!(" Downloaded: {version}.")),
            None => description.push_str(" Downloaded."),
        }
    }
    let mut control = Vec::new();
    if let Some(page) = &addon.repository {
        control.push(
            link_button("How to use")
                .name(format!("How to use {}", addon.name))
                .on_click(Message::OpenModPage(page.clone())),
        );
    }
    control.push(switch(
        addon.name.as_str(),
        on,
        Message::AddonSwitched(addon.id.clone(), !on),
    ));
    setting_row(
        addon.name.as_str(),
        &description,
        Some(row(control).gap(theme::space::M)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::App;
    use crate::test_game;
    use crate::{GameTab, Page};
    use gm_core::Store;
    use gm_core::mods::ModsFile;

    #[test]
    fn shaders_draft_tracks_pack_and_effect_tristate_selection() {
        let effects = vec![
            r"Shaders\Bloom.fx".to_owned(),
            r"Shaders\Curves.fx".to_owned(),
        ];
        let mut draft = ShadersDraft::default();
        assert_eq!(draft.state("pack1", &effects), Some(false));
        assert!(!draft.takes("pack1", &effects[0]));

        // Checking one effect gives indeterminate state (`None`).
        draft.check_effect("pack1", &effects[0], true, &effects);
        assert_eq!(draft.state("pack1", &effects), None);
        assert!(draft.takes("pack1", &effects[0]));
        assert!(!draft.takes("pack1", &effects[1]));

        // Checking the remaining effect promotes to the whole pack (`files: None`).
        draft.check_effect("pack1", &effects[1], true, &effects);
        assert_eq!(draft.state("pack1", &effects), Some(true));
        assert_eq!(draft.pick("pack1"), Some(&Pick { files: None }));

        // Unchecking one effect demotes back to explicit list (`None` tri-state).
        draft.check_effect("pack1", &effects[0], false, &effects);
        assert_eq!(draft.state("pack1", &effects), None);
        assert!(!draft.takes("pack1", &effects[0]));
        assert!(draft.takes("pack1", &effects[1]));

        // Custom shaders pack and deselect_all.
        draft.check_pack(CUSTOM, true);
        assert_eq!(draft.state(CUSTOM, &effects), Some(true));
        draft.deselect_all();
        assert_eq!(draft.state("pack1", &effects), Some(false));
        assert_eq!(draft.state(CUSTOM, &effects), Some(false));

        // Helpers.
        assert_eq!(effect_name(r"Shaders\Bloom.fx"), "Bloom.fx");
        assert_eq!(effect_name("Plain.fx"), "Plain.fx");
        assert!(matches("Lilium HDR Shaders", "hdr"));
        assert!(!matches("Lilium HDR Shaders", "bloom"));
    }

    #[test]
    fn reshade_panel_target_follows_only_game_flag() {
        let mut panel = ReshadePanel::new(
            Some(("steam:220".into(), "Half-Life 2".into())),
            PanelKind::Shaders(None),
        );
        assert_eq!(panel.target(), Some("steam:220"));
        assert_eq!(panel.part(), Part::Shaders);
        panel.only_game = false;
        assert_eq!(panel.target(), None);

        let shared = ReshadePanel::new(None, PanelKind::Addons(None));
        assert_eq!(shared.target(), None);
        assert_eq!(shared.part(), Part::Addons);
    }

    #[test]
    fn queued_deploys_coalesce_into_one_job_with_latest_settings_and_merged_targets() {
        let ctx = Ctx::headless();
        let mut app = GameManager::for_test();
        let g1 = test_game("steam:10", "Alpha", Store::Steam);
        let g2 = test_game("steam:20", "Beta", Store::Steam);
        app.games = vec![g1, g2];
        app.selected = Some("steam:10".into());
        app.page = Page::Game;
        app.tab = GameTab::Reshade;
        app.reshade_view = ReshadeView::Shaders;

        // First deploy starts immediately; a second deploy while busy is queued until done.
        app.save_and_deploy(
            ReshadeSettings::default(),
            DeployTo::Game("steam:10".into()),
            &ctx,
        );
        let mut newest = ReshadeSettings::default();
        newest.set_own_addons("steam:20", Some(vec!["second".into()]));
        app.save_and_deploy(newest.clone(), DeployTo::Sharing(Part::Shaders), &ctx);

        assert_eq!(app.mod_job, Some(("steam:10".into(), ModKind::Deploy)));
        let (queued_settings, queued_to) = app.queued_deploy.as_ref().expect("queued deploy");
        assert_eq!(queued_settings, &newest);
        assert_eq!(queued_to, &DeployTo::Sharing(Part::Shaders));
        assert!(app.reshade_panel.is_none());

        // First deploy finishes -> the queued deploy runs, panel stays closed.
        app.update(Message::ModJobDone(Ok(ModsFile::default())), &ctx);
        assert_eq!(app.mod_job, Some((String::new(), ModKind::Deploy)));
        assert!(app.queued_deploy.is_none());
        assert!(app.reshade_panel.is_none());

        // Queued deploy finishes -> open_reshade_view automatically reopens the Shaders panel.
        app.update(Message::ModJobDone(Ok(ModsFile::default())), &ctx);
        assert!(app.mod_job.is_none());
        assert!(matches!(
            app.reshade_panel,
            Some(ReshadePanel {
                kind: PanelKind::Shaders(None),
                ..
            })
        ));
    }

    #[test]
    fn stale_library_load_after_view_switch_does_not_close_active_panel() {
        let ctx = Ctx::headless();
        let mut app = GameManager::for_test();
        app.games = vec![test_game("steam:10", "Alpha", Store::Steam)];
        app.selected = Some("steam:10".into());
        app.page = Page::Game;
        app.tab = GameTab::Reshade;

        app.update(Message::ReshadeView(ReshadeView::Shaders), &ctx);
        let shaders_gen = app.reshade_panel_gen;
        assert!(matches!(
            app.reshade_panel,
            Some(ReshadePanel {
                kind: PanelKind::Shaders(None),
                ..
            })
        ));

        // User switches to Add-ons before Shaders finishes loading.
        app.update(Message::ReshadeView(ReshadeView::Addons), &ctx);
        let addons_gen = app.reshade_panel_gen;
        assert!(addons_gen > shaders_gen);

        // Stale Shaders load error arrives -> must be ignored without closing Add-ons or setting error.
        app.update(
            Message::ShaderLibraryLoaded(shaders_gen, Err("network error".into())),
            &ctx,
        );
        assert!(app.error.is_none());
        assert_eq!(app.reshade_view, ReshadeView::Addons);
        assert!(matches!(
            app.reshade_panel,
            Some(ReshadePanel {
                kind: PanelKind::Addons(None),
                ..
            })
        ));

        // User leaves Add-ons (for Page::Library) while AddonLibraryLoaded is still in flight ->
        // `apply_addons` must bump `reshade_panel_gen` so a late error never fires or resets view.
        app.update(Message::Page(Page::Library), &ctx);
        assert!(app.reshade_panel_gen > addons_gen);
        app.update(
            Message::AddonLibraryLoaded(addons_gen, Err("offline".into())),
            &ctx,
        );
        assert!(app.error.is_none());
        assert_eq!(app.reshade_view, ReshadeView::Addons);
    }
}
