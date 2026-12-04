//! Finds games installed through Ubisoft Connect (Uplay before it).
//!
//! **What the launcher leaves in the registry** (both 32-bit `WOW6432Node` and 64-bit views):
//! - `HKLM\SOFTWARE\[WOW6432Node\]Ubisoft\Launcher`: its own folder (`InstallDir`), and one
//!   `Installs\<install id>` key per game with the game's folder (`InstallDir`, written with
//!   forward slashes). An entry outlives its folder when the game was removed some other way, so
//!   only a folder that exists and holds a real game executable counts.
//! - A Windows Uninstall entry `Uplay Install <install id>` with the game's plain name
//!   (`DisplayName`) and its icon (`DisplayIcon`, an `.ico` in the launcher's `data` folder).
//!
//! **Play** goes through Ubisoft Connect, `uplay://launch/<install id>/0`, as the launcher's own
//! shortcuts do: it signs in, syncs saves and starts the game.
//!
//! **The game's program** is not in the registry. Two sources, in this order:
//! 1. **An older/intermediate launcher's plaintext configuration cache**,
//!    `%LOCALAPPDATA%\Ubisoft Game Launcher\cache\configuration\configurations` or
//!    `<launcher>\cache\configuration\configurations`: a protobuf list of `{ 1: Ubisoft id,
//!    2: install id, 3: a YAML document }`. The document names the game (`display_name` / `name`),
//!    its pictures (`thumb_image`, `background_image`, `logo_image`, `icon_image`) and its
//!    programs (`root.start_game.online.executables`, falling back to `offline.executables`),
//!    each via `path.relative` or `path.register`, with a folder under the game's
//!    (`working_directory.append`) and arguments. Values can be keys of `localizations.default`
//!    (`name: l1`). The first program that exists is the game; the others (e.g. a settings tool)
//!    become extra launch actions, started directly.
//!
//!    Current launchers keep this cache encrypted in
//!    `%LOCALAPPDATA%\Ubisoft Game Launcher\cache\configuration\configurations.vdat` and no
//!    longer update the plain file, so it covers only games an older launcher knew. It is read
//!    when it is there and never required.
//! 2. **The largest game `.exe` in the game's folder**, skipping installer, staging, anti-cheat
//!    and helper/redistributable programs. The user can pick another in Game settings.
//!
//! The YAML is read by a small reader of our own (keys, indentation, quotes): the documents are
//! plain block mappings, and anything it cannot read is left out, never an error.
//!
//! Cover art (for `covers.rs`) and page art (for `page_art.rs`): the configuration names a
//! `thumb_image` (240 × 280), `background_image` (typically 1200 × 700), and `logo_image`
//! (transparent PNG), cached locally in `%ProgramData%\Ubisoft\Ubisoft Game Launcher\cache\assets`
//! (current launcher) or `<launcher>\cache\assets` (older launcher), and also served by Ubisoft's
//! asset CDN (`ubistatic3-a.akamaihd.net/orbit/uplay_launcher_3_0/assets/<file>`).

use crate::page_art::ArtUrls;
use crate::text::{percent_encode, search_name, strip_bom};
use crate::{
    Error, Game, IconRef, Launch, LaunchOption, Result, Store, UNINSTALL_KEYS, folder_key,
    graphics, has_extension,
};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use windows_registry::{CURRENT_USER, LOCAL_MACHINE};

/// The store's own programs, never a game's: play tracking doesn't count them (`play`).
pub(crate) const CLIENT_PROGRAMS: &[&str] = &[
    "upc.exe",
    "UbisoftConnect.exe",
    "UplayWebCore.exe",
    "UbisoftGameLauncher.exe",
    "UbisoftGameLauncher64.exe",
    "UbisoftExtension.exe",
    "Uplay.exe",
    "UplayService.exe",
    "UpcElevationService.exe",
    "UplayCrashReporter.exe",
];

const LAUNCHER_KEYS: [&str; 2] = [
    r"SOFTWARE\WOW6432Node\Ubisoft\Launcher",
    r"SOFTWARE\Ubisoft\Launcher",
];
/// The keys that list Ubisoft Connect's games, for `watch`.
pub(crate) const WATCHED_KEYS: &[&str] = &[
    r"SOFTWARE\WOW6432Node\Ubisoft\Launcher\Installs",
    r"SOFTWARE\Ubisoft\Launcher\Installs",
];
/// Folders inside a game's directory whose executables are installers, staging files or
/// anti-cheat services, never the game's own program.
const SKIPPED_FOLDERS: &[&str] = &[
    "installer_resources",
    "uplay_download",
    "battleye",
    "easyanticheat",
];
/// Public CDN holding Ubisoft Connect's `thumb_image`, `background_image` and `logo_image` files.
const ASSET_CDN_BASE: &str = "https://ubistatic3-a.akamaihd.net/orbit/uplay_launcher_3_0/assets/";

/// What the registry says about one installed game.
#[derive(Debug, Default)]
struct Install {
    /// The key's name under `Installs`: digits.
    id: String,
    dir: PathBuf,
    /// The Uninstall entry's `DisplayName`, or empty.
    display_name: String,
    /// The Uninstall entry's `DisplayIcon`.
    display_icon: Option<IconRef>,
}

/// Scans Ubisoft Connect's registry keys (32-bit and 64-bit views) for installed games.
pub fn scan() -> Result<Vec<Game>> {
    let launcher = Launcher::find();
    let mut games = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut seen_dirs: HashSet<String> = HashSet::new();
    let mut first_error: Option<Error> = None;

    for base_key in LAUNCHER_KEYS {
        let installs_path = format!(r"{base_key}\Installs");
        let Ok(installs) = LOCAL_MACHINE.open(&installs_path) else {
            continue;
        };
        let ids = match installs.keys() {
            Ok(ids) => ids,
            Err(err) => {
                if first_error.is_none() {
                    first_error = Some(Error::windows(installs_path)(err));
                }
                continue;
            }
        };
        for id in ids {
            // The id goes into the launch link: only what Ubisoft Connect writes there.
            if id.is_empty()
                || !id.bytes().all(|byte| byte.is_ascii_digit())
                || seen_ids.contains(&id)
            {
                continue;
            }
            let Some(dir) = installs
                .open(&id)
                .and_then(|key| key.get_string("InstallDir"))
                .ok()
                .and_then(|dir| install_dir(&dir))
                .filter(|dir| dir.is_dir())
            else {
                continue;
            };
            let dir_key = folder_key(&dir);
            if seen_dirs.contains(&dir_key) {
                continue;
            }
            let (display_name, display_icon) = uninstall_entry(&id);
            let install = Install {
                id,
                dir,
                display_name,
                display_icon,
            };
            let configuration = launcher
                .as_ref()
                .and_then(|launcher| launcher.configuration(&install.id));
            let Some(game) = build_game(
                &install,
                configuration.as_ref(),
                launcher.as_ref().map(|launcher| launcher.dir.as_path()),
                &read_registry_string,
            ) else {
                continue;
            };
            seen_ids.insert(install.id);
            seen_dirs.insert(dir_key);
            games.push(game);
        }
    }

    if games.is_empty()
        && let Some(err) = first_error
    {
        return Err(err);
    }
    Ok(games)
}

