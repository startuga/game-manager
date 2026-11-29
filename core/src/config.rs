//! Game configuration in JSON files, so no game-specific knowledge lives in the code:
//!
//! - `games.json`, shipped next to the app (copied from `config/games.json` at build time): what is
//!   known about particular games, such as their real program when Play starts a launcher or
//!   their game domain on Nexus Mods when Nexus names them otherwise (`nexusMods`), and entries
//!   that are not games (redistributables) to hide. A game is recognised by its target binaries
//!   in its install folder, not by a store id, so one entry works for every store and computer.
//! - `%APPDATA%\Game Manager\game-settings.json`: the user's own settings per game, such as the
//!   program chosen with "Choose game .exe" or being hidden from the list, and the games pinned
//!   to quick access in the order they were pinned. Favorites of older versions are read as pins
//!   (`GameSettings::migrate`) and saved as pins by the next write. It also keeps how the
//!   library's lists are sorted and filtered (`LibraryView`, under `library`), and each game's
//!   display settings while it plays (`DisplayChoice`, under the game's `display`), which Reset to
//!   detected keeps, as it keeps pins.
//!
//! For a game's program, the user's choice wins, then the shipped configuration, then what the
//! store scanner found.

use crate::appearance::Appearance;
use crate::graphics::GraphicsApi;
use crate::pc::DisplayMode;
use crate::{Arch, Error, Game, Launch, Result, Store, json_file, with_args};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const DEFAULTS_FILE: &str = "games.json";
const SETTINGS_FILE: &str = "game-settings.json";

/// `games.json`: what is known about particular games.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameDefaults {
    /// Entries whose name starts with one of these are not games (e.g. "Steamworks" packages).
    #[serde(default)]
    ignore_name_prefixes: Vec<String>,
    /// Known games, in priority order. Each also has a `name` (and may have a `note`) for people.
    #[serde(default)]
    games: Vec<KnownGame>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KnownGame {
    /// The game's own binaries, relative to its install folder, best first. A game whose install
    /// folder holds one of them is this game; the first that exists is its program.
    #[serde(default)]
    programs: Vec<PathBuf>,
    /// Its game domain on Nexus Mods (`nexus_mods.rs`), when Nexus names it otherwise.
    #[serde(default)]
    nexus_mods: Option<String>,
}

impl GameDefaults {
    fn ignores(&self, game: &Game) -> bool {
        self.ignore_name_prefixes
            .iter()
            .any(|prefix| game.name.starts_with(prefix.as_str()))
    }

    /// The program of the first known game whose binaries are in this game's install folder.
    fn program(&self, game: &Game) -> Option<PathBuf> {
        self.known(game).map(|(_, program)| program)
    }

    /// The Nexus Mods domain of the known game this game is, when its entry names one. Blocking:
    /// looks for the binaries in the game's folder.
    pub(crate) fn nexus_mods(&self, game: &Game) -> Option<&str> {
        self.known(game)?.0.nexus_mods.as_deref()
    }

    /// The first known game whose binaries are in this game's install folder, and the first of
    /// them there.
    fn known(&self, game: &Game) -> Option<(&KnownGame, PathBuf)> {
        let dir = game.install_dir.as_deref()?;
        self.games.iter().find_map(|known| {
            known
                .programs
                .iter()
                .map(|program| dir.join(program))
                .find(|program| program.is_file())
                .map(|program| (known, program))
        })
    }
}

/// `game-settings.json`: the user's own settings, by game id, and the games pinned to quick
/// access. Fields this version does not know are kept when the file is saved.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct GameSettings {
    #[serde(default)]
    games: BTreeMap<String, GameSetting>,
    /// Game ids pinned to quick access, in the order they were pinned (kept apart from the
    /// edits: Reset to detected does not unpin a game).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pinned: Vec<String>,
    /// How the library's lists are sorted and filtered (`LibraryView`); absent while it is the
    /// default. Kept as it was read, so a value a newer version wrote never makes the whole file
    /// unreadable: `load_library_view` falls back to the default instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    library: Option<serde_json::Value>,
    /// How the window looks (`appearance::Appearance`), kept the same way: absent while it is the
    /// default, unreadable values falling back to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    appearance: Option<serde_json::Value>,
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

/// Bounds and default for the Library tile cover size (percentage of the default 200×300 tile).
pub const MIN_COVER_SIZE: u32 = 50;
pub const DEFAULT_COVER_SIZE: u32 = 100;
pub const MAX_COVER_SIZE: u32 = 140;

fn default_cover_size() -> u32 {
    DEFAULT_COVER_SIZE
}

fn is_default_cover_size(size: &u32) -> bool {
    *size == DEFAULT_COVER_SIZE
}

/// How the library's lists are sorted and filtered: the choices of the sidebar's Sort and
/// filters, plus the Library grid's cover size, kept under `library` in `game-settings.json`. What
/// each choice shows is the app's business (`app/src/library.rs`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LibraryView {
    pub sort: Sort,
    /// Games under their store's header; off is one list.
    pub group_by_store: bool,
    /// The stores ticked; none ticked shows every store.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stores: Vec<Store>,
    /// Only the games hidden from the list.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    /// The Smart Collection picked, if one is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collection: Option<Collection>,
    /// Library tile cover size as a percentage (`MIN_COVER_SIZE..=MAX_COVER_SIZE`, default `100`).
    #[serde(
        default = "default_cover_size",
        skip_serializing_if = "is_default_cover_size"
    )]
    pub cover_size: u32,
}

impl LibraryView {
    /// The cover size percentage clamped to `MIN_COVER_SIZE..=MAX_COVER_SIZE`.
    pub fn clamped_cover_size(&self) -> u32 {
        self.cover_size.clamp(MIN_COVER_SIZE, MAX_COVER_SIZE)
    }
}

impl Default for LibraryView {
    fn default() -> Self {
        Self {
            sort: Sort::Name,
            group_by_store: true,
            stores: Vec::new(),
            hidden: false,
            collection: None,
            cover_size: DEFAULT_COVER_SIZE,
        }
    }
}

