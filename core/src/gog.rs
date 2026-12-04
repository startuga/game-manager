//! Finds games installed through GOG, by GOG Galaxy or by GOG's offline installers.
//!
//! Both write one registry key per installed game under `HKLM\SOFTWARE\WOW6432Node\GOG.com\Games`
//! (the 64-bit `HKLM\SOFTWARE\GOG.com\Games` view is checked too). Each game folder also holds a
//! `goggame-<gameId>.info` JSON file whose play tasks say how to start it, and GOG Galaxy's
//! `%ProgramData%\GOG.com\Galaxy\config.json` names library folders where registry-less portable
//! GOG folders can also live.
//!
//! The default Play action starts the game directly (GOG games are DRM-free), preferring primary
//! non-hidden executable tasks matching the installed language and 64-bit OS. When GOG Galaxy is
//! installed, "Play via Galaxy" is offered in `alt_launches` for playtime tracking and cloud saves,
//! alongside any other visible executable play tasks (such as Safe Mode, configuration tools, or
//! alternate builds).
//!
//! Cover art (for `covers.rs`): GOG Galaxy's own copy in its web cache, else the box art's
//! address from GOG's public API. The game page's art (for `page_art.rs`) the same way: Galaxy's
//! background, and the API's `galaxyBackgroundImage` and `logo`.

use crate::page_art::ArtUrls;
use crate::text::search_name;
use crate::{Error, Game, IconRef, Launch, LaunchOption, Result, Store, folder_key, has_extension};
use serde::Deserialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// The store's own programs, never a game's: play tracking doesn't count them (`play`).
pub(crate) const CLIENT_PROGRAMS: &[&str] = &[
    "GalaxyClient.exe",
    "GalaxyClientService.exe",
    "GalaxyCommunication.exe",
    "GOG Galaxy Notifications Renderer.exe",
];

const GAMES_KEYS: [&str; 2] = [
    r"SOFTWARE\WOW6432Node\GOG.com\Games",
    r"SOFTWARE\GOG.com\Games",
];
/// The keys that list GOG's games, for `watch`.
pub(crate) const WATCHED_KEYS: &[&str] = &GAMES_KEYS;
const GALAXY_KEYS: [&str; 2] = [
    r"SOFTWARE\WOW6432Node\GOG.com\GalaxyClient",
    r"SOFTWARE\GOG.com\GalaxyClient",
];

/// The registry values the scanner uses from `GOG.com\Games\<gameId>`.
#[derive(Default)]
struct RegistryEntry {
    game_id: String,
    name: String,
    path: String,
    exe: String,
    launch_param: String,
    working_dir: String,
    depends_on: String,
    lang_code: String,
}

/// `goggame-<gameId>.info`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Info {
    #[serde(default)]
    game_id: String,
    #[serde(default)]
    root_game_id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    languages: Vec<String>,
    #[serde(default)]
    play_tasks: Vec<PlayTask>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlayTask {
    #[serde(default)]
    is_primary: bool,
    #[serde(default)]
    is_hidden: bool,
    #[serde(default)]
    name: String,
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    arguments: String,
    #[serde(default)]
    working_dir: String,
    /// `game`, `launcher`, `tool`, `document`, `other`…
    #[serde(default)]
    category: String,
    #[serde(default)]
    languages: Vec<String>,
    #[serde(default)]
    os_bitness: Vec<String>,
}

/// `%ProgramData%\GOG.com\Galaxy\config.json` (only the library path fields).
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct GalaxyConfig {
    #[serde(default)]
    library_path: String,
    #[serde(default)]
    installation_paths: Vec<String>,
}

/// Configured GOG Galaxy library folders, for `watch` and registry-less fallback scanning.
pub(crate) fn watched_folders() -> Vec<PathBuf> {
    galaxy_library_dirs()
}

/// Reads GOG's `savegamefolder` registry value for `product_id`, when the installer recorded one.
pub(crate) fn save_folder(product_id: &str) -> Option<PathBuf> {
    if product_id.is_empty() || product_id.contains(['\\', '/']) {
        return None;
    }
    for games_key in GAMES_KEYS {
        let Ok(key) = windows_registry::LOCAL_MACHINE.open(format!(r"{games_key}\{product_id}"))
        else {
            continue;
        };
        if let Ok(raw) = key.get_string("savegamefolder") {
            let path = trim_registry_path(&raw);
            if !path.as_os_str().is_empty() {
                return Some(path);
            }
        }
    }
    None
}

/// Scans the GOG registry keys (and configured GOG Galaxy library folders for registry-less
/// portable installs) for installed games.
pub fn scan() -> Result<Vec<Game>> {
    let galaxy = galaxy_client();
    let mut games = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut seen_dirs: HashSet<String> = HashSet::new();

    for games_key_path in GAMES_KEYS {
        let Ok(games_key) = windows_registry::LOCAL_MACHINE.open(games_key_path) else {
            continue;
        };
        let Ok(ids) = games_key.keys() else {
            continue;
        };
        for id in ids {
            if !seen_ids.insert(id.to_ascii_lowercase()) {
                continue;
            }
            let Ok(key) = games_key.open(&id) else {
                continue;
            };
            let get = |name: &str| key.get_string(name).unwrap_or_default();
            let entry = RegistryEntry {
                name: get("gameName"),
                path: get("path"),
                exe: get("exe"),
                launch_param: get("launchParam"),
                working_dir: get("workingDir"),
                depends_on: get("dependsOn"),
                lang_code: get("lang_code"),
                game_id: id,
            };

            let dir = trim_registry_path(&entry.path);
            if dir.as_os_str().is_empty() || !dir.is_dir() {
                continue;
            }
            let dir_key = folder_key(&dir);
            if seen_dirs.contains(&dir_key) {
                continue;
            }
            let info = fs::read_to_string(dir.join(format!("goggame-{}.info", entry.game_id)))
                .ok()
                .and_then(|text| parse_info(&text));
            if let Some(mut game) = build_game(&entry, info.as_ref(), galaxy.as_deref(), &|path| {
                path.is_file()
            }) {
                let ico = dir.join(format!("goggame-{}.ico", entry.game_id));
                if ico.is_file() {
                    game.icon = Some(IconRef::file(ico));
                }
                seen_dirs.insert(dir_key);
                games.push(game);
            }
        }
    }

    // Fallback: portable / moved GOG folders inside Galaxy's configured library directories.
    for library in galaxy_library_dirs() {
        for game in scan_library_dir(&library, galaxy.as_deref(), &seen_ids, &seen_dirs) {
            if let Some(id) = game.id.strip_prefix("gog:") {
                seen_ids.insert(id.to_ascii_lowercase());
            }
            if let Some(dir) = &game.install_dir {
                seen_dirs.insert(folder_key(dir));
            }
            games.push(game);
        }
    }

    Ok(games)
}