/// A registry `InstallDir` (`C:/Games/Child of Light/`) as a path; `None` when it is empty.
fn install_dir(value: &str) -> Option<PathBuf> {
    let dir = value.trim().trim_matches('"').trim().replace('/', "\\");
    let dir = dir.trim_end_matches('\\');
    match dir {
        "" => None,
        // A drive's root keeps its backslash: `C:` alone is the drive's current folder.
        drive if drive.ends_with(':') => Some(PathBuf::from(format!("{drive}\\"))),
        dir => Some(PathBuf::from(dir)),
    }
}

/// The name and icon of the game's Windows Uninstall entry, `Uplay Install <install id>`.
fn uninstall_entry(id: &str) -> (String, Option<IconRef>) {
    let key = UNINSTALL_KEYS.iter().rev().find_map(|path| {
        LOCAL_MACHINE
            .open(format!(r"{path}\Uplay Install {id}"))
            .ok()
    });
    let Some(key) = key else {
        return (String::new(), None);
    };
    let icon = key
        .get_string("DisplayIcon")
        .ok()
        .and_then(|location| IconRef::parse(&location.replace('/', "\\")));
    (
        key.get_string("DisplayName")
            .map_or_default(|s| s.trim().to_owned()),
        icon,
    )
}

/// Reads a `HKEY_LOCAL_MACHINE\...\Value` or `HKEY_CURRENT_USER\...\Value` string named by a
/// configuration's `path.register` (trying both 32-bit `WOW6432Node` and 64-bit `SOFTWARE` views
/// for `HKLM\SOFTWARE\...`).
fn read_registry_string(spec: &str) -> Option<String> {
    let normalized = spec.trim().replace('/', "\\");
    let (hive_name, rest) = normalized.split_once('\\')?;
    let (subkey, value_name) = rest.rsplit_once('\\')?;
    if subkey.is_empty() || value_name.is_empty() {
        return None;
    }
    if hive_name.eq_ignore_ascii_case("HKEY_CURRENT_USER") || hive_name.eq_ignore_ascii_case("HKCU")
    {
        return CURRENT_USER
            .open(subkey)
            .and_then(|k| k.get_string(value_name))
            .ok();
    }
    if hive_name.eq_ignore_ascii_case("HKEY_LOCAL_MACHINE")
        || hive_name.eq_ignore_ascii_case("HKLM")
    {
        let mut candidates = Vec::with_capacity(2);
        if let Some(after_sw) = subkey
            .get(.."SOFTWARE\\".len())
            .filter(|prefix| prefix.eq_ignore_ascii_case("SOFTWARE\\"))
            .map(|_| &subkey["SOFTWARE\\".len()..])
            && !after_sw
                .get(.."WOW6432Node\\".len())
                .is_some_and(|p| p.eq_ignore_ascii_case("WOW6432Node\\"))
        {
            candidates.push(format!(r"SOFTWARE\WOW6432Node\{after_sw}"));
        }
        candidates.push(subkey.to_owned());
        return candidates.into_iter().find_map(|path| {
            LOCAL_MACHINE
                .open(&path)
                .and_then(|k| k.get_string(value_name))
                .ok()
        });
    }
    None
}

/// Resolves an executable's `path.relative` or `path.register` strictly inside `install_dir`.
fn resolve_executable_path(
    install_dir: &Path,
    working_dir: &Path,
    executable: &Executable,
    read_reg: &dyn Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    if !executable.relative.is_empty() {
        let path = inside(working_dir, &executable.relative)?;
        return (has_extension(&path, &["exe"]) && path.is_file()).then_some(path);
    }
    if !executable.register.is_empty() {
        let raw = read_reg(&executable.register)?;
        let cleaned = raw.trim().trim_matches('"').trim().replace('/', "\\");
        if cleaned.is_empty() {
            return None;
        }
        let candidate = Path::new(&cleaned);
        let path = if candidate.is_absolute() {
            // Ensure an absolute path from the registry never escapes the game's install folder.
            if candidate
                .components()
                .any(|c| matches!(c, Component::ParentDir))
            {
                return None;
            }
            let root_prefix = format!("{}\\", folder_key(install_dir));
            folder_key(candidate)
                .starts_with(&root_prefix)
                .then(|| candidate.to_path_buf())?
        } else {
            inside(working_dir, &cleaned)?
        };
        return (has_extension(&path, &["exe"]) && path.is_file()).then_some(path);
    }
    None
}