/// The order of the games in a list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Sort {
    /// By name, A to Z.
    #[default]
    Name,
    /// By name, Z to A.
    NameDescending,
    /// By `Game::installed`, newest first.
    RecentlyInstalled,
    /// By when it was last played (`play`), the latest first; games never played last.
    RecentlyPlayed,
    /// By size on disk (`sizes`), the largest first; games not measured last.
    Size,
}

/// A Smart Collection: a set of games that fills itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Collection {
    /// Pinned to quick access.
    Pinned,
    /// With anything Game Manager set up for them (`mods.json`).
    Modded,
    Reshade,
    Dxvk,
    /// 32-bit games.
    Bits32,
    /// Installed in the last 30 days.
    RecentlyInstalled,
    /// Played in the last 30 days (`play`).
    RecentlyPlayed,
}

impl Collection {
    /// Every collection, in display order.
    pub const ALL: [Collection; 7] = [
        Collection::Pinned,
        Collection::Modded,
        Collection::Reshade,
        Collection::Dxvk,
        Collection::Bits32,
        Collection::RecentlyInstalled,
        Collection::RecentlyPlayed,
    ];
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GameSetting {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    launch: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    args: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    program: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    arch: Option<Arch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    graphics_api: Option<GraphicsApi>,
    /// A favorite of an older version: read, moved into `GameSettings::pinned` (`migrate`), and
    /// never written again.
    #[serde(default, skip_serializing)]
    favorite: bool,
    /// Hidden from the library's lists; kept apart from the edits, like the pins.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    hidden: bool,
    /// The display settings while it plays; kept apart from the edits too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display: Option<DisplayChoice>,
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

/// A game's display settings while it plays (`play::display`): applied when Play starts it, put
/// back when it ends. `None` leaves that part as it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayChoice {
    /// The display's id (`pc::Display::id`).
    pub display: String,
    /// Its name when chosen: found by it when the id is gone (another port), and shown while it
    /// isn't connected.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<DisplayMode>,
}

/// What the user changed for one game in its settings. `None` means "as detected"; arguments can
/// also be `Some("")`, i.e. explicitly none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameEdits {
    /// The name shown in the library.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The program Play starts instead of the store's own launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<PathBuf>,
    /// The command-line arguments Play passes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<String>,
    /// The game's own program (bitness, Open folder and, later, mods).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<PathBuf>,
    /// The game's bitness, when the one read from its program is wrong.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<Arch>,
    /// The one graphics API the game runs on, when detection lists several or a wrong one (mods
    /// such as ReShade and DXVK hook a single API).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphics_api: Option<GraphicsApi>,
}

impl GameEdits {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Blank names and paths mean "as detected"; arguments are only trimmed.
    fn normalized(&self) -> Self {
        let text = |value: &Option<String>| {
            value
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        let path = |value: &Option<PathBuf>| {
            value
                .as_deref()
                .filter(|path| !path.as_os_str().is_empty())
                .map(Path::to_path_buf)
        };
        Self {
            name: text(&self.name),
            launch: path(&self.launch),
            args: self.args.as_deref().map(|args| args.trim().to_owned()),
            program: path(&self.program),
            arch: self.arch,
            graphics_api: self.graphics_api,
        }
    }
}

impl GameSetting {
    fn edits(&self) -> GameEdits {
        GameEdits {
            name: self.name.clone(),
            launch: self.launch.clone(),
            args: self.args.clone(),
            program: self.program.clone(),
            arch: self.arch,
            graphics_api: self.graphics_api,
        }
    }

    fn set_edits(&mut self, edits: GameEdits) {
        self.name = edits.name;
        self.launch = edits.launch;
        self.args = edits.args;
        self.program = edits.program;
        self.arch = edits.arch;
        self.graphics_api = edits.graphics_api;
    }

    /// Nothing left to save for the game.
    fn is_empty(&self) -> bool {
        self.edits().is_empty()
            && !self.favorite
            && !self.hidden
            && self.display.is_none()
            && self.other.is_empty()
    }
}

impl GameSettings {
    /// The user's edits for a game, if any.
    fn edits(&self, id: &str) -> Option<GameEdits> {
        Some(self.games.get(id)?.edits()).filter(|edits| !edits.is_empty())
    }

    /// The game's place among the pinned games.
    fn pin_of(&self, id: &str) -> Option<usize> {
        self.pinned.iter().position(|pinned| pinned == id)
    }

    /// Favorites (before pins replaced them) become pinned games, after those already pinned, by
    /// id; entries left with nothing else go. Done on every read, and saved by the next write.
    fn migrate(&mut self) {
        for (id, setting) in &mut self.games {
            if std::mem::take(&mut setting.favorite) && !self.pinned.contains(id) {
                self.pinned.push(id.clone());
            }
        }
        self.games.retain(|_, setting| !setting.is_empty());
    }

    fn is_hidden(&self, id: &str) -> bool {
        self.games.get(id).is_some_and(|setting| setting.hidden)
    }
}

/// The shipped configuration: `games.json` in the running program's folder, or in its parent
/// (where examples find it). No file means no defaults.
pub fn load_defaults() -> Result<GameDefaults> {
    match shipped_file(Path::new(DEFAULTS_FILE)) {
        Some(file) => json_file::load(&file),
        None => Ok(GameDefaults::default()),
    }
}

/// A file shipped next to the app (`games.json`, `7-Zip\7z.exe`): in the running program's
/// folder, or in its parent (where examples find it).
///
/// Unit tests run deep inside Cargo's build folder, whose layout is Cargo's own and changes
/// (Rust 1.100 moved them from `target\<profile>\deps` to `build\gm-core\<hash>\out`), so they
/// read the repository's own `config\` and `tools\` instead of what `build.rs` copied.
pub(crate) fn shipped_file(name: &Path) -> Option<PathBuf> {
    let program = std::env::current_exe().ok()?;
    let found = program
        .ancestors()
        .skip(1)
        .take(2)
        .map(|dir| dir.join(name))
        .find(|file| file.is_file());
    #[cfg(test)]
    let found = found.or_else(|| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        ["config", "tools"]
            .into_iter()
            .map(|dir| root.join(dir).join(name))
            .find(|file| file.is_file())
    });
    found
}

/// The user's settings; empty when there are none yet.
pub fn load_settings() -> Result<GameSettings> {
    load_settings_from(&json_file::user_file(SETTINGS_FILE)?)
}