/// Scans immediate subdirectories of a GOG library folder for registry-less `goggame-<id>.info`
/// installs, skipping DLCs and entries already discovered via the registry.
fn scan_library_dir(
    library: &Path,
    galaxy: Option<&Path>,
    seen_ids: &HashSet<String>,
    seen_dirs: &HashSet<String>,
) -> Vec<Game> {
    let Ok(entries) = fs::read_dir(library) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut local_ids = seen_ids.clone();
    let mut local_dirs = seen_dirs.clone();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let dir_key = folder_key(&dir);
        if local_dirs.contains(&dir_key) {
            continue;
        }
        let Ok(files) = fs::read_dir(&dir) else {
            continue;
        };
        let mut info_files: Vec<(String, PathBuf)> = files
            .flatten()
            .filter_map(|file| {
                let path = file.path();
                let name = path.file_name()?.to_str()?;
                let id = info_file_game_id(name)?;
                Some((id.to_owned(), path))
            })
            .collect();
        info_files.sort_by(|a, b| a.0.cmp(&b.0));

        for (file_id, info_path) in info_files {
            let Ok(text) = fs::read_to_string(&info_path) else {
                continue;
            };
            let Some(info) = parse_info(&text) else {
                continue;
            };
            let game_id = if info.game_id.trim().is_empty() {
                file_id
            } else {
                info.game_id.trim().to_owned()
            };
            if local_ids.contains(&game_id.to_ascii_lowercase()) {
                continue;
            }
            let synthetic = RegistryEntry {
                game_id: game_id.clone(),
                path: dir.to_string_lossy().into_owned(),
                ..Default::default()
            };
            if let Some(mut game) =
                build_game(&synthetic, Some(&info), galaxy, &|path| path.is_file())
            {
                let ico = dir.join(format!("goggame-{game_id}.ico"));
                if ico.is_file() {
                    game.icon = Some(IconRef::file(ico));
                }
                local_ids.insert(game_id.to_ascii_lowercase());
                local_dirs.insert(dir_key);
                found.push(game);
                break;
            }
        }
    }
    found
}