/// Replaces `{AppId}` placeholders (case-insensitive) in a configuration's arguments string.
fn expand_arguments(arguments: &str, install_id: &str) -> String {
    let trimmed = arguments.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    let needle = "{appid}";
    if !lower.contains(needle) {
        return trimmed.to_owned();
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut start = 0;
    while let Some(offset) = lower[start..].find(needle) {
        let pos = start + offset;
        out.push_str(&trimmed[start..pos]);
        out.push_str(install_id);
        start = pos + needle.len();
    }
    out.push_str(&trimmed[start..]);
    out
}

/// A game from its registry entry and, when an older launcher left one, its configuration.
/// `launcher` is Ubisoft Connect's folder. Returns `None` when no real game executable exists in
/// the folder (preventing ghost entries from leftover folders).
fn build_game(
    install: &Install,
    configuration: Option<&Configuration>,
    launcher: Option<&Path>,
    read_reg: &dyn Fn(&str) -> Option<String>,
) -> Option<Game> {
    let dir = &install.dir;
    let name = [
        install.display_name.trim().to_owned(),
        configuration
            .and_then(|configuration| configuration.name.as_deref())
            .map_or_default(search_name),
        dir.file_name()
            .map_or_default(|name| name.to_string_lossy().into_owned()),
    ]
    .into_iter()
    .find(|name| !name.is_empty())
    .unwrap_or_else(|| install.id.clone());

    // The configuration's programs that exist: the first is the game, the others are extras.
    let mut programs = configuration
        .map_or_default(|configuration| configuration.executables.as_slice())
        .iter()
        .filter_map(|executable| {
            let folder = inside(dir, &executable.append)?;
            let path = resolve_executable_path(dir, &folder, executable, read_reg)?;
            Some((executable, folder, path))
        });
    let first = programs
        .next()
        .map(|(executable, _, path)| (path, expand_arguments(&executable.arguments, &install.id)));

    let mut alt_launches: Vec<LaunchOption> = Vec::new();
    for (executable, folder, path) in programs {
        let args = expand_arguments(&executable.arguments, &install.id);
        let label = match executable.label.trim() {
            "" => path
                .file_stem()
                .map_or_default(|stem| stem.to_string_lossy().into_owned()),
            label => search_name(label),
        };
        // The game itself is Play; a program listed twice is offered once.
        let is_game = first
            .as_ref()
            .is_some_and(|(game, first_args)| *game == path && *first_args == args);
        let launch = Launch::Exe {
            path,
            args,
            working_dir: Some(folder),
        };
        let listed = alt_launches
            .iter()
            .any(|other| other.launch == launch || other.label == label);
        if !is_game && !listed {
            alt_launches.push(LaunchOption { label, launch });
        }
    }
    let program = first
        .map(|(path, _)| path)
        .or_else(|| largest_program(dir))?;

    let icon = install
        .display_icon
        .clone()
        .filter(|icon| icon.path.is_file())
        .or_else(|| {
            let file_name = configuration?.icon.as_deref()?;
            let file = inside(&launcher?.join("data"), file_name)?;
            file.is_file().then(|| IconRef::file(file))
        })
        .or_else(|| Some(IconRef::file(&program)));

    Some(Game {
        id: format!("ubisoft:{}", install.id),
        name,
        store: Store::Ubisoft,
        install_dir: Some(dir.clone()),
        launch: Launch::Uri(format!("uplay://launch/{}/0", install.id)),
        alt_launches,
        icon,
        program: Some(program),
        arch: None,
        edits: None,
        pinned: None,
        hidden: false,
        installed: None,
    })
}

/// `relative` under `dir`; `None` when it would leave the folder (`..`, a drive, a root). An
/// empty `relative` is the folder itself.
fn inside(dir: &Path, relative: &str) -> Option<PathBuf> {
    let relative = relative.trim().replace('/', "\\");
    let relative = Path::new(relative.trim_end_matches('\\'));
    if relative.as_os_str().is_empty() {
        return Some(dir.to_path_buf());
    }
    relative
        .components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
        .then(|| dir.join(relative))
}

/// Executables that are redistributables, installers, anti-cheat services or crash handlers —
/// never the game itself (even if no other `.exe` remains in a leftover folder).
fn is_installer_or_redist(path: &Path) -> bool {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let lower = stem.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "uplayinstaller"
            | "ubisoftconnectinstaller"
            | "ubisoftgamelauncherinstaller"
            | "autorun"
            | "unins000"
            | "uninstall"
            | "dxsetup"
            | "crashreporter"
            | "uplaycrashreporter"
            | "crashhandler"
            | "unrealcefsubprocess"
            | "accinstallhelper"
    ) || [
        "vcredist",
        "vc_redist",
        "dotnetfx",
        "beservice",
        "easyanticheat",
        "ue4prereq",
        "ue5prereq",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
        || ["installer", "uninstaller", "installhelper"]
            .iter()
            .any(|suffix| lower.ends_with(suffix))
}

/// Auxiliary game utilities (settings/config/updater apps) deprioritized behind real game
/// executables when falling back to `largest_program`.
fn is_utility_program(path: &Path) -> bool {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let lower = stem.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "settingsapplication" | "checkapplication" | "config" | "configuration"
    ) || lower.ends_with("updater")
}

/// The largest `.exe` in a game's folder that is not an installer, redistributable or staging
/// binary, preferring real game binaries over settings/updater tools.
fn largest_program(dir: &Path) -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = graphics::programs_by_size(dir)
        .into_iter()
        .filter(|program| {
            !program.components().any(|part| {
                SKIPPED_FOLDERS
                    .iter()
                    .any(|skip| part.as_os_str().eq_ignore_ascii_case(skip))
            }) && !is_installer_or_redist(program)
        })
        .collect();
    candidates
        .iter()
        .find(|program| !is_utility_program(program))
        .or_else(|| candidates.first())
        .cloned()
}

// ---------------------------------------------------------------------------------------------
// Configuration cache & artwork (`covers.rs`, `page_art.rs`)
// ---------------------------------------------------------------------------------------------

/// Ubisoft Connect's folder, asset cache folders, and game configurations an older/intermediate
/// launcher cached on disk.
pub(crate) struct Launcher {
    pub(crate) dir: PathBuf,
    /// Asset cache folders, newest/preferred first (`%ProgramData%\...\cache\assets`, then
    /// `<launcher>\cache\assets`).
    pub(crate) asset_dirs: Vec<PathBuf>,
    /// The YAML documents by install id; empty when there is no readable cache.
    pub(crate) configurations: HashMap<u64, String>,
}

impl Launcher {
    /// Ubisoft Connect's folder from the registry; `None` when it isn't installed.
    pub(crate) fn find() -> Option<Self> {
        let dir = Self::folder()?;
        let mut configurations = HashMap::new();
        // Check %LOCALAPPDATA% first (intermediate Ubisoft Connect), then <launcher>\cache.
        if let Some(local) = std::env::var_os("LOCALAPPDATA").map(|p| {
            PathBuf::from(p).join(r"Ubisoft Game Launcher\cache\configuration\configurations")
        }) && let Ok(bytes) = fs::read(local)
        {
            merge_cache(&mut configurations, parse_cache(&bytes));
        }
        if let Ok(bytes) = fs::read(dir.join(r"cache\configuration\configurations")) {
            merge_cache(&mut configurations, parse_cache(&bytes));
        }
        let mut asset_dirs = Vec::new();
        if let Some(program_data) = std::env::var_os("ProgramData") {
            let modern =
                PathBuf::from(program_data).join(r"Ubisoft\Ubisoft Game Launcher\cache\assets");
            if modern.is_dir() {
                asset_dirs.push(modern);
            }
        }
        let legacy = dir.join(r"cache\assets");
        if legacy.is_dir() {
            asset_dirs.push(legacy);
        }
        Some(Self {
            dir,
            asset_dirs,
            configurations,
        })
    }

    /// Ubisoft Connect's folder from the registry, without reading its cache; `None` when it isn't
    /// installed.
    pub(crate) fn folder() -> Option<PathBuf> {
        LAUNCHER_KEYS
            .iter()
            .find_map(|key_path| {
                LOCAL_MACHINE
                    .open(key_path)
                    .and_then(|key| key.get_string("InstallDir"))
                    .ok()
                    .and_then(|dir| install_dir(&dir))
                    .filter(|dir| dir.is_dir())
            })
            .or_else(|| {
                UNINSTALL_KEYS.iter().rev().find_map(|path| {
                    LOCAL_MACHINE
                        .open(format!(r"{path}\Uplay"))
                        .and_then(|key| key.get_string("InstallLocation"))
                        .ok()
                        .and_then(|dir| install_dir(&dir))
                        .filter(|dir| dir.is_dir())
                })
            })
    }

    fn configuration(&self, install_id: &str) -> Option<Configuration> {
        let yaml = self.configurations.get(&install_id.parse().ok()?)?;
        Some(parse_configuration(yaml))
    }

    fn asset_file(&self, name: &str) -> Option<PathBuf> {
        self.asset_dirs.iter().find_map(|dir| {
            let file = inside(dir, name)?;
            file.is_file().then_some(file)
        })
    }

    /// The launcher's own picture of a game (240 × 280), when cached on disk.
    pub(crate) fn cached_cover(&self, install_id: &str) -> Option<PathBuf> {
        let thumb = self.configuration(install_id)?.thumb?;
        self.asset_file(&thumb)
    }