fn load_settings_from(file: &Path) -> Result<GameSettings> {
    let mut settings: GameSettings = json_file::load(file)?;
    settings.migrate();
    Ok(settings)
}

/// Saves the user's edits for a game, replacing its previous ones. Empty edits remove them.
pub fn save_edits(id: &str, edits: &GameEdits) -> Result<()> {
    save_edits_in(&json_file::user_file(SETTINGS_FILE)?, id, edits)
}

/// Removes the user's edits for a game, so it is shown and started as detected.
pub fn clear_edits(id: &str) -> Result<()> {
    save_edits(id, &GameEdits::default())
}

/// Pins a game to quick access, after those already pinned, or unpins it.
pub fn set_pinned(id: &str, pinned: bool) -> Result<()> {
    set_pinned_in(&json_file::user_file(SETTINGS_FILE)?, id, pinned)
}

/// Hides a game from the library's lists, or shows it again.
pub fn set_hidden(id: &str, hidden: bool) -> Result<()> {
    set_hidden_in(&json_file::user_file(SETTINGS_FILE)?, id, hidden)
}

/// How the library's lists were last sorted and filtered; the default when nothing was saved, or
/// what was saved can't be read as one (a newer version's choices).
pub fn load_library_view() -> Result<LibraryView> {
    load_library_view_from(&json_file::user_file(SETTINGS_FILE)?)
}

/// Saves how the library's lists are sorted and filtered.
pub fn save_library_view(view: &LibraryView) -> Result<()> {
    save_library_view_in(&json_file::user_file(SETTINGS_FILE)?, view)
}

/// How the window looks, as chosen in Settings; the default (follow Windows) when nothing was
/// saved, or what was saved can't be read as one.
pub fn load_appearance() -> Result<Appearance> {
    load_appearance_from(&json_file::user_file(SETTINGS_FILE)?)
}

/// Saves how the window looks.
pub fn save_appearance(appearance: &Appearance) -> Result<()> {
    save_appearance_in(&json_file::user_file(SETTINGS_FILE)?, appearance)
}

fn load_appearance_from(file: &Path) -> Result<Appearance> {
    let saved = load_settings_from(file)?.appearance;
    Ok(saved
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default())
}

fn save_appearance_in(file: &Path, appearance: &Appearance) -> Result<()> {
    let value = (*appearance != Appearance::default())
        .then(|| serde_json::to_value(appearance).ok())
        .flatten();
    update_settings(file, |settings| settings.appearance = value)
}

fn load_library_view_from(file: &Path) -> Result<LibraryView> {
    let saved = load_settings_from(file)?.library;
    let mut view: LibraryView = saved
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default();
    view.cover_size = view.clamped_cover_size();
    Ok(view)
}

fn save_library_view_in(file: &Path, view: &LibraryView) -> Result<()> {
    let mut normalized = view.clone();
    normalized.cover_size = normalized.clamped_cover_size();
    // The default leaves no entry, like a game with nothing changed.
    let value = (normalized != LibraryView::default())
        .then(|| serde_json::to_value(&normalized).ok())
        .flatten();
    update_settings(file, |settings| settings.library = value)
}

/// Each game's display settings while it plays, by game id.
pub fn display_choices() -> Result<BTreeMap<String, DisplayChoice>> {
    display_choices_from(&json_file::user_file(SETTINGS_FILE)?)
}

/// Saves a game's display settings while it plays; `None` removes them.
pub fn set_display_choice(id: &str, choice: Option<&DisplayChoice>) -> Result<()> {
    set_display_choice_in(&json_file::user_file(SETTINGS_FILE)?, id, choice)
}

fn display_choices_from(file: &Path) -> Result<BTreeMap<String, DisplayChoice>> {
    Ok(load_settings_from(file)?
        .games
        .into_iter()
        .filter_map(|(id, setting)| Some((id, setting.display?)))
        .collect())
}

fn set_display_choice_in(file: &Path, id: &str, choice: Option<&DisplayChoice>) -> Result<()> {
    update_setting(file, id, |setting| setting.display = choice.cloned())
}

fn set_hidden_in(file: &Path, id: &str, hidden: bool) -> Result<()> {
    update_setting(file, id, |setting| setting.hidden = hidden)
}

fn save_edits_in(file: &Path, id: &str, edits: &GameEdits) -> Result<()> {
    update_setting(file, id, |setting| setting.set_edits(edits.normalized()))
}

fn set_pinned_in(file: &Path, id: &str, pinned: bool) -> Result<()> {
    update_settings(file, |settings| {
        settings.pinned.retain(|other| other != id);
        if pinned {
            settings.pinned.push(id.to_owned());
        }
    })
}

/// Changes one game's entry in the settings file, dropping the entry once nothing is left in it.
fn update_setting(file: &Path, id: &str, change: impl FnOnce(&mut GameSetting)) -> Result<()> {
    update_settings(file, |settings| {
        let entry = settings.games.entry(id.to_owned()).or_default();
        change(entry);
        if entry.is_empty() {
            settings.games.remove(id);
        }
    })
}

/// Validates that any non-empty launch program or game program in `edits` exists on disk.
pub fn check_edit_paths(edits: &GameEdits) -> Result<()> {
    for path in [&edits.launch, &edits.program].into_iter().flatten() {
        if !path.as_os_str().is_empty() && !path.is_file() {
            return Err(Error::NotFound(path.clone()));
        }
    }
    Ok(())
}

/// Changes the settings file. Loading first also means a file that cannot be read is never
/// overwritten.
fn update_settings(file: &Path, change: impl FnOnce(&mut GameSettings)) -> Result<()> {
    let _file_lock = json_file::lock(file)?;
    let mut settings = load_settings_from(file)?;
    change(&mut settings);
    json_file::save(file, &settings)
}