/// Extracts `<gameId>` from `goggame-<gameId>.info` when `<gameId>` is non-empty ASCII digits.
fn info_file_game_id(file_name: &str) -> Option<&str> {
    let rest = file_name
        .get(.."goggame-".len())
        .filter(|prefix| prefix.eq_ignore_ascii_case("goggame-"))
        .and_then(|_| file_name.get("goggame-".len()..))?;
    let id = rest
        .len()
        .checked_sub(".info".len())
        .filter(|&end| rest[end..].eq_ignore_ascii_case(".info"))
        .map(|end| &rest[..end])?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

/// Parses configured GOG library directories from `%ProgramData%\GOG.com\Galaxy\config.json`.
fn galaxy_library_dirs() -> Vec<PathBuf> {
    let Some(program_data) = std::env::var_os("ProgramData") else {
        return Vec::new();
    };
    let config_path = PathBuf::from(program_data).join(r"GOG.com\Galaxy\config.json");
    let Ok(text) = fs::read_to_string(&config_path) else {
        return Vec::new();
    };
    parse_galaxy_library_dirs(&text)
        .into_iter()
        .filter(|dir| dir.is_dir())
        .collect()
}

fn parse_galaxy_library_dirs(text: &str) -> Vec<PathBuf> {
    let Ok(config) = serde_json::from_str::<GalaxyConfig>(text.trim_prefix('\u{feff}')) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = Vec::new();
    for raw in std::iter::once(config.library_path).chain(config.installation_paths) {
        let dir = trim_registry_path(&raw);
        let key = folder_key(&dir);
        if !key.is_empty() && !dirs.iter().any(|existing| folder_key(existing) == key) {
            dirs.push(dir);
        }
    }
    dirs
}

/// Locates `GalaxyClient.exe`, if GOG Galaxy is installed.
fn galaxy_client() -> Option<PathBuf> {
    for galaxy_key in GALAXY_KEYS {
        let Ok(key) = windows_registry::LOCAL_MACHINE.open(galaxy_key) else {
            continue;
        };
        let Ok(dir) = key.open("paths").and_then(|p| p.get_string("client")) else {
            continue;
        };
        let dir = trim_registry_path(&dir);
        if dir.as_os_str().is_empty() {
            continue;
        }
        let exe = key
            .get_string("clientExecutable")
            .ok()
            .map(|raw| raw.trim().trim_matches('"').trim().to_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "GalaxyClient.exe".to_owned());
        let path = dir.join(exe);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn parse_info(text: &str) -> Option<Info> {
    serde_json::from_str(text.trim_prefix('\u{feff}')).ok()
}

fn trim_registry_path(raw: &str) -> PathBuf {
    PathBuf::from(raw.trim().trim_matches('"').trim().replace('/', "\\"))
}

/// Joins `relative` inside `dir`, normalizing slashes and rejecting traversal (`..`), drive
/// prefixes, and root paths. Empty `relative` resolves to `dir` when `allow_empty` is true.
fn join_inside(dir: &Path, relative: &str, allow_empty: bool) -> Option<PathBuf> {
    let normalized = relative.trim().replace('/', "\\");
    if normalized.is_empty() {
        return allow_empty.then(|| dir.to_path_buf());
    }
    // A leading slash/backslash on a relative task path would discard `dir` on Windows `Path::join`.
    if normalized.starts_with('\\') {
        return None;
    }
    let mut joined = dir.to_path_buf();
    let mut pushed = false;
    for component in Path::new(&normalized).components() {
        match component {
            Component::Normal(part) => {
                joined.push(part);
                pushed = true;
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (pushed || allow_empty).then_some(joined)
}

fn is_launchable_extension(path: &Path) -> bool {
    has_extension(path, &["exe", "bat", "cmd"])
}

fn installed_languages<'a>(entry: &'a RegistryEntry, info: Option<&'a Info>) -> Vec<&'a str> {
    let mut langs = Vec::new();
    if let Some(info) = info {
        for lang in &info.languages {
            let trimmed = lang.trim();
            if !trimmed.is_empty() {
                langs.push(trimmed);
            }
        }
    }
    let reg = entry.lang_code.trim();
    if !reg.is_empty() && !langs.iter().any(|l| l.eq_ignore_ascii_case(reg)) {
        langs.push(reg);
    }
    langs
}

fn language_matches(task_lang: &str, installed: &str) -> bool {
    if task_lang.eq_ignore_ascii_case(installed) {
        return true;
    }
    fn primary(code: &str) -> &str {
        code.split(['-', '_']).next().unwrap_or(code)
    }
    primary(task_lang).eq_ignore_ascii_case(primary(installed))
}

fn task_matches_language(task: &PlayTask, installed: &[&str]) -> bool {
    if task.languages.is_empty() || installed.is_empty() {
        return true;
    }
    task.languages.iter().any(|lang| {
        let lang = lang.trim();
        lang == "*" || installed.iter().any(|inst| language_matches(lang, inst))
    })
}

/// Prefers dedicated 64-bit tasks (`0`), then universal/unspecified (`1`), then 32-bit only (`2`).
fn bitness_rank(task: &PlayTask) -> u8 {
    if task.os_bitness.is_empty() {
        return 1;
    }
    let has_64 = task.os_bitness.iter().any(|b| b.trim() == "64");
    let has_32 = task.os_bitness.iter().any(|b| b.trim() == "32");
    match (has_64, has_32) {
        (true, false) => 0,
        (true, true) | (false, false) => 1,
        (false, true) => 2,
    }
}

fn task_launch(task: &PlayTask, dir: &Path, file_exists: &dyn Fn(&Path) -> bool) -> Option<Launch> {
    if !task.kind.eq_ignore_ascii_case("FileTask") || task.category.eq_ignore_ascii_case("document")
    {
        return None;
    }
    let path = join_inside(dir, &task.path, false)?;
    if !is_launchable_extension(&path) || !file_exists(&path) {
        return None;
    }
    let working_dir =
        join_inside(dir, &task.working_dir, true).unwrap_or_else(|| dir.to_path_buf());
    Some(Launch::Exe {
        path,
        args: task.arguments.trim().to_owned(),
        working_dir: Some(working_dir),
    })
}

fn same_launch(a: &Launch, b: &Launch) -> bool {
    match (a, b) {
        (
            Launch::Exe {
                path: pa,
                args: aa,
                working_dir: wa,
            },
            Launch::Exe {
                path: pb,
                args: ab,
                working_dir: wb,
            },
        ) => {
            folder_key(pa) == folder_key(pb)
                && aa == ab
                && wa.as_deref().map(folder_key) == wb.as_deref().map(folder_key)
        }
        _ => a == b,
    }
}

/// Strips `prefix` from `text` matching case-insensitively on a non-alphanumeric boundary.
fn strip_prefix_boundary<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let mut text_chars = text.char_indices().peekable();
    for p in prefix.chars() {
        let (_, t) = text_chars.next()?;
        if !t.to_lowercase().eq(p.to_lowercase()) {
            return None;
        }
    }
    let rest = match text_chars.peek() {
        Some(&(idx, next)) if !next.is_alphanumeric() => &text[idx..],
        Some(_) => return None,
        None => "",
    };
    Some(rest)
}

/// Capitalizes the leading ASCII letter of a plain lowercase phrase unwrapped from parentheses
/// (e.g. `"original executable"` -> `"Original executable"`), leaving short technical tags like
/// `"x86"` or `"dx11"` untouched.
fn tidy_unwrapped_label(text: &str) -> String {
    let first_word = text.split_whitespace().next().unwrap_or_default();
    let should_cap = first_word.len() > 3 && first_word.bytes().all(|b| b.is_ascii_lowercase());
    if !should_cap {
        return text.to_owned();
    }
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// Builds a concise label for a secondary GOG `playTasks` entry by stripping the repeated game or
/// primary task title prefix when present.
fn alt_task_label(raw_name: &str, prefixes: &[&str], path: &Path) -> String {
    let clean = search_name(raw_name);
    if !clean.is_empty() {
        for prefix in prefixes {
            let clean_prefix = search_name(prefix);
            if clean_prefix.is_empty() {
                continue;
            }
            if let Some(rest) = strip_prefix_boundary(&clean, &clean_prefix) {
                let trimmed = rest
                    .trim_start_matches([' ', '-', ':', '–', '—', '|'])
                    .trim();
                if let Some(inner) = trimmed
                    .strip_prefix('(')
                    .and_then(|s| s.strip_suffix(')'))
                    .filter(|s| !s.contains(['(', ')']))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return tidy_unwrapped_label(inner);
                }
                if !trimmed.is_empty() {
                    return trimmed.to_owned();
                }
            }
        }
        return clean;
    }
    path.file_stem()
        .map_or_default(|stem| stem.to_string_lossy().into_owned())
}

/// Combines a registry entry and its `.info` file into a game, or `None` for DLC and entries
/// with nothing existing to launch.
fn build_game(
    entry: &RegistryEntry,
    info: Option<&Info>,
    galaxy: Option<&Path>,
    file_exists: &dyn Fn(&Path) -> bool,
) -> Option<Game> {
    // DLC is registered as depending on its base game, and its .info names a different root game.
    if !entry.depends_on.trim().is_empty() {
        return None;
    }
    if let Some(info) = info
        && !info.root_game_id.trim().is_empty()
        && info.root_game_id.trim() != entry.game_id
    {
        return None;
    }

    let dir = trim_registry_path(&entry.path);
    if dir.as_os_str().is_empty() {
        return None;
    }
    let langs = installed_languages(entry, info);
    let primary_selection =
        info.and_then(|info| primary_task_launch(info, &dir, &langs, file_exists));
    let (launch, primary_name) = match primary_selection {
        Some((launch, primary_name)) => (launch, primary_name),
        None => (registry_launch(entry, file_exists)?, String::new()),
    };

    let name = [entry.name.trim(), info.map_or("", |info| info.name.trim())]
        .into_iter()
        .find(|name| !name.is_empty())
        .map(str::to_owned)
        .or_else(|| dir.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| entry.game_id.clone());

    let mut alt_launches = galaxy.map_or_default(|client| {
        vec![LaunchOption {
            label: "Play via Galaxy".to_owned(),
            launch: galaxy_launch(client, &entry.game_id, &dir.to_string_lossy()),
        }]
    });
    if let Some(info) = info {
        let prefixes = [primary_name.as_str(), name.as_str()];
        for task in &info.play_tasks {
            if task.is_hidden || !task_matches_language(task, &langs) {
                continue;
            }
            let Some(task_launch) = task_launch(task, &dir, file_exists) else {
                continue;
            };
            if same_launch(&launch, &task_launch) {
                continue;
            }
            let path = match &task_launch {
                Launch::Exe { path, .. } => path.as_path(),
                Launch::Uri(_) => continue,
            };
            let label = alt_task_label(&task.name, &prefixes, path);
            let duplicate = alt_launches.iter().any(|other| {
                same_launch(&other.launch, &task_launch) || other.label.eq_ignore_ascii_case(&label)
            });
            if !duplicate && !label.is_empty() {
                alt_launches.push(LaunchOption {
                    label,
                    launch: task_launch,
                });
            }
        }
    }

    let program = info.and_then(|info| game_program(info, &dir, &langs, file_exists));

    Some(Game {
        id: format!("gog:{}", entry.game_id),
        name,
        store: Store::Gog,
        install_dir: Some(dir),
        launch,
        alt_launches,
        icon: None,
        program,
        arch: None,
        edits: None,
        pinned: None,
        hidden: false,
        installed: None,
    })
}

/// The game's own program when Play starts a launcher (or the primary `game` task itself): prefers
/// an `isPrimary` `game` task first, then matching language and 64-bit, while still allowing
/// `isHidden` `game` tasks (Witcher 3's primary task is `REDprelauncher.exe`, a launcher, while its
/// hidden game task starts `bin\x64_dx12\witcher3.exe`). `None` lets Play's program count.
fn game_program(
    info: &Info,
    dir: &Path,
    installed_langs: &[&str],
    file_exists: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    info.play_tasks
        .iter()
        .enumerate()
        .filter(|(_, task)| {
            task.kind.eq_ignore_ascii_case("FileTask") && task.category.eq_ignore_ascii_case("game")
        })
        .filter_map(|(idx, task)| {
            let path = join_inside(dir, &task.path, false)?;
            (has_extension(&path, &["exe"]) && file_exists(&path)).then_some((idx, task, path))
        })
        .min_by_key(|(idx, task, _)| {
            (
                !task.is_primary,
                !task_matches_language(task, installed_langs),
                bitness_rank(task),
                *idx,
            )
        })
        .map(|(_, _, path)| path)
}

/// The `.info` file's primary executable file task, ranked by `isPrimary`, visibility, installed
/// language, 64-bit preference, and category (never picking `document` or missing files).
fn primary_task_launch(
    info: &Info,
    dir: &Path,
    installed_langs: &[&str],
    file_exists: &dyn Fn(&Path) -> bool,
) -> Option<(Launch, String)> {
    info.play_tasks
        .iter()
        .enumerate()
        .filter_map(|(idx, task)| {
            let launch = task_launch(task, dir, file_exists)?;
            Some((idx, task, launch))
        })
        .min_by_key(|(idx, task, _)| {
            let tool_like = task.category.eq_ignore_ascii_case("tool")
                || task.category.eq_ignore_ascii_case("other");
            (
                !task.is_primary,
                task.is_hidden,
                !task_matches_language(task, installed_langs),
                bitness_rank(task),
                tool_like,
                *idx,
            )
        })
        .map(|(_, task, launch)| (launch, task.name.clone()))
}

/// Fallback when there is no usable `.info` file.
fn registry_launch(entry: &RegistryEntry, file_exists: &dyn Fn(&Path) -> bool) -> Option<Launch> {
    let path = trim_registry_path(&entry.exe);
    if path.as_os_str().is_empty() || !file_exists(&path) {
        return None;
    }
    let working_dir = [entry.working_dir.as_str(), entry.path.as_str()]
        .into_iter()
        .map(trim_registry_path)
        .find(|dir| !dir.as_os_str().is_empty());
    Some(Launch::Exe {
        path,
        args: entry.launch_param.trim().to_owned(),
        working_dir,
    })
}

fn galaxy_launch(client: &Path, game_id: &str, game_dir: &str) -> Launch {
    // Strip trailing slashes except for a bare drive root (`D:\`), and escape quotes or trailing
    // backslashes so they cannot break out of `/path="..."`.
    let trimmed = game_dir.trim_end_matches(['\\', '/']);
    let kept = if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
        format!("{trimmed}\\")
    } else {
        trimmed.to_owned()
    };
    let quoted = crate::shortcut::quote_arg(&kept);
    Launch::Exe {
        path: client.to_path_buf(),
        args: format!(r#"/command=runGame /gameId={game_id} /path="{quoted}""#),
        working_dir: client.parent().map(Path::to_path_buf),
    }
}

// ---------------------------------------------------------------------------------------------
// Cover art (`covers.rs`)
// ---------------------------------------------------------------------------------------------

/// How GOG Galaxy names a game's vertical cover (342 × 482, WebP) in its web cache.
const GALAXY_COVER: &str = "_glx_vertical_cover.webp";
/// How it names the background across the top of a game's page there (WebP).
const GALAXY_BACKGROUND: &str = "_glx_bg_top_padding_7.webp";

/// `%ProgramData%\GOG.com\Galaxy\webcache`, where GOG Galaxy keeps the pictures it shows.
pub(crate) fn galaxy_webcache() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("ProgramData")?).join(r"GOG.com\Galaxy\webcache");
    dir.is_dir().then_some(dir)
}

/// GOG Galaxy's own copy of a game's vertical cover:
/// `<webcache>\<user id>\gog\<product id>\<hash>_glx_vertical_cover.webp`. The newest, when
/// several users' folders hold one.
pub(crate) fn cached_cover(webcache: &Path, product_id: &str) -> Option<PathBuf> {
    galaxy_file(webcache, product_id, GALAXY_COVER)
}

/// GOG Galaxy's own copy of the background across the top of a game's page, beside its cover.
pub(crate) fn cached_background(webcache: &Path, product_id: &str) -> Option<PathBuf> {
    galaxy_file(webcache, product_id, GALAXY_BACKGROUND)
}

/// The newest file whose name ends with `suffix` in any user's folder of the game.
fn galaxy_file(webcache: &Path, product_id: &str, suffix: &str) -> Option<PathBuf> {
    fs::read_dir(webcache)
        .ok()?
        .flatten()
        .filter_map(|user| fs::read_dir(user.path().join("gog").join(product_id)).ok())
        .flat_map(|files| files.flatten())
        .filter(|file| file.file_name().to_string_lossy().ends_with(suffix))
        .filter_map(|file| {
            let modified = file.metadata().ok()?.modified().ok()?;
            Some((modified, file.path()))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, path)| path)
}

/// The address of a game's box art (JPEG, 342 × 482), asked of GOG's public API; `None` when it
/// lists none. Blocking.
pub(crate) fn cover_url(product_id: &str) -> Result<Option<String>> {
    Ok(parse_cover_url(&game_links(product_id)?))
}

/// The addresses of a game's page art from GOG's public API: Galaxy's background (2560 × 670 for
/// The Witcher 3), else the store page's, and the logo (a 1600 × 740 PNG). Blocking.
pub(crate) fn page_art_urls(product_id: &str) -> Result<ArtUrls> {
    Ok(parse_page_art_urls(&game_links(product_id)?))
}

/// What GOG's public API says of a game, with `_links` to its pictures. Blocking.
fn game_links(product_id: &str) -> Result<serde_json::Value> {
    let url = format!("https://api.gog.com/v2/games/{product_id}?locale=en-US");
    let answer = crate::http::get(&url)?;
    serde_json::from_slice(&answer).map_err(|source| Error::WebJson {
        url: url.clone(),
        source,
    })
}

/// `_links.boxArtImage.href`.
fn parse_cover_url(answer: &serde_json::Value) -> Option<String> {
    link(answer, "boxArtImage")
}

/// `_links.galaxyBackgroundImage`, else `_links.backgroundImage`; `_links.logo`.
fn parse_page_art_urls(answer: &serde_json::Value) -> ArtUrls {
    ArtUrls {
        background: ["galaxyBackgroundImage", "backgroundImage"]
            .iter()
            .filter_map(|name| link(answer, name))
            .collect(),
        logo: link(answer, "logo").into_iter().collect(),
    }
}

/// `_links.<name>.href`, when it is an `https` address.
fn link(answer: &serde_json::Value, name: &str) -> Option<String> {
    answer["_links"][name]["href"]
        .as_str()
        .filter(|url| url.starts_with("https://"))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Trimmed copy of a real goggame-1207659042.info (tab-indented, several play tasks).
    const FAR_CRY_INFO: &str = "{
\t\"version\" : 1,
\t\"gameId\" : \"1207659042\",
\t\"rootGameId\" : \"1207659042\",
\t\"name\"             : \"Far Cry 2 Fortune's Edition\",
\t\"playTasks\"        : [
\t\t{
\t\t\t\"name\" : \"Far Cry 2 (Safe Mode)\",
\t\t\t\"type\" : \"FileTask\",
\t\t\t\"path\" : \"bin\\\\FarCry2.exe\",
\t\t\t\"workingDir\" : \"bin\",
\t\t\t\"arguments\" : \"-RenderProfile_ResolutionX 640\"
\t\t},
\t\t{
\t\t\t\"isPrimary\" : true,
\t\t\t\"type\"      : \"FileTask\",
\t\t\t\"path\"      : \"bin\\\\farcry2.exe\",
\t\t\t\"workingDir\" : \"bin\"
\t\t}
\t],
\t\"supportTasks\" : [ { \"name\" : \"Manual\", \"type\" : \"FileTask\", \"path\" : \"Manual.pdf\" } ]
}";

    // Trimmed copy of a real goggame-1407750955.info (URL task, no working dir).
    const TOMB_RAIDER_INFO: &str = r#"{
    "gameId": "1407750955",
    "name": "Tomb Raider I-III Remastered",
    "playTasks": [
        { "category": "game", "isPrimary": true, "name": "Tomb Raider I-III Remastered", "path": "tomb123.exe", "type": "FileTask" },
        { "category": "document", "link": "http://www.gog.com/support/", "name": "Support", "type": "URLTask" }
    ],
    "rootGameId": "1407750955",
    "version": 1
}"#;

    fn far_cry_entry() -> RegistryEntry {
        RegistryEntry {
            game_id: "1207659042".into(),
            name: "Far Cry 2 Fortune's Edition".into(),
            path: r"C:\GOG Games\Far Cry 2".into(),
            exe: r"C:\GOG Games\Far Cry 2\bin\farcry2.exe".into(),
            working_dir: r"C:\GOG Games\Far Cry 2\bin\".into(),
            ..Default::default()
        }
    }

    fn tomb_raider_entry() -> RegistryEntry {
        RegistryEntry {
            game_id: "1407750955".into(),
            name: "Tomb Raider I-III Remastered".into(),
            path: r"C:\GOG Games\Tomb Raider I-III Remastered".into(),
            exe: r"C:\GOG Games\Tomb Raider I-III Remastered\tomb123.exe".into(),
            ..Default::default()
        }
    }

    fn all_exist(_: &Path) -> bool {
        true
    }

    #[test]
    fn uses_primary_play_task_with_working_dir() {
        let info = parse_info(FAR_CRY_INFO).unwrap();
        let game = build_game(&far_cry_entry(), Some(&info), None, &all_exist).unwrap();
        assert_eq!(game.id, "gog:1207659042");
        assert_eq!(game.name, "Far Cry 2 Fortune's Edition");
        assert_eq!(game.store, Store::Gog);
        assert_eq!(
            game.launch,
            Launch::Exe {
                path: PathBuf::from(r"C:\GOG Games\Far Cry 2\bin\farcry2.exe"),
                args: String::new(),
                working_dir: Some(PathBuf::from(r"C:\GOG Games\Far Cry 2\bin")),
            }
        );
        assert_eq!(
            game.alt_launches,
            vec![LaunchOption {
                label: "Far Cry 2 (Safe Mode)".into(),
                launch: Launch::Exe {
                    path: PathBuf::from(r"C:\GOG Games\Far Cry 2\bin\FarCry2.exe"),
                    args: "-RenderProfile_ResolutionX 640".into(),
                    working_dir: Some(PathBuf::from(r"C:\GOG Games\Far Cry 2\bin")),
                },
            }]
        );
    }

    #[test]
    fn task_without_working_dir_runs_in_game_folder() {
        let info = parse_info(TOMB_RAIDER_INFO).unwrap();
        let game = build_game(&tomb_raider_entry(), Some(&info), None, &all_exist).unwrap();
        assert_eq!(
            game.launch,
            Launch::Exe {
                path: PathBuf::from(r"C:\GOG Games\Tomb Raider I-III Remastered\tomb123.exe"),
                args: String::new(),
                working_dir: Some(PathBuf::from(r"C:\GOG Games\Tomb Raider I-III Remastered")),
            }
        );
        assert!(game.alt_launches.is_empty());
    }

    #[test]
    fn falls_back_to_registry_without_info() {
        let mut entry = far_cry_entry();
        entry.launch_param = " -nointro ".into();
        let game = build_game(&entry, None, None, &all_exist).unwrap();
        assert_eq!(
            game.launch,
            Launch::Exe {
                path: PathBuf::from(r"C:\GOG Games\Far Cry 2\bin\farcry2.exe"),
                args: "-nointro".into(),
                working_dir: Some(PathBuf::from(r"C:\GOG Games\Far Cry 2\bin\")),
            }
        );
    }

    #[test]
    fn broken_info_falls_back_to_registry() {
        assert!(parse_info("{ not json").is_none());
        let game = build_game(&tomb_raider_entry(), None, None, &all_exist).unwrap();
        assert!(matches!(game.launch, Launch::Exe { .. }));
    }

    #[test]
    fn name_falls_back_to_info() {
        let mut entry = tomb_raider_entry();
        entry.name.clear();
        let info = parse_info(TOMB_RAIDER_INFO).unwrap();
        let game = build_game(&entry, Some(&info), None, &all_exist).unwrap();
        assert_eq!(game.name, "Tomb Raider I-III Remastered");
    }

    #[test]
    fn skips_dlc() {
        let mut entry = tomb_raider_entry();
        entry.depends_on = "1407750955".into();
        assert!(build_game(&entry, None, None, &all_exist).is_none());

        let info = parse_info(
            &TOMB_RAIDER_INFO.replace(r#""rootGameId": "1407750955""#, r#""rootGameId": "1""#),
        )
        .unwrap();
        assert!(build_game(&tomb_raider_entry(), Some(&info), None, &all_exist).is_none());
    }

    #[test]
    fn skips_entries_with_nothing_to_launch_or_missing_exe() {
        let mut entry = tomb_raider_entry();
        entry.exe.clear();
        assert!(build_game(&entry, None, None, &all_exist).is_none());

        // Ghost game: folder still exists (e.g. leftover mod file), but launch exe was deleted.
        let info = parse_info(TOMB_RAIDER_INFO).unwrap();
        assert!(build_game(&tomb_raider_entry(), Some(&info), None, &|_| false).is_none());
    }

    #[test]
    fn offers_galaxy_launch_when_installed() {
        let client = Path::new(r"C:\Program Files (x86)\GOG Galaxy\GalaxyClient.exe");
        let mut entry = far_cry_entry();
        entry.path.push('\\');
        let game = build_game(&entry, None, Some(client), &all_exist).unwrap();

        // Direct launch stays the default.
        assert!(matches!(&game.launch, Launch::Exe { path, .. } if path.ends_with("farcry2.exe")));
        assert_eq!(
            game.alt_launches,
            vec![LaunchOption {
                label: "Play via Galaxy".into(),
                launch: Launch::Exe {
                    path: client.to_path_buf(),
                    args: r#"/command=runGame /gameId=1207659042 /path="C:\GOG Games\Far Cry 2""#
                        .into(),
                    working_dir: Some(PathBuf::from(r"C:\Program Files (x86)\GOG Galaxy")),
                },
            }]
        );
        // A drive root keeps its backslash, escaped for CommandLineToArgvW.
        assert_eq!(
            galaxy_launch(client, "1207659042", r"D:\"),
            Launch::Exe {
                path: client.to_path_buf(),
                args: r#"/command=runGame /gameId=1207659042 /path="D:\\""#.into(),
                working_dir: Some(PathBuf::from(r"C:\Program Files (x86)\GOG Galaxy")),
            }
        );
    }

    #[test]
    fn normalizes_slashes_and_rejects_traversal_in_play_tasks() {
        let info = parse_info(
            r#"{
                "gameId": "1207659068",
                "rootGameId": "1207659068",
                "name": "Deus Ex - Invisible War",
                "playTasks": [
                    { "category": "game", "isPrimary": true, "type": "FileTask", "path": "../escape.exe" },
                    { "category": "game", "isPrimary": true, "type": "FileTask", "path": "/abs.exe" },
                    { "category": "game", "isPrimary": true, "type": "FileTask", "path": "System/DX2Main.exe", "workingDir": "System/sub", "arguments": " -NoIMeanItReally " }
                ]
            }"#,
        )
        .unwrap();
        let entry = RegistryEntry {
            game_id: "1207659068".into(),
            path: r#" "C:\GOG Games\Deus Ex - Invisible War" "#.into(),
            ..Default::default()
        };
        let game = build_game(&entry, Some(&info), None, &all_exist).unwrap();
        assert_eq!(
            game.launch,
            Launch::Exe {
                path: PathBuf::from(r"C:\GOG Games\Deus Ex - Invisible War\System\DX2Main.exe"),
                args: "-NoIMeanItReally".into(),
                working_dir: Some(PathBuf::from(
                    r"C:\GOG Games\Deus Ex - Invisible War\System\sub"
                )),
            }
        );
        assert!(!format!("{:?}", game.launch).contains('/'));
    }

    #[test]
    fn skips_document_and_hidden_tasks_and_exposes_visible_secondary_launcher() {
        // Real playTasks structure from Prince of Persia - The Sands of Time.
        let info = parse_info(
            r#"{
                "gameId": "1207658747",
                "rootGameId": "1207658747",
                "name": "Prince of Persia - The Sands of Time",
                "languages": ["en-US"],
                "playTasks": [
                    { "category": "document", "type": "FileTask", "name": "Manual", "path": "Manual.pdf" },
                    { "category": "launcher", "isPrimary": true, "type": "FileTask", "name": "Prince of Persia - The Sands of Time", "path": "PrinceOfPersia_gog.EXE" },
                    { "category": "game", "isHidden": true, "type": "FileTask", "name": "Prince of Persia - The Sands of Time", "path": "gpp.EXE" },
                    { "category": "launcher", "type": "FileTask", "name": "Prince of Persia - The Sands of Time (original executable)", "path": "PrinceOfPersia.EXE" },
                    { "category": "game", "isHidden": true, "type": "FileTask", "name": "Prince of Persia - The Sands of Time", "path": "POP.EXE" },
                    { "category": "document", "type": "URLTask", "name": "Support", "link": "http://www.gog.com/support/" }
                ]
            }"#,
        )
        .unwrap();
        let entry = RegistryEntry {
            game_id: "1207658747".into(),
            name: "Prince of Persia - The Sands of Time".into(),
            path: r"C:\GOG Games\PoP".into(),
            ..Default::default()
        };
        let game = build_game(&entry, Some(&info), None, &all_exist).unwrap();
        assert_eq!(
            game.launch,
            Launch::Exe {
                path: PathBuf::from(r"C:\GOG Games\PoP\PrinceOfPersia_gog.EXE"),
                args: String::new(),
                working_dir: Some(PathBuf::from(r"C:\GOG Games\PoP")),
            }
        );
        assert_eq!(
            game.program,
            Some(PathBuf::from(r"C:\GOG Games\PoP\gpp.EXE"))
        );
        assert_eq!(
            game.alt_launches,
            vec![LaunchOption {
                label: "Original executable".into(),
                launch: Launch::Exe {
                    path: PathBuf::from(r"C:\GOG Games\PoP\PrinceOfPersia.EXE"),
                    args: String::new(),
                    working_dir: Some(PathBuf::from(r"C:\GOG Games\PoP")),
                },
            }]
        );

        // Even with no isPrimary flag, Manual.pdf is never chosen as Play.
        let no_primary = parse_info(
            r#"{
                "playTasks": [
                    { "category": "document", "type": "FileTask", "path": "Manual.pdf" },
                    { "category": "game", "isHidden": true, "type": "FileTask", "path": "hidden.exe" },
                    { "category": "game", "type": "FileTask", "path": "game.exe" }
                ]
            }"#,
        )
        .unwrap();
        let (launch, _) =
            primary_task_launch(&no_primary, Path::new(r"C:\G"), &[], &all_exist).unwrap();
        assert_eq!(
            launch,
            Launch::Exe {
                path: PathBuf::from(r"C:\G\game.exe"),
                args: String::new(),
                working_dir: Some(PathBuf::from(r"C:\G")),
            }
        );
    }

    #[test]
    fn matches_language_and_prefers_64_bit_and_primary_game_program() {
        let info = parse_info(
            r#"{
                "gameId": "42",
                "rootGameId": "42",
                "name": "Example",
                "languages": ["en-US"],
                "playTasks": [
                    { "category": "game", "isPrimary": true, "type": "FileTask", "languages": ["de-DE"], "osBitness": ["64"], "path": "game_de.exe" },
                    { "category": "game", "isPrimary": false, "type": "FileTask", "languages": ["en-US"], "osBitness": ["32"], "name": "Example (32-bit)", "path": "game_x86.exe" },
                    { "category": "game", "isPrimary": true, "type": "FileTask", "languages": ["en-US"], "osBitness": ["64"], "name": "Example", "path": "game_x64.exe" }
                ]
            }"#,
        )
        .unwrap();
        let entry = RegistryEntry {
            game_id: "42".into(),
            path: r"C:\GOG Games\Example".into(),
            ..Default::default()
        };
        let game = build_game(&entry, Some(&info), None, &all_exist).unwrap();
        assert_eq!(
            game.launch,
            Launch::Exe {
                path: PathBuf::from(r"C:\GOG Games\Example\game_x64.exe"),
                args: String::new(),
                working_dir: Some(PathBuf::from(r"C:\GOG Games\Example")),
            }
        );
        // Primary game task wins over an earlier non-primary game task.
        assert_eq!(
            game.program,
            Some(PathBuf::from(r"C:\GOG Games\Example\game_x64.exe"))
        );
        // Wrong-language task is excluded from alt_launches; matching-language 32-bit stays.
        assert_eq!(
            game.alt_launches,
            vec![LaunchOption {
                label: "32-bit".into(),
                launch: Launch::Exe {
                    path: PathBuf::from(r"C:\GOG Games\Example\game_x86.exe"),
                    args: String::new(),
                    working_dir: Some(PathBuf::from(r"C:\GOG Games\Example")),
                },
            }]
        );
    }

    #[test]
    fn scans_portable_library_dirs_from_galaxy_config_and_skips_dlcs() {
        let config = r#"{
            "libraryPath": "C:\\Program Files (x86)\\GOG Galaxy\\Games",
            "installationPaths": ["D:\\GOG Games", "c:\\program files (x86)\\gog galaxy\\games"]
        }"#;
        assert_eq!(
            parse_galaxy_library_dirs(config),
            [
                PathBuf::from(r"C:\Program Files (x86)\GOG Galaxy\Games"),
                PathBuf::from(r"D:\GOG Games"),
            ]
        );

        let root = std::env::temp_dir().join(format!("gm-core-gog-lib-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let game_dir = root.join("Tomb Raider");
        fs::create_dir_all(&game_dir).unwrap();
        fs::write(game_dir.join("tomb123.exe"), b"MZ").unwrap();
        fs::write(game_dir.join("goggame-1407750955.info"), TOMB_RAIDER_INFO).unwrap();
        // DLC .info in the same folder is skipped (rootGameId != gameId).
        fs::write(
            game_dir.join("goggame-9999.info"),
            r#"{"gameId":"9999","rootGameId":"1407750955","name":"DLC","playTasks":[]}"#,
        )
        .unwrap();

        let found = scan_library_dir(&root, None, &HashSet::new(), &HashSet::new());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "gog:1407750955");
        assert_eq!(found[0].name, "Tomb Raider I-III Remastered");

        // Already found via registry: skipped without duplicating.
        let seen_ids: HashSet<String> = ["1407750955".to_owned()].into_iter().collect();
        assert!(scan_library_dir(&root, None, &seen_ids, &HashSet::new()).is_empty());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn program_is_the_first_existing_game_task() {
        let dir = std::env::temp_dir().join(format!("GM-GOG-Program-{}", std::process::id()));
        fs::create_dir_all(dir.join(r"bin\x64")).unwrap();
        for file in ["REDprelauncher.exe", r"bin\x64\witcher3.exe"] {
            fs::write(dir.join(file), b"MZ").unwrap();
        }
        // Shaped like Witcher 3's info: a primary launcher task, then game tasks.
        let info = parse_info(
            r#"{ "playTasks": [
                { "category": "launcher", "isPrimary": true, "type": "FileTask", "path": "REDprelauncher.exe" },
                { "category": "game", "type": "FileTask", "path": "bin/x64_dx12/witcher3.exe" },
                { "category": "game", "type": "FileTask", "path": "bin/x64/witcher3.exe" },
                { "category": "other", "type": "URLTask", "link": "https://support.gog.com" }
            ] }"#,
        )
        .unwrap();
        assert_eq!(
            primary_task_launch(&info, &dir, &[], &|p| p.is_file()).map(
                |(launch, _)| match launch {
                    Launch::Exe { path, .. } => path,
                    Launch::Uri(_) => PathBuf::new(),
                }
            ),
            Some(dir.join("REDprelauncher.exe"))
        );
        assert_eq!(
            game_program(&info, &dir, &[], &|p| p.is_file()),
            Some(dir.join(r"bin\x64\witcher3.exe"))
        );

        let launcher_only = parse_info(
            r#"{ "playTasks": [ { "category": "launcher", "isPrimary": true, "type": "FileTask", "path": "REDprelauncher.exe" } ] }"#,
        )
        .unwrap();
        assert_eq!(
            game_program(&launcher_only, &dir, &[], &|p| p.is_file()),
            None
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn finds_galaxys_vertical_cover() {
        let webcache =
            std::env::temp_dir().join(format!("gm-core-gog-covers-{}", std::process::id()));
        let _ = fs::remove_dir_all(&webcache);
        let put = |file: &str| {
            let file = webcache.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, b"webp").unwrap();
            file
        };
        // As Galaxy lays them out: a folder per user, "common", and overlays.
        let cover = put(r"47443227069348028\gog\1495134320\e030ace5_glx_vertical_cover.webp");
        put(r"47443227069348028\gog\1495134320\9da841d5_glx_square_icon_v2.webp");
        let background =
            put(r"47443227069348028\gog\1207658747\d730809f_glx_bg_top_padding_7.webp");
        put(r"common\readme.txt");
        fs::create_dir_all(webcache.join("1207658747-overlay")).unwrap();
        assert_eq!(cached_cover(&webcache, "1495134320"), Some(cover));
        // Only a background, or a game Galaxy never showed.
        assert_eq!(cached_cover(&webcache, "1207658747"), None);
        assert_eq!(cached_cover(&webcache, "42"), None);
        assert_eq!(cached_cover(&webcache.join("missing"), "42"), None);
        // The background, for the game page.
        assert_eq!(cached_background(&webcache, "1207658747"), Some(background));
        assert_eq!(cached_background(&webcache, "1495134320"), None);
        fs::remove_dir_all(&webcache).unwrap();
    }

    #[test]
    fn reads_the_box_art_address() {
        // Trimmed from a real api.gog.com/v2/games answer.
        let answer: serde_json::Value = serde_json::from_str(
            r#"{"_links":{
                "logo":{"href":"https://images.gog-statics.com/bdec92f3.png"},
                "boxArtImage":{"href":"https://images.gog-statics.com/7f74b69e.jpg"}}}"#,
        )
        .unwrap();
        assert_eq!(
            parse_cover_url(&answer).as_deref(),
            Some("https://images.gog-statics.com/7f74b69e.jpg")
        );
        let none: serde_json::Value =
            serde_json::from_str(r#"{"_links":{"logo":{"href":"https://x/l.png"}}}"#).unwrap();
        assert_eq!(parse_cover_url(&none), None);
    }

    #[test]
    fn reads_the_page_art_addresses() {
        // Trimmed from a real api.gog.com/v2/games answer (The Witcher 3).
        let answer: serde_json::Value = serde_json::from_str(
            r#"{"_links":{
                "logo":{"href":"https://images.gog-statics.com/bdec92f3.png"},
                "backgroundImage":{"href":"https://images.gog-statics.com/6aaaff44.jpg"},
                "galaxyBackgroundImage":{"href":"https://images.gog-statics.com/58a4266e.jpg"},
                "icon":{"href":"https://images.gog-statics.com/bebaefa9.png"}}}"#,
        )
        .unwrap();
        let urls = parse_page_art_urls(&answer);
        assert_eq!(
            urls.background,
            [
                "https://images.gog-statics.com/58a4266e.jpg",
                "https://images.gog-statics.com/6aaaff44.jpg"
            ]
        );
        assert_eq!(urls.logo, ["https://images.gog-statics.com/bdec92f3.png"]);
        // Only plain addresses count.
        let plain: serde_json::Value =
            serde_json::from_str(r#"{"_links":{"backgroundImage":{"href":"http://x/b.jpg"}}}"#)
                .unwrap();
        let urls = parse_page_art_urls(&plain);
        assert!(urls.background.is_empty() && urls.logo.is_empty());
    }
}