    /// The launcher's locally cached hero background and transparent PNG logo, when present in
    /// `%ProgramData%\Ubisoft\Ubisoft Game Launcher\cache\assets` or `<launcher>\cache\assets`.
    pub(crate) fn cached_page_art(&self, install_id: &str) -> (Option<PathBuf>, Option<PathBuf>) {
        let Some(cfg) = self.configuration(install_id) else {
            return (None, None);
        };
        let background = cfg.background.as_deref().and_then(|f| self.asset_file(f));
        let logo = cfg.logo.as_deref().and_then(|f| self.asset_file(f));
        (background, logo)
    }

    /// Ubisoft CDN URLs for a game's hero background and logo.
    pub(crate) fn page_art_urls(&self, install_id: &str) -> ArtUrls {
        let Some(cfg) = self.configuration(install_id) else {
            return ArtUrls::default();
        };
        ArtUrls {
            background: cfg
                .background
                .as_deref()
                .and_then(asset_cdn_url)
                .into_iter()
                .collect(),
            logo: cfg
                .logo
                .as_deref()
                .and_then(asset_cdn_url)
                .into_iter()
                .collect(),
        }
    }
}

/// Ubisoft's public asset CDN URLs for a game's page art (hero background and logo).
pub(crate) fn page_art_urls(game: &Game) -> ArtUrls {
    let Some(id) = game.id.strip_prefix("ubisoft:") else {
        return ArtUrls::default();
    };
    Launcher::find().map_or_default(|launcher| launcher.page_art_urls(id))
}

/// Builds a safe CDN URL for a plain asset filename (`f01e7904….jpg`, `7973711b….png`).
fn asset_cdn_url(file_name: &str) -> Option<String> {
    let name = file_name.trim();
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.chars().any(char::is_control)
    {
        return None;
    }
    Some(format!("{ASSET_CDN_BASE}{}", percent_encode(name)))
}

/// A protobuf field's value, as far as the cache needs it.
enum Field<'a> {
    Number(u64),
    Bytes(&'a [u8]),
    /// A fixed 32 or 64-bit value: skipped.
    Fixed,
}

/// Reads protobuf fields off the front of `bytes`.
struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn varint(&mut self) -> Option<u64> {
        let mut value = 0;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = self.bytes.split_first()?;
            self.bytes = rest;
            value |= u64::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    fn take(&mut self, len: u64) -> Option<&'a [u8]> {
        let (taken, rest) = self.bytes.split_at_checked(usize::try_from(len).ok()?)?;
        self.bytes = rest;
        Some(taken)
    }

    /// The next field's number and value; `None` at the end, or where the data stops making sense.
    fn field(&mut self) -> Option<(u64, Field<'a>)> {
        let tag = self.varint()?;
        let value = match tag & 7 {
            0 => Field::Number(self.varint()?),
            1 => self.take(8).map(|_| Field::Fixed)?,
            2 => {
                let len = self.varint()?;
                Field::Bytes(self.take(len)?)
            }
            5 => self.take(4).map(|_| Field::Fixed)?,
            _ => return None,
        };
        Some((tag >> 3, value))
    }
}

fn yaml_has_start_game(yaml: &str) -> bool {
    let lines = yaml_lines(yaml);
    let root = under(&lines, &["root"]);
    !under(root, &["start_game"]).is_empty()
}

fn yaml_is_ulc(yaml: &str) -> bool {
    let lines = yaml_lines(yaml);
    let root = under(&lines, &["root"]);
    child(root, "is_ulc").is_some_and(|(line, _)| {
        line.value.eq_ignore_ascii_case("yes") || line.value.eq_ignore_ascii_case("true")
    })
}

/// Merges a fallback cache into `into`, preferring entries that contain `start_game`.
fn merge_cache(into: &mut HashMap<u64, String>, other: HashMap<u64, String>) {
    for (id, yaml) in other {
        let replace = match into.get(&id) {
            None => true,
            Some(existing) => !yaml_has_start_game(existing) && yaml_has_start_game(&yaml),
        };
        if replace {
            into.insert(id, yaml);
        }
    }
}

/// The cache's YAML documents by install id. Standalone older titles whose protobuf entry leaves
/// `install_id == 0` fall back to `uplay_id` (field 1) when their YAML defines `start_game` and
/// isn't marked `is_ulc`. When multiple entries share an install id (e.g. Assassin's Creed Unity
/// 720 alongside preload/edition records 1470 and 1473), the entry with `start_game` and matching
/// `uplay_id == install_id` wins regardless of order.
fn parse_cache(bytes: &[u8]) -> HashMap<u64, String> {
    // Track (rank, yaml) per id: (has_start_game, exact_id_match).
    let mut ranked: HashMap<u64, ((bool, bool), String)> = HashMap::new();
    let mut file = Reader { bytes };
    while let Some((number, field)) = file.field() {
        let (1, Field::Bytes(entry)) = (number, field) else {
            continue;
        };
        let mut entry = Reader { bytes: entry };
        let (mut uplay_id, mut install_id, mut yaml) = (0, 0, &[][..]);
        while let Some(field) = entry.field() {
            match field {
                (1, Field::Number(id)) => uplay_id = id,
                (2, Field::Number(id)) => install_id = id,
                (3, Field::Bytes(text)) => yaml = text,
                _ => {}
            }
        }
        if yaml.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(yaml).into_owned();
        let has_start = yaml_has_start_game(&text);
        let key = if install_id != 0 {
            install_id
        } else if uplay_id != 0 && has_start && !yaml_is_ulc(&text) {
            uplay_id
        } else {
            continue;
        };
        let rank = (has_start, uplay_id == key);
        let replace = match ranked.get(&key) {
            None => true,
            Some((prev_rank, _)) => rank > *prev_rank,
        };
        if replace {
            ranked.insert(key, (rank, text));
        }
    }
    ranked
        .into_iter()
        .map(|(id, (_, yaml))| (id, yaml))
        .collect()
}

/// What the scanner uses of a game's configuration.
#[derive(Debug, Default, PartialEq)]
struct Configuration {
    /// As the launcher shows it (`display_name`, else `name`), with ™ and ®.
    name: Option<String>,
    /// A file in `cache\assets` (240 × 280 thumbnail).
    thumb: Option<String>,
    /// A wide hero background in `cache\assets` (typically 1200 × 700).
    background: Option<String>,
    /// A transparent logo PNG in `cache\assets`.
    logo: Option<String>,
    /// A file in the launcher's `data`.
    icon: Option<String>,
    executables: Vec<Executable>,
}

/// One program of `root.start_game.online.executables` (or `offline.executables`).
#[derive(Debug, Default, PartialEq)]
struct Executable {
    /// `path.relative`: the program, under the working directory.
    relative: String,
    /// `path.register`: a Windows registry value naming the executable (e.g. Watch_Dogs).
    register: String,
    /// `working_directory.append`: a folder under the game's, or empty.
    append: String,
    arguments: String,
    /// What the launcher calls it: `shortcut_name`, else `description`, else `internal_name`.
    label: String,
}