/// Applies the configuration to scanned games: drops entries that are not games, applies the
/// user's edits (name, launch program, arguments) and sets each game's program. A program the
/// user chose also decides the architecture, even over a package's, and a bitness the user chose
/// decides it over both. The chosen graphics API stays in `Game::edits`.
pub fn apply(games: &mut Vec<Game>, defaults: &GameDefaults, settings: &GameSettings) {
    games.retain(|game| !defaults.ignores(game));
    for game in games.iter_mut() {
        let edits = settings.edits(&game.id);
        if let Some(edits) = &edits {
            apply_edits(game, edits);
        }
        let chosen_program = edits
            .as_ref()
            .and_then(|edits| edits.program.as_deref())
            .filter(|program| program.is_file());
        if let Some(program) = chosen_program {
            game.program = Some(program.to_path_buf());
            game.arch = None;
        } else if let Some(program) = defaults.program(game) {
            game.program = Some(program);
        }
        if let Some(arch) = edits.as_ref().and_then(|edits| edits.arch) {
            game.arch = Some(arch);
        }
        game.edits = edits;
        game.pinned = settings.pin_of(&game.id);
        game.hidden = settings.is_hidden(&game.id);
    }
}

/// The user's name, launch program and arguments. A launch program that no longer exists is
/// ignored, so Play falls back to the detected launch.
fn apply_edits(game: &mut Game, edits: &GameEdits) {
    if let Some(name) = &edits.name {
        game.name = name.clone();
    }
    let args = edits.args.as_deref();
    match edits.launch.as_deref().filter(|launch| launch.is_file()) {
        Some(program) => {
            game.launch = Launch::Exe {
                path: program.to_path_buf(),
                args: args.unwrap_or_default().to_owned(),
                working_dir: None,
            };
        }
        None => {
            if let Some(launch) = args.and_then(|args| with_args(&game.launch, args)) {
                game.launch = launch;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Arch, Launch, Store};
    use std::fs;

    fn game(id: &str, name: &str, dir: Option<&Path>) -> Game {
        Game {
            id: id.into(),
            name: name.into(),
            store: Store::Steam,
            install_dir: dir.map(Path::to_path_buf),
            launch: Launch::Uri(String::new()),
            alt_launches: Vec::new(),
            icon: None,
            program: None,
            arch: None,
            edits: None,
            pinned: None,
            hidden: false,
            installed: None,
        }
    }

    fn temp_dir(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("GM-Config-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn defaults(json: &str) -> GameDefaults {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn shipped_file_is_valid() {
        let shipped = defaults(include_str!("../../config/games.json"));
        assert!(shipped.ignores(&game(
            "steam:228980",
            "Steamworks Common Redistributables",
            None
        )));
        assert!(
            shipped
                .games
                .iter()
                .any(|known| known.programs == [PathBuf::from(r"bin\x64\Cyberpunk2077.exe")])
        );
        // Nexus Mods domains are bare names, and GTA V Enhanced comes before the Legacy edition,
        // whose GTA5.exe it may hold too.
        let domains: Vec<_> = shipped
            .games
            .iter()
            .filter_map(|known| known.nexus_mods.as_deref())
            .collect();
        assert!(
            domains
                .iter()
                .all(|domain| !domain.is_empty()
                    && domain.bytes().all(|b| b.is_ascii_alphanumeric()))
        );
        let at = |domain: &str| domains.iter().position(|d| *d == domain).unwrap();
        assert!(at("gta5enhanced") < at("gta5"));
    }

    #[test]
    fn known_games_name_their_nexus_mods_domain() {
        let gta = temp_dir("nexus-gta");
        fs::write(gta.join("GTA5.exe"), b"MZ").unwrap();
        let tomb = temp_dir("nexus-tomb");
        fs::write(tomb.join("tomb123.exe"), b"MZ").unwrap();
        let config = defaults(
            r#"{ "games": [
                { "name": "Grand Theft Auto V Enhanced", "programs": ["GTA5_Enhanced.exe"], "nexusMods": "gta5enhanced" },
                { "name": "Grand Theft Auto V Legacy", "programs": ["GTA5.exe"], "nexusMods": "gta5" },
                { "name": "Tomb Raider I-III Remastered", "programs": ["tomb123.exe"] }
            ] }"#,
        );
        assert_eq!(
            config.nexus_mods(&game("epic:x", "Grand Theft Auto V", Some(&gta))),
            Some("gta5")
        );
        // An entry without a domain: the name decides (nexus_mods.rs).
        assert_eq!(
            config.nexus_mods(&game("gog:1", "Tomb Raider", Some(&tomb))),
            None
        );
        assert_eq!(
            config.nexus_mods(&game("custom:1", "No folder", None)),
            None
        );
        fs::write(gta.join("GTA5_Enhanced.exe"), b"MZ").unwrap();
        assert_eq!(
            config.nexus_mods(&game("steam:1", "Grand Theft Auto V", Some(&gta))),
            Some("gta5enhanced")
        );
        fs::remove_dir_all(&gta).unwrap();
        fs::remove_dir_all(&tomb).unwrap();
    }

    #[test]
    fn hides_entries_by_name_prefix() {
        let config = defaults(r#"{ "ignoreNamePrefixes": ["Steamworks"] }"#);
        let mut games = vec![
            game("steam:228980", "Steamworks Common Redistributables", None),
            game("steam:220", "Half-Life 2", None),
            game("gog:1", "Not Steamworks", None),
        ];
        apply(&mut games, &config, &GameSettings::default());
        let ids: Vec<_> = games.iter().map(|g| g.id.as_str()).collect();
        assert_eq!(ids, ["steam:220", "gog:1"]);
    }

    #[test]
    fn known_games_are_recognised_by_their_binaries_in_any_store() {
        let cyberpunk = temp_dir("binaries-cyberpunk");
        fs::create_dir_all(cyberpunk.join(r"bin\x64")).unwrap();
        fs::write(cyberpunk.join(r"bin\x64\Cyberpunk2077.exe"), b"MZ").unwrap();
        let other = temp_dir("binaries-other");
        fs::write(other.join("game.exe"), b"MZ").unwrap();
        let config = defaults(
            r#"{ "games": [
                { "name": "The Witcher 3", "programs": ["bin\\x64\\witcher3.exe"] },
                { "name": "Cyberpunk 2077", "note": "for people", "programs": ["bin\\x64\\Cyberpunk2077.exe"] }
            ] }"#,
        );
        // The same entry fits the game from every store; a game without the binaries gets none.
        let mut games = vec![
            game("epic:Ginger", "Cyberpunk 2077", Some(&cyberpunk)),
            game("steam:1091500", "Cyberpunk 2077", Some(&cyberpunk)),
            game("gog:1423049311", "Cyberpunk 2077 (GOG)", Some(&cyberpunk)),
            game("steam:220", "Half-Life 2", Some(&other)),
            game("custom:1", "No folder", None),
        ];
        apply(&mut games, &config, &GameSettings::default());
        let expected = cyberpunk.join(r"bin\x64\Cyberpunk2077.exe");
        assert_eq!(games[0].program.as_ref(), Some(&expected));
        assert_eq!(games[1].program.as_ref(), Some(&expected));
        assert_eq!(games[2].program.as_ref(), Some(&expected));
        assert_eq!(games[3].program, None);
        assert_eq!(games[4].program, None);
        fs::remove_dir_all(&cyberpunk).unwrap();
        fs::remove_dir_all(&other).unwrap();
    }

    #[test]
    fn program_precedence_is_user_then_shipped_then_scanner() {
        let dir = temp_dir("precedence");
        fs::create_dir_all(dir.join(r"bin\x64")).unwrap();
        for file in [
            "REDprelauncher.exe",
            r"bin\x64\Cyberpunk2077.exe",
            "chosen.exe",
        ] {
            fs::write(dir.join(file), b"MZ").unwrap();
        }
        let config = defaults(
            r#"{ "games": [ { "name": "Cyberpunk 2077", "programs": ["bin\\x64_gone\\x.exe", "bin\\x64\\Cyberpunk2077.exe"] } ] }"#,
        );
        let scanned = || {
            let mut cyberpunk = game("epic:Ginger", "Cyberpunk 2077", Some(&dir));
            cyberpunk.program = Some(dir.join("REDprelauncher.exe"));
            cyberpunk.arch = Some(Arch::X64);
            vec![cyberpunk]
        };

        // Shipped: the first program that exists, under the install folder.
        let mut games = scanned();
        apply(&mut games, &config, &GameSettings::default());
        assert_eq!(
            games[0].program,
            Some(dir.join(r"bin\x64\Cyberpunk2077.exe"))
        );
        assert_eq!(games[0].arch, Some(Arch::X64));

        // The user's choice wins and lets the chosen program decide the architecture.
        let mut settings = GameSettings::default();
        settings
            .games
            .entry("epic:Ginger".into())
            .or_default()
            .program = Some(dir.join("chosen.exe"));
        let mut games = scanned();
        apply(&mut games, &config, &settings);
        assert_eq!(games[0].program, Some(dir.join("chosen.exe")));
        assert_eq!(games[0].arch, None);

        // A chosen bitness wins over both the scanner's and the chosen program's.
        settings.games.get_mut("epic:Ginger").unwrap().arch = Some(Arch::X86);
        let mut games = scanned();
        apply(&mut games, &config, &settings);
        assert_eq!(games[0].program, Some(dir.join("chosen.exe")));
        assert_eq!(games[0].arch, Some(Arch::X86));
        settings.games.get_mut("epic:Ginger").unwrap().arch = None;

        // A chosen program that no longer exists falls back; nothing configured keeps the scan.
        settings.games.get_mut("epic:Ginger").unwrap().program = Some(dir.join("moved.exe"));
        let mut games = scanned();
        apply(&mut games, &config, &settings);
        assert_eq!(
            games[0].program,
            Some(dir.join(r"bin\x64\Cyberpunk2077.exe"))
        );
        let mut games = scanned();
        apply(
            &mut games,
            &GameDefaults::default(),
            &GameSettings::default(),
        );
        assert_eq!(games[0].program, Some(dir.join("REDprelauncher.exe")));

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn saves_edits_and_keeps_other_settings() {
        let dir = temp_dir("settings");
        let file = dir.join(SETTINGS_FILE);
        fs::write(
            &file,
            r#"{ "games": { "gog:1": { "program": "C:\\a.exe", "later": 1 } }, "version": 2 }"#,
        )
        .unwrap();
        let edits = GameEdits {
            name: Some("  Cyberpunk  ".into()),
            launch: Some(PathBuf::from(r"C:\Games\bin\x64\Cyberpunk2077.exe")),
            args: Some(" -skipStartScreen ".into()),
            program: Some(PathBuf::new()),
            arch: Some(Arch::X86),
            graphics_api: Some(GraphicsApi::DirectX11),
        };
        save_edits_in(&file, "epic:Ginger", &edits).unwrap();

        let saved = || -> serde_json::Value {
            serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap()
        };
        let cyberpunk = &saved()["games"]["epic:Ginger"];
        // Trimmed, and a blank path means "as detected" (not saved).
        assert_eq!(cyberpunk["name"], "Cyberpunk");
        assert_eq!(cyberpunk["launch"], r"C:\Games\bin\x64\Cyberpunk2077.exe");
        assert_eq!(cyberpunk["args"], "-skipStartScreen");
        assert!(cyberpunk.get("program").is_none());
        assert_eq!(cyberpunk["arch"], "X86");
        assert_eq!(cyberpunk["graphicsApi"], "DirectX11");
        assert_eq!(saved()["games"]["gog:1"]["later"], 1);
        assert_eq!(saved()["version"], 2);
        // Read back as saved.
        let settings: GameSettings = json_file::load(&file).unwrap();
        let read = settings.edits("epic:Ginger").unwrap();
        assert_eq!(
            (read.arch, read.graphics_api),
            (Some(Arch::X86), Some(GraphicsApi::DirectX11))
        );

        // Clearing removes an entry with nothing else in it, and keeps another's unknown fields.
        save_edits_in(&file, "epic:Ginger", &GameEdits::default()).unwrap();
        save_edits_in(&file, "gog:1", &GameEdits::default()).unwrap();
        assert!(saved()["games"].get("epic:Ginger").is_none());
        assert!(saved()["games"]["gog:1"].get("program").is_none());
        assert_eq!(saved()["games"]["gog:1"]["later"], 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unreadable_settings_are_not_overwritten() {
        let dir = temp_dir("broken");
        let file = dir.join(SETTINGS_FILE);
        fs::write(&file, "{ broken").unwrap();
        let edits = GameEdits {
            name: Some("x".into()),
            ..GameEdits::default()
        };
        assert!(save_edits_in(&file, "epic:Ginger", &edits).is_err());
        assert!(set_pinned_in(&file, "epic:Ginger", true).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "{ broken");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pins_keep_their_order_apart_from_the_edits() {
        let dir = temp_dir("pins");
        let file = dir.join(SETTINGS_FILE);
        fs::write(&file, r#"{ "games": { "gog:1": { "later": 1 } } }"#).unwrap();
        let saved = || -> serde_json::Value {
            serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap()
        };
        let pinned = || saved()["pinned"].clone();

        set_pinned_in(&file, "epic:Ginger", true).unwrap();
        set_pinned_in(&file, "gog:1", true).unwrap();
        set_pinned_in(&file, "steam:1", true).unwrap();
        assert_eq!(
            pinned(),
            serde_json::json!(["epic:Ginger", "gog:1", "steam:1"])
        );
        assert_eq!(saved()["games"]["gog:1"]["later"], 1);

        // Reset to detected (clearing the edits, choices included) keeps the game pinned.
        let renamed = GameEdits {
            name: Some("Cyberpunk".into()),
            graphics_api: Some(GraphicsApi::DirectX12),
            ..GameEdits::default()
        };
        save_edits_in(&file, "epic:Ginger", &renamed).unwrap();
        save_edits_in(&file, "epic:Ginger", &GameEdits::default()).unwrap();
        assert!(saved()["games"].get("epic:Ginger").is_none());
        assert_eq!(pinned()[0], "epic:Ginger");

        // Unpinning closes the gap; pinning again goes last. Twice changes nothing.
        set_pinned_in(&file, "epic:Ginger", false).unwrap();
        set_pinned_in(&file, "epic:Ginger", true).unwrap();
        set_pinned_in(&file, "epic:Ginger", true).unwrap();
        assert_eq!(
            pinned(),
            serde_json::json!(["gog:1", "steam:1", "epic:Ginger"])
        );

        // `apply` gives the scanned games their place.
        let settings = load_settings_from(&file).unwrap();
        let mut games = vec![
            game("epic:Ginger", "Cyberpunk 2077", None),
            game("gog:1", "The Witcher 3", None),
            game("gog:2", "Unpinned", None),
        ];
        apply(&mut games, &GameDefaults::default(), &settings);
        let places: Vec<Option<usize>> = games.iter().map(|game| game.pinned).collect();
        assert_eq!(places, [Some(2), Some(0), None]);

        // Nothing pinned: no list in the file.
        for id in ["gog:1", "steam:1", "epic:Ginger"] {
            set_pinned_in(&file, id, false).unwrap();
        }
        assert!(saved().get("pinned").is_none());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn favorites_become_pins() {
        let dir = temp_dir("favorites");
        let file = dir.join(SETTINGS_FILE);
        fs::write(
            &file,
            r#"{ "games": {
                "steam:1": { "favorite": true },
                "gog:1": { "favorite": true, "name": "Witcher" },
                "epic:Ginger": { "favorite": false, "hidden": true }
            }, "pinned": ["steam:2"] }"#,
        )
        .unwrap();
        let saved = || -> serde_json::Value {
            serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap()
        };
        // Read: pinned after those already pinned, by id.
        let settings = load_settings_from(&file).unwrap();
        assert_eq!(settings.pinned, ["steam:2", "gog:1", "steam:1"]);
        let mut games = vec![game("steam:1", "Half-Life", None)];
        apply(&mut games, &GameDefaults::default(), &settings);
        assert_eq!(games[0].pinned, Some(2));

        // The next write saves it: no favorites left, an entry that held only one is gone.
        set_hidden_in(&file, "epic:Ginger", false).unwrap();
        let file_now = saved();
        assert_eq!(
            file_now["pinned"],
            serde_json::json!(["steam:2", "gog:1", "steam:1"])
        );
        assert!(file_now["games"].get("steam:1").is_none());
        assert!(file_now["games"].get("epic:Ginger").is_none());
        assert_eq!(file_now["games"]["gog:1"]["name"], "Witcher");
        assert!(file_now["games"]["gog:1"].get("favorite").is_none());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn hidden_games_are_saved_apart_like_pins() {
        let dir = temp_dir("hidden");
        let file = dir.join(SETTINGS_FILE);
        fs::write(
            &file,
            r#"{ "games": { "gog:1": { "later": 1 } }, "pinned": ["gog:1"] }"#,
        )
        .unwrap();
        let saved = || -> serde_json::Value {
            serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap()
        };
        set_hidden_in(&file, "epic:Ginger", true).unwrap();
        set_hidden_in(&file, "gog:1", true).unwrap();
        assert_eq!(saved()["games"]["epic:Ginger"]["hidden"], true);
        assert_eq!(saved()["pinned"][0], "gog:1");

        // `apply` marks the scanned games; a hidden game stays pinned.
        let settings = load_settings_from(&file).unwrap();
        let mut games = vec![
            game("epic:Ginger", "Cyberpunk 2077", None),
            game("gog:1", "The Witcher 3", None),
            game("steam:1", "Half-Life", None),
        ];
        apply(&mut games, &GameDefaults::default(), &settings);
        assert!(games[0].hidden && games[1].hidden && !games[2].hidden);
        assert_eq!(games[1].pinned, Some(0));

        // Showing it again drops an entry with nothing else in it, not one with other settings.
        set_hidden_in(&file, "epic:Ginger", false).unwrap();
        set_hidden_in(&file, "gog:1", false).unwrap();
        assert!(saved()["games"].get("epic:Ginger").is_none());
        assert!(saved()["games"]["gog:1"].get("hidden").is_none());
        assert_eq!(saved()["games"]["gog:1"]["later"], 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn display_choices_are_saved_apart_from_the_edits() {
        let dir = temp_dir("display");
        let file = dir.join(SETTINGS_FILE);
        let saved = || -> serde_json::Value {
            serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap()
        };
        let tv = DisplayChoice {
            display: r"\\?\DISPLAY#GSM5B09#1".into(),
            name: "LG TV".into(),
            hdr: Some(true),
            mode: Some(DisplayMode {
                width: 3840,
                height: 2160,
                hz: 120,
            }),
        };
        set_display_choice_in(&file, "steam:1", Some(&tv)).unwrap();
        assert_eq!(saved()["games"]["steam:1"]["display"]["hdr"], true);
        assert_eq!(saved()["games"]["steam:1"]["display"]["mode"]["hz"], 120);
        assert_eq!(
            display_choices_from(&file).unwrap().get("steam:1"),
            Some(&tv)
        );

        // An entry with only a display survives a read (`migrate` drops empty ones), and Reset to
        // detected keeps it.
        let edits = GameEdits {
            name: Some("Half-Life".into()),
            ..GameEdits::default()
        };
        save_edits_in(&file, "steam:1", &edits).unwrap();
        save_edits_in(&file, "steam:1", &GameEdits::default()).unwrap();
        assert_eq!(
            display_choices_from(&file).unwrap().get("steam:1"),
            Some(&tv)
        );
        assert!(saved()["games"]["steam:1"].get("name").is_none());

        // Leaving HDR and the mode as they are writes neither; no choice drops the entry.
        let leave = DisplayChoice {
            hdr: None,
            mode: None,
            ..tv
        };
        set_display_choice_in(&file, "steam:1", Some(&leave)).unwrap();
        assert!(saved()["games"]["steam:1"]["display"].get("hdr").is_none());
        set_display_choice_in(&file, "steam:1", None).unwrap();
        assert!(saved()["games"].get("steam:1").is_none());
        assert!(display_choices_from(&file).unwrap().is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_library_view_is_saved_with_the_other_choices() {
        let dir = temp_dir("view");
        let file = dir.join(SETTINGS_FILE);
        // No file yet: the default, and saving the default writes no entry.
        assert_eq!(
            load_library_view_from(&file).unwrap(),
            LibraryView::default()
        );
        fs::write(
            &file,
            r#"{ "games": { "gog:1": { "hidden": true } }, "pinned": ["gog:1"], "later": 1 }"#,
        )
        .unwrap();
        let saved = || -> serde_json::Value {
            serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap()
        };
        save_library_view_in(&file, &LibraryView::default()).unwrap();
        assert!(saved().get("library").is_none());

        let view = LibraryView {
            sort: Sort::RecentlyInstalled,
            group_by_store: false,
            stores: vec![Store::Steam, Store::Gog],
            hidden: true,
            collection: Some(Collection::Bits32),
            cover_size: 70,
        };
        save_library_view_in(&file, &view).unwrap();
        assert_eq!(
            saved()["library"],
            serde_json::json!({
                "sort": "recentlyInstalled",
                "groupByStore": false,
                "stores": ["Steam", "Gog"],
                "hidden": true,
                "collection": "bits32",
                "coverSize": 70
            })
        );
        assert_eq!(load_library_view_from(&file).unwrap(), view);
        // The rest of the file stays, and a game's change keeps the view.
        assert_eq!(saved()["later"], 1);
        assert_eq!(saved()["pinned"][0], "gog:1");
        set_hidden_in(&file, "gog:1", false).unwrap();
        assert_eq!(load_library_view_from(&file).unwrap(), view);

        // Only what differs from the default is written; the rest reads as the default.
        let sorted = LibraryView {
            sort: Sort::NameDescending,
            ..Default::default()
        };
        save_library_view_in(&file, &sorted).unwrap();
        assert_eq!(
            saved()["library"],
            serde_json::json!({ "sort": "nameDescending", "groupByStore": true })
        );
        assert_eq!(load_library_view_from(&file).unwrap(), sorted);
        // Out-of-range coverSize values in JSON are clamped to MIN..=MAX on load.
        fs::write(&file, r#"{ "library": { "coverSize": 10 } }"#).unwrap();
        assert_eq!(
            load_library_view_from(&file).unwrap().cover_size,
            MIN_COVER_SIZE
        );
        fs::write(&file, r#"{ "library": { "coverSize": 999 } }"#).unwrap();
        assert_eq!(
            load_library_view_from(&file).unwrap().cover_size,
            MAX_COVER_SIZE
        );
        // A newer version's choice: the default, and the games' settings still load.
        fs::write(
            &file,
            r#"{ "library": { "sort": "byPlaytime" }, "pinned": ["gog:1"] }"#,
        )
        .unwrap();
        assert_eq!(
            load_library_view_from(&file).unwrap(),
            LibraryView::default()
        );
        assert_eq!(load_settings_from(&file).unwrap().pinned, ["gog:1"]);
        // Back to the default: the entry goes.
        save_library_view_in(&file, &LibraryView::default()).unwrap();
        assert!(saved().get("library").is_none());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_appearance_is_saved_with_the_other_choices() {
        use crate::appearance::{
            Accent, AnimatedCovers, Backdrop, PlayButtonStyle, SurfaceTint, Theme, UiScale,
            WindowBorder, WindowCorners,
        };
        let dir = temp_dir("appearance");
        let file = dir.join(SETTINGS_FILE);
        assert_eq!(load_appearance_from(&file).unwrap(), Appearance::default());
        fs::write(&file, r#"{ "pinned": ["gog:1"], "later": 1 }"#).unwrap();
        let saved = || -> serde_json::Value {
            serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap()
        };
        let custom = Appearance {
            theme: Theme::Oled,
            backdrop: Backdrop::Acrylic,
            accent: Accent::Custom([0x10, 0xB9, 0x81]),
            surface_tint: SurfaceTint::Subtle,
            play_button: PlayButtonStyle::Accent,
            window_corners: WindowCorners::Square,
            window_border: WindowBorder::Accent,
            ui_scale: UiScale::Compact,
            animated_covers: AnimatedCovers::Hovered,
        };
        save_appearance_in(&file, &custom).unwrap();
        assert_eq!(
            saved()["appearance"],
            serde_json::json!({
                "theme": "oled",
                "backdrop": "acrylic",
                "accent": "#10B981",
                "surfaceTint": "subtle",
                "playButton": "accent",
                "windowCorners": "square",
                "windowBorder": "accent",
                "uiScale": "compact",
                "animatedCovers": "hovered"
            })
        );
        assert_eq!(load_appearance_from(&file).unwrap(), custom);
        // The rest of the file stays; the library view keeps it.
        assert_eq!(saved()["later"], 1);
        save_library_view_in(&file, &LibraryView::default()).unwrap();
        assert_eq!(load_appearance_from(&file).unwrap(), custom);
        // A file from before newer choices existed: missing fields default and legacy
        // `"gameManager"` accent migrates cleanly to a custom colour.
        fs::write(
            &file,
            r#"{ "appearance": { "theme": "dark", "accent": "gameManager" } }"#,
        )
        .unwrap();
        let older = load_appearance_from(&file).unwrap();
        assert_eq!(
            (
                older.theme,
                older.accent,
                older.ui_scale,
                older.animated_covers
            ),
            (
                Theme::Dark,
                Accent::Custom([0xD7, 0x14, 0x3A]),
                UiScale::Standard,
                AnimatedCovers::Automatic
            )
        );
        // A newer version's unknown choice: the default; back to the default, the entry goes.
        fs::write(&file, r#"{ "appearance": { "theme": "sepia" } }"#).unwrap();
        assert_eq!(load_appearance_from(&file).unwrap(), Appearance::default());
        save_appearance_in(&file, &Appearance::default()).unwrap();
        assert!(saved().get("appearance").is_none());
        fs::remove_dir_all(&dir).unwrap();
    }

    fn settings_with(id: &str, edits: GameEdits) -> GameSettings {
        let mut settings = GameSettings::default();
        settings
            .games
            .entry(id.into())
            .or_default()
            .set_edits(edits);
        settings
    }

    #[test]
    fn edits_rename_and_change_how_play_starts() {
        let dir = temp_dir("edits");
        fs::write(dir.join("launcher.exe"), b"MZ").unwrap();
        let launcher = dir.join("launcher.exe");
        let exe = |path: &str, args: &str| Launch::Exe {
            path: PathBuf::from(path),
            args: args.into(),
            working_dir: Some(PathBuf::from(r"C:\GOG\Game")),
        };
        let apply_one = |mut game: Game, edits: GameEdits| {
            let id = game.id.clone();
            let mut games = vec![game.clone()];
            apply(
                &mut games,
                &GameDefaults::default(),
                &settings_with(&id, edits),
            );
            game = games.remove(0);
            game
        };

        // Name and a launch program with arguments; the program starts in its own folder.
        let mut steam = game("steam:220", "Half-Life 2", None);
        steam.launch = Launch::Uri("steam://rungameid/220".into());
        let edits = GameEdits {
            name: Some("HL2".into()),
            launch: Some(launcher.clone()),
            args: Some("-novid".into()),
            ..GameEdits::default()
        };
        let edited = apply_one(steam.clone(), edits.clone());
        assert_eq!(edited.name, "HL2");
        assert_eq!(
            edited.launch,
            Launch::Exe {
                path: launcher.clone(),
                args: "-novid".into(),
                working_dir: None
            }
        );
        assert_eq!(edited.edits, Some(edits));

        // Arguments alone: Steam launch options, a program's own arguments, none for Epic.
        let args = |text: &str| GameEdits {
            args: Some(text.into()),
            ..GameEdits::default()
        };
        assert_eq!(
            apply_one(steam.clone(), args("-novid -console")).launch,
            Launch::Uri("steam://run/220//-novid%20-console/".into())
        );
        let mut gog = game("gog:1", "Some GOG game", None);
        gog.launch = exe(r"C:\GOG\Game\game.exe", "-old");
        assert_eq!(
            apply_one(gog.clone(), args("-new")).launch,
            exe(r"C:\GOG\Game\game.exe", "-new")
        );
        assert_eq!(
            apply_one(gog, args("")).launch,
            exe(r"C:\GOG\Game\game.exe", "")
        );
        let mut epic = game("epic:Ginger", "Cyberpunk 2077", None);
        epic.launch = Launch::Uri("com.epicgames.launcher://apps/x?action=launch".into());
        assert_eq!(apply_one(epic.clone(), args("-x")).launch, epic.launch);

        // A launch program that no longer exists falls back to the detected launch.
        let gone = GameEdits {
            launch: Some(dir.join("gone.exe")),
            ..GameEdits::default()
        };
        assert_eq!(apply_one(steam.clone(), gone).launch, steam.launch);
        // No edits: as detected, and nothing to reset.
        let mut games = vec![steam.clone()];
        apply(
            &mut games,
            &GameDefaults::default(),
            &GameSettings::default(),
        );
        assert_eq!(games[0], steam);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn finds_the_shipped_file() {
        // Tests read the repository's config\games.json (`shipped_file`).
        let shipped = load_defaults().unwrap();
        assert!(!shipped.games.is_empty());
    }

    #[test]
    fn concurrent_settings_updates_do_not_lose_writes() {
        let dir = std::env::temp_dir().join(format!("GM-Config-Race-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join(SETTINGS_FILE);

        let workers: Vec<_> = (0..6)
            .map(|i| {
                let file = file.clone();
                std::thread::spawn(move || {
                    let id = format!("steam:{i}");
                    set_pinned_in(&file, &id, true).unwrap();
                    set_hidden_in(&file, &id, true).unwrap();
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        let saved = load_settings_from(&file).unwrap();
        for i in 0..6 {
            let id = format!("steam:{i}");
            assert!(saved.pin_of(&id).is_some(), "missing pin for {id}");
            assert!(saved.is_hidden(&id), "missing hidden for {id}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn check_edit_paths_requires_existing_files() {
        let dir = temp_dir("edit-paths");
        let exe = dir.join("game.exe");
        fs::write(&exe, b"exe").unwrap();
        assert!(check_edit_paths(&GameEdits::default()).is_ok());
        assert!(
            check_edit_paths(&GameEdits {
                launch: Some(PathBuf::new()),
                program: Some(PathBuf::new()),
                ..GameEdits::default()
            })
            .is_ok()
        );
        assert!(
            check_edit_paths(&GameEdits {
                launch: Some(exe.clone()),
                program: Some(exe),
                ..GameEdits::default()
            })
            .is_ok()
        );
        let missing = dir.join("missing.exe");
        assert!(matches!(
            check_edit_paths(&GameEdits {
                launch: Some(missing.clone()),
                ..GameEdits::default()
            }),
            Err(Error::NotFound(path)) if path == missing
        ));
        fs::remove_dir_all(&dir).unwrap();
    }
}