/// One `key: value` line of a YAML block mapping.
#[derive(Debug)]
struct Line<'a> {
    /// The column of the key; for the first key of a list item, after its `- `.
    indent: usize,
    key: &'a str,
    value: String,
    /// The first key of a list item.
    item: bool,
}

/// The `key: value` lines of a YAML document; comments and anything else are skipped.
fn yaml_lines(yaml: &str) -> Vec<Line<'_>> {
    let mut lines = Vec::new();
    let mut item = false;
    for raw in strip_bom(yaml).lines() {
        let mut text = raw.trim_start_matches([' ', '\t']);
        let mut indent = raw.len() - text.len();
        // `- key: value` starts a list item, and so does a `-` on a line of its own.
        while let Some(rest) = text.strip_prefix('-')
            && (rest.is_empty() || rest.starts_with(' '))
        {
            let after = rest.trim_start_matches(' ');
            indent += text.len() - after.len();
            text = after;
            item = true;
        }
        let text = text.trim_end();
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        // The key ends at the first colon followed by a space or the line's end.
        let colon = text
            .match_indices(':')
            .map(|(at, _)| at)
            .find(|&at| text[at + 1..].is_empty() || text[at + 1..].starts_with(' '));
        let Some(colon) = colon else {
            // A plain list item (`- value`): not a mapping's first key.
            item = false;
            continue;
        };
        lines.push(Line {
            indent,
            key: text[..colon].trim().trim_matches(['"', '\'']),
            value: yaml_scalar(&text[colon + 1..]),
            item: std::mem::take(&mut item),
        });
    }
    lines
}

/// A scalar without its quotes: `"…"` (with `\"`), `'…'` (with `''`), or plain text up to a
/// ` #` comment.
fn yaml_scalar(text: &str) -> String {
    let text = text.trim();
    let mut out = String::new();
    if let Some(quoted) = text.strip_prefix('"') {
        let mut chars = quoted.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => out.extend(chars.next()),
                c => out.push(c),
            }
        }
    } else if let Some(quoted) = text.strip_prefix('\'') {
        let mut chars = quoted.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\'' if chars.peek() == Some(&'\'') => out.extend(chars.next()),
                '\'' => break,
                c => out.push(c),
            }
        }
    } else {
        out.push_str(text.split(" #").next().unwrap_or_default().trim_end());
    }
    out
}

/// The line of `block` named `key` among its top keys, with the lines under it.
fn child<'a, 'y>(block: &'a [Line<'y>], key: &str) -> Option<(&'a Line<'y>, &'a [Line<'y>])> {
    let indent = block.first()?.indent;
    let at = block
        .iter()
        .position(|line| line.indent == indent && line.key == key)?;
    let rest = &block[at + 1..];
    let end = rest
        .iter()
        .position(|line| line.indent <= indent)
        .unwrap_or(rest.len());
    Some((&block[at], &rest[..end]))
}

/// The lines under the key at `path` (`["root", "start_game"]`); empty when there is none.
fn under<'a, 'y>(mut lines: &'a [Line<'y>], path: &[&str]) -> &'a [Line<'y>] {
    for key in path {
        lines = child(lines, key).map_or(&[][..], |(_, under)| under);
    }
    lines
}

/// The items of a list of mappings: each starts at a `- key:` of the list's own indent.
fn items<'a, 'y>(list: &'a [Line<'y>]) -> Vec<&'a [Line<'y>]> {
    let Some(indent) = list.first().map(|line| line.indent) else {
        return Vec::new();
    };
    let starts: Vec<usize> = (0..list.len())
        .filter(|&at| list[at].item && list[at].indent == indent)
        .collect();
    starts
        .iter()
        .enumerate()
        .map(|(n, &start)| &list[start..starts.get(n + 1).copied().unwrap_or(list.len())])
        .collect()
}

/// The name, pictures and programs of a game's configuration document.
fn parse_configuration(yaml: &str) -> Configuration {
    let lines = yaml_lines(yaml);
    let root = under(&lines, &["root"]);
    let texts = under(&lines, &["localizations", "default"]);
    // A value can be a key of the default texts (`name: GAMENAME`).
    let text = |lines: &[Line], key: &str| {
        let value = &child(lines, key)?.0.value;
        let value = child(texts, value).map_or(value, |(line, _)| &line.value);
        (!value.is_empty()).then(|| value.clone())
    };
    let parse_execs = |list: &[Line]| -> Vec<Executable> {
        items(list)
            .into_iter()
            .filter_map(|item| {
                let path_block = under(item, &["path"]);
                let relative = text(path_block, "relative").unwrap_or_default();
                let register = text(path_block, "register").unwrap_or_default();
                if relative.is_empty() && register.is_empty() {
                    return None;
                }
                Some(Executable {
                    relative,
                    register,
                    append: text(under(item, &["working_directory"]), "append").unwrap_or_default(),
                    arguments: text(item, "arguments").unwrap_or_default(),
                    label: ["shortcut_name", "description", "internal_name"]
                        .into_iter()
                        .find_map(|key| text(item, key))
                        .unwrap_or_default(),
                })
            })
            .collect()
    };
    let mut executables = parse_execs(under(root, &["start_game", "online", "executables"]));
    if executables.is_empty() {
        executables = parse_execs(under(root, &["start_game", "offline", "executables"]));
    }
    Configuration {
        name: text(root, "display_name").or_else(|| text(root, "name")),
        thumb: text(root, "thumb_image"),
        background: text(root, "background_image"),
        logo: text(root, "logo_image"),
        icon: text(root, "icon_image"),
        executables,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Trimmed copies of real configuration documents.

    /// Install 232: values are keys of the default texts; two programs; the list's dashes at
    /// its key's own indent; LF line ends.
    const BEYOND_GOOD_AND_EVIL: &str = "version: 2.0
root:
  name: GAMENAME
  thumb_image: THUMBIMAGE
  background_image: BACKGROUNDIMAGE
  logo_image: LOGOIMAGE
  icon_image: ICONIMAGE
  background_color: 000000
  start_game:
    online:
      after_game_report_enabled: no
      executables:
      - path:
          relative: BGE.exe
        working_directory:
          register: HKEY_LOCAL_MACHINE\\SOFTWARE\\Ubisoft\\Beyond Good & Evil\\Install path
        internal_name: Game
        description: EXE_DESCRIPTION_1
      - path:
          relative: SettingsApplication.exe
        working_directory:
          register: HKEY_LOCAL_MACHINE\\SOFTWARE\\Ubisoft\\Beyond Good & Evil\\Install path
        internal_name: Settings
        description: EXE_DESCRIPTION_2
    offline:
      executables:
      - path:
          relative: Offline.exe
localizations:
  default:
    GAMENAME: \"Beyond Good and Evil™\"
    THUMBIMAGE: 3b7a697bedd6e12e81519f3bc1dcf5a4.jpg
    BACKGROUNDIMAGE: f770ec458a04cad5a9385d22a4d2d5ac.jpg
    LOGOIMAGE: d293e14f34074442c00e20065b4bebd8.png
    HELPURL: http://support.ubi.com
    ICONIMAGE: b210fc1356a7938eb80daf2278b160b7.ico
    EXE_DESCRIPTION_1: Game
    EXE_DESCRIPTION_2: Settings
  fr-FR:
    GAMENAME: \"Beyond Good and Evil™ (FR)\"
";

    /// Install 1848: CRLF; a folder under the game's and arguments; a `trial` block whose
    /// `arguments` is not the program's.
    const CHRONICLES_RUSSIA: &str = "version: 2.0\r\nroot:\r\n  name: Assassin’s Creed® Chronicles Russia\r\n  background_image: d4c5bb0f3cd230eabfafcd91803a2bc4.jpg\r\n  thumb_image: l1\r\n  logo_image: l2\r\n  help_url: http://support.ubi.com\r\n  icon_image: l3\r\n  start_game:\r\n    online:\r\n      overlay_required: yes\r\n      executables:\r\n      - shortcut_name: Assassin’s Creed® Chronicles Russia\r\n        path:\r\n          relative: ACCGame-Win32-Shipping.exe\r\n        trial:\r\n          arguments: -trial\r\n        working_directory:\r\n          register: HKEY_LOCAL_MACHINE\\SOFTWARE\\Ubisoft\\Launcher\\Installs\\1848\\InstallDir\r\n          append: Binaries\\Win32\r\n        arguments: -seekfreeloadingpcconsole\r\n        icon_image: 108bbb65468623a118dbd6bcb5680d0c.ico\r\n      pc_bang: {}\r\n    offline:\r\n      executables: []\r\nlocalizations:\r\n  default:\r\n    l1: 239ea35ca6be64d0e10120b818f567d4.jpg\r\n    l2: c807aee7461592d5504a1cab624165da.png\r\n    l3: ef399b53ac336806eba9582c6f93c0b0.ico\r\n  ru-RU:\r\n    l1: 25ff6b82460bfdc6f6c84e2f5df46dfc.jpg\r\n";

    /// Install 95: a quoted name; the list indented under its key; `path:` with a trailing
    /// space.
    const CHAOS_THEORY: &str = "# Splinter Cell
version: 2.0
root:
  name: \"Tom Clancy's Splinter Cell Chaos Theory™\"
  thumb_image: 5afce18505053ddcecd8f0cbfc8041e8.jpg
  icon_image: c6ab5b11d7dc4ad6372d63637fa0fd9c.ico
  start_game:
    online:
      executables:
        - path:
            relative: splintercell3.exe
          working_directory:
            register: HKEY_LOCAL_MACHINE\\SOFTWARE\\Ubisoft\\Tom Clancy's Splinter Cell Chaos Theory\\InstallDir
            append: system
";

    fn no_reg(_: &str) -> Option<String> {
        None
    }

    fn executable(relative: &str, append: &str, arguments: &str, label: &str) -> Executable {
        Executable {
            relative: relative.into(),
            register: String::new(),
            append: append.into(),
            arguments: arguments.into(),
            label: label.into(),
        }
    }

    #[test]
    fn reads_names_pictures_and_programs_of_a_configuration() {
        assert_eq!(
            parse_configuration(BEYOND_GOOD_AND_EVIL),
            Configuration {
                name: Some("Beyond Good and Evil™".into()),
                thumb: Some("3b7a697bedd6e12e81519f3bc1dcf5a4.jpg".into()),
                background: Some("f770ec458a04cad5a9385d22a4d2d5ac.jpg".into()),
                logo: Some("d293e14f34074442c00e20065b4bebd8.png".into()),
                icon: Some("b210fc1356a7938eb80daf2278b160b7.ico".into()),
                executables: vec![
                    executable("BGE.exe", "", "", "Game"),
                    executable("SettingsApplication.exe", "", "", "Settings"),
                ],
            }
        );
        assert_eq!(
            parse_configuration(CHRONICLES_RUSSIA),
            Configuration {
                name: Some("Assassin’s Creed® Chronicles Russia".into()),
                thumb: Some("239ea35ca6be64d0e10120b818f567d4.jpg".into()),
                background: Some("d4c5bb0f3cd230eabfafcd91803a2bc4.jpg".into()),
                logo: Some("c807aee7461592d5504a1cab624165da.png".into()),
                icon: Some("ef399b53ac336806eba9582c6f93c0b0.ico".into()),
                executables: vec![executable(
                    "ACCGame-Win32-Shipping.exe",
                    r"Binaries\Win32",
                    "-seekfreeloadingpcconsole",
                    "Assassin’s Creed® Chronicles Russia",
                )],
            }
        );
        assert_eq!(
            parse_configuration(CHAOS_THEORY),
            Configuration {
                name: Some("Tom Clancy's Splinter Cell Chaos Theory™".into()),
                thumb: Some("5afce18505053ddcecd8f0cbfc8041e8.jpg".into()),
                background: None,
                logo: None,
                icon: Some("c6ab5b11d7dc4ad6372d63637fa0fd9c.ico".into()),
                executables: vec![executable("splintercell3.exe", "system", "", "")],
            }
        );

        // display_name wins over name, UTF-8 BOM is stripped, path.register is preserved, and
        // offline.executables is used when online has none.
        let watch_dogs = "\u{feff}version: 2.0\nroot:\n  name: Watch_Dogs\n  display_name: Watch Dogs\n  start_game:\n    offline:\n      executables:\n      - path:\n          register: HKEY_LOCAL_MACHINE\\SOFTWARE\\Ubisoft\\Watch_Dogs\\Exe\n        working_directory:\n          append: bin\\\n";
        let cfg = parse_configuration(watch_dogs);
        assert_eq!(cfg.name.as_deref(), Some("Watch Dogs"));
        assert_eq!(
            cfg.executables,
            vec![Executable {
                relative: String::new(),
                register: r"HKEY_LOCAL_MACHINE\SOFTWARE\Ubisoft\Watch_Dogs\Exe".into(),
                append: r"bin\".into(),
                arguments: String::new(),
                label: String::new(),
            }]
        );
    }

    #[test]
    fn a_document_it_cannot_read_gives_nothing() {
        for yaml in [
            "",
            "not yaml at all",
            "root:\n  name: ''\n",
            "- a\n- b\n",
            "root: {}\n",
        ] {
            assert_eq!(
                parse_configuration(yaml),
                Configuration::default(),
                "{yaml:?}"
            );
        }
        // Quotes, doubled quotes, escapes and comments.
        assert_eq!(
            yaml_scalar(" 'Tom Clancy''s Rainbow Six® Siege' "),
            "Tom Clancy's Rainbow Six® Siege"
        );
        assert_eq!(yaml_scalar(r#""Say \"hi\"" # a comment"#), r#"Say "hi""#);
        assert_eq!(yaml_scalar("Anno 1800 # the trial"), "Anno 1800");
        assert_eq!(
            yaml_scalar("Prince of Persia: The Sands of Time™"),
            "Prince of Persia: The Sands of Time™"
        );
    }

    fn varint(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        while value >= 0x80 {
            out.push((value & 0x7F) as u8 | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
        out
    }

    /// One entry of the cache: `{ 1: id, 2: install id, 3: yaml }` as field 1 of the file.
    fn cache_entry(id: u64, install_id: u64, yaml: &str) -> Vec<u8> {
        let mut entry = [vec![0x08], varint(id), vec![0x10], varint(install_id)].concat();
        entry.extend(
            [
                vec![0x1A],
                varint(yaml.len() as u64),
                yaml.as_bytes().to_vec(),
            ]
            .concat(),
        );
        [vec![0x0A], varint(entry.len() as u64), entry].concat()
    }

    #[test]
    fn reads_the_cache_by_install_id() {
        let long = format!("root:\n  name: {}\n", "x".repeat(300));
        let rayman = "root:\n  name: Rayman Origins\n  start_game:\n    online:\n      executables:\n      - path:\n          relative: Rayman Origins.exe\n";
        let unity_dlc = "root:\n  name: Assassin's Creed Unity\n";
        let unity_base = "root:\n  name: Assassin's Creed Unity\n  start_game:\n    online:\n      executables:\n      - path:\n          relative: ACU.exe\n";
        let bytes = [
            cache_entry(232, 232, "root:\n  name: BGE\n"),
            // Far Cry 3: the Ubisoft id is not the install id.
            cache_entry(101, 46, "root:\n  name: Far Cry 3\n"),
            // No install id, no start_game (DLC): skipped.
            cache_entry(999, 0, "root:\n  name: DLC\n"),
            // No install id, marked is_ulc: skipped even if start_game were present.
            cache_entry(
                998,
                0,
                "root:\n  name: ULC\n  is_ulc: yes\n  start_game:\n    online: {}\n",
            ),
            // Standalone older game with install_id == 0 and start_game: kept under uplay_id.
            cache_entry(80, 0, rayman),
            // Duplicate install_id where preload/DLC precedes base game: start_game entry wins.
            cache_entry(1470, 720, unity_dlc),
            cache_entry(720, 720, unity_base),
            cache_entry(4553, 4553, ""),
            // A fixed 32-bit field nobody asked for is skipped.
            vec![0x15, 1, 2, 3, 4],
            cache_entry(13504, 13504, &long),
        ]
        .concat();
        let cache = parse_cache(&bytes);
        let mut ids: Vec<u64> = cache.keys().copied().collect();
        ids.sort_unstable();
        assert_eq!(ids, [46, 80, 232, 720, 13504]);
        assert_eq!(cache[&46], "root:\n  name: Far Cry 3\n");
        assert_eq!(cache[&80], rayman);
        assert_eq!(cache[&720], unity_base);
        assert_eq!(cache[&13504], long);
        // Cut short: what came before the cut.
        let cut = parse_cache(&bytes[..bytes.len() - 20]);
        assert_eq!(cut.len(), 4);
        assert!(parse_cache(b"\xFF\xFF\xFF").is_empty());
        assert!(parse_cache(&[]).is_empty());
    }

    fn temp_dir(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("GM-Ubisoft-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(file: &Path, len: usize) {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, vec![0; len]).unwrap();
    }

    #[test]
    fn a_game_plays_through_the_launcher_and_knows_its_program() {
        let root = temp_dir("game");
        let launcher = root.join("launcher");
        let dir = root.join("Beyond Good and Evil");
        write(&dir.join("BGE.exe"), 10);
        write(&dir.join("SettingsApplication.exe"), 50);
        write(
            &launcher.join(r"data\b210fc1356a7938eb80daf2278b160b7.ico"),
            1,
        );
        let configuration = parse_configuration(BEYOND_GOOD_AND_EVIL);
        let mut install = Install {
            id: "232".into(),
            dir: dir.clone(),
            display_name: "Beyond Good and Evil".into(),
            display_icon: Some(IconRef::file(root.join("missing.ico"))),
        };

        let game = build_game(&install, Some(&configuration), Some(&launcher), &no_reg).unwrap();
        assert_eq!(game.id, "ubisoft:232");
        assert_eq!(game.name, "Beyond Good and Evil");
        assert_eq!(game.store, Store::Ubisoft);
        assert_eq!(game.install_dir.as_deref(), Some(dir.as_path()));
        assert_eq!(game.launch, Launch::Uri("uplay://launch/232/0".into()));
        // The configuration's first program, not the largest one.
        assert_eq!(game.program, Some(dir.join("BGE.exe")));
        assert_eq!(
            game.alt_launches,
            [LaunchOption {
                label: "Settings".into(),
                launch: Launch::Exe {
                    path: dir.join("SettingsApplication.exe"),
                    args: String::new(),
                    working_dir: Some(dir.clone()),
                },
            }]
        );
        // The Uninstall entry's icon is gone: the configuration's, in the launcher's data.
        assert_eq!(
            game.icon,
            Some(IconRef::file(
                launcher.join(r"data\b210fc1356a7938eb80daf2278b160b7.ico")
            ))
        );

        // No Uninstall entry: the configuration's name without ™; no launcher: the program's icon.
        install.display_name.clear();
        install.display_icon = None;
        let game = build_game(&install, Some(&configuration), None, &no_reg).unwrap();
        assert_eq!(game.name, "Beyond Good and Evil");
        assert_eq!(game.icon, Some(IconRef::file(dir.join("BGE.exe"))));

        // No configuration (a current launcher): SettingsApplication.exe is deprioritized behind
        // BGE.exe even when larger.
        let game = build_game(&install, None, Some(&launcher), &no_reg).unwrap();
        assert_eq!(game.name, "Beyond Good and Evil");
        assert_eq!(game.program, Some(dir.join("BGE.exe")));
        assert!(game.alt_launches.is_empty());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn resolves_register_executables_and_expands_appid_arguments() {
        let root = temp_dir("reg-exe");
        let dir = root.join("Watch Dogs");
        let game_exe = dir.join(r"bin\watch_dogs.exe");
        let bench_exe = dir.join(r"bin\watch_dogs_bench.exe");
        write(&game_exe, 20);
        write(&bench_exe, 10);
        write(&root.join("outside.exe"), 99);

        let cfg = Configuration {
            name: Some("Watch Dogs".into()),
            executables: vec![
                Executable {
                    relative: String::new(),
                    register: r"HKEY_LOCAL_MACHINE\SOFTWARE\Ubisoft\Watch_Dogs\Exe".into(),
                    append: r"bin\".into(),
                    arguments: "/appid:{AppId}".into(),
                    label: "Watch Dogs".into(),
                },
                Executable {
                    relative: "watch_dogs_bench.exe".into(),
                    register: String::new(),
                    append: r"bin\".into(),
                    arguments: "/appid:{AppId} /benchmark".into(),
                    label: "Benchmark".into(),
                },
                // Registry path pointing outside install_dir is rejected.
                Executable {
                    relative: String::new(),
                    register: r"HKEY_LOCAL_MACHINE\SOFTWARE\Ubisoft\Watch_Dogs\Escape".into(),
                    append: String::new(),
                    arguments: String::new(),
                    label: "Escape".into(),
                },
            ],
            ..Default::default()
        };
        let install = Install {
            id: "274".into(),
            dir: dir.clone(),
            ..Default::default()
        };
        let reg = |spec: &str| {
            if spec.ends_with(r"\Exe") {
                Some("watch_dogs.exe".to_owned())
            } else if spec.ends_with(r"\Escape") {
                Some(root.join("outside.exe").to_string_lossy().into_owned())
            } else {
                None
            }
        };
        let game = build_game(&install, Some(&cfg), None, &reg).unwrap();
        assert_eq!(game.program.as_deref(), Some(game_exe.as_path()));
        assert_eq!(
            game.alt_launches,
            vec![LaunchOption {
                label: "Benchmark".into(),
                launch: Launch::Exe {
                    path: bench_exe,
                    args: "/appid:274 /benchmark".into(),
                    working_dir: Some(dir.join("bin")),
                },
            }]
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn programs_are_looked_for_under_the_games_folder_only() {
        let root = temp_dir("programs");
        let dir = root.join("Chronicles");
        let game_exe = dir.join(r"Binaries\Win32\ACCGame-Win32-Shipping.exe");
        write(&game_exe, 30);
        write(&dir.join(r"installer_resources\UplayInstaller.exe"), 60);
        write(&dir.join(r"uplay_download\Staged.exe"), 70);
        write(&dir.join(r"BattlEye\BEService_x64.exe"), 80);
        write(&dir.join("UplayInstaller.exe"), 85);
        write(&root.join("outside.exe"), 90);
        let install = Install {
            id: "1848".into(),
            dir: dir.clone(),
            ..Default::default()
        };

        let configuration = parse_configuration(CHRONICLES_RUSSIA);
        let game = build_game(&install, Some(&configuration), None, &no_reg).unwrap();
        assert_eq!(game.name, "Assassin’s Creed Chronicles Russia");
        assert_eq!(game.program.as_deref(), Some(game_exe.as_path()));
        assert!(game.alt_launches.is_empty());
        // Without the configuration: the largest program that is not an installer/staging/anti-cheat.
        let game = build_game(&install, None, None, &no_reg).unwrap();
        assert_eq!(game.name, "Chronicles");
        assert_eq!(game.program.as_deref(), Some(game_exe.as_path()));

        // A configuration can't point outside the game's folder.
        let outside = Configuration {
            executables: vec![
                executable(r"..\outside.exe", "", "", "Up"),
                executable("outside.exe", "..", "", "Up too"),
                executable(
                    &root.join("outside.exe").to_string_lossy(),
                    "",
                    "",
                    "Absolute",
                ),
            ],
            ..Default::default()
        };
        let game = build_game(&install, Some(&outside), None, &no_reg).unwrap();
        assert_eq!(game.program.as_deref(), Some(game_exe.as_path()));
        assert!(game.alt_launches.is_empty());
        assert_eq!(
            inside(&dir, "Binaries/Win32/"),
            Some(dir.join(r"Binaries\Win32"))
        );
        assert_eq!(inside(&dir, ""), Some(dir.clone()));
        assert_eq!(inside(&dir, r"C:\Windows"), None);
        assert_eq!(inside(&dir, r"\\server\share"), None);

        // An empty folder or leftover folder with only installers is rejected as a ghost install.
        let empty = Install {
            id: "7".into(),
            dir: root.join("Empty"),
            ..Default::default()
        };
        fs::create_dir_all(&empty.dir).unwrap();
        assert!(build_game(&empty, None, None, &no_reg).is_none());
        write(&empty.dir.join("UplayInstaller.exe"), 100);
        assert!(build_game(&empty, None, None, &no_reg).is_none());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn registry_folders_become_paths() {
        let dir = |value: &str| install_dir(value).map(|dir| dir.to_string_lossy().into_owned());
        assert_eq!(
            dir("C:/Program Files (x86)/Ubisoft/Ubisoft Game Launcher/games/Child of Light/"),
            Some(
                r"C:\Program Files (x86)\Ubisoft\Ubisoft Game Launcher\games\Child of Light".into()
            )
        );
        assert_eq!(
            dir(r#""D:\Games\Anno 1800\""#),
            Some(r"D:\Games\Anno 1800".into())
        );
        assert_eq!(dir("E:/"), Some(r"E:\".into()));
        assert_eq!(dir("  "), None);
    }

    #[test]
    fn the_launchers_cached_assets_and_cdn_urls() {
        let root = temp_dir("cover");
        let program_data_assets = root.join(r"programdata\assets");
        let legacy_assets = root.join(r"cache\assets");
        let thumb = legacy_assets.join("3b7a697bedd6e12e81519f3bc1dcf5a4.jpg");
        let bg = program_data_assets.join("f770ec458a04cad5a9385d22a4d2d5ac.jpg");
        let logo = program_data_assets.join("d293e14f34074442c00e20065b4bebd8.png");
        write(&thumb, 1);
        write(&bg, 1);
        write(&logo, 1);
        let launcher = Launcher {
            dir: root.clone(),
            asset_dirs: vec![program_data_assets, legacy_assets],
            configurations: HashMap::from([
                (232, BEYOND_GOOD_AND_EVIL.to_owned()),
                // Its picture was never downloaded.
                (95, CHAOS_THEORY.to_owned()),
                (
                    7,
                    "root:\n  thumb_image: ..\\..\\secret.jpg\n  background_image: ../escape.jpg\n"
                        .to_owned(),
                ),
            ]),
        };
        assert_eq!(launcher.cached_cover("232"), Some(thumb));
        assert_eq!(launcher.cached_page_art("232"), (Some(bg), Some(logo)));
        assert_eq!(launcher.cached_cover("95"), None);
        assert_eq!(launcher.cached_page_art("95"), (None, None));
        assert_eq!(launcher.cached_cover("7"), None);
        assert_eq!(launcher.cached_page_art("7"), (None, None));
        assert_eq!(launcher.cached_cover("1848"), None);
        assert_eq!(launcher.cached_cover("abc"), None);

        let urls = launcher.page_art_urls("232");
        assert_eq!(
            urls.background,
            [
                "https://ubistatic3-a.akamaihd.net/orbit/uplay_launcher_3_0/assets/f770ec458a04cad5a9385d22a4d2d5ac.jpg"
            ]
        );
        assert_eq!(
            urls.logo,
            [
                "https://ubistatic3-a.akamaihd.net/orbit/uplay_launcher_3_0/assets/d293e14f34074442c00e20065b4bebd8.png"
            ]
        );
        assert!(launcher.page_art_urls("7").background.is_empty());
        fs::remove_dir_all(&root).unwrap();
    }
}
