//! Finds games installed through the Epic Games Launcher.
//!
//! Two launcher generations are supported:
//! - The current launcher (`%LOCALAPPDATA%\Epic Games\Launcher`) keeps an append-only log of
//!   installations in `%LOCALAPPDATA%\com.epicgames.eglv2\installations.jsonl`. It stores no
//!   display names, so titles come from the launcher's catalog cache (with the legacy catalog as
//!   fallback).
//! - The legacy/classic launcher writes one JSON manifest (`*.item`) per installed app to
//!   `%ProgramData%\Epic\EpicGamesLauncher\Data\Manifests`.
//!
//! Both identify a game by the same app name (`artifactId` / `AppName`), so a game migrated
//! between launchers is listed only once. Both paths verify that the game's launch executable
//! actually exists inside its install folder (preventing ghost entries from leftover folders or
//! encrypted preloads), and offer a `"Play offline"` alternative launch alongside the default
//! `com.epicgames.launcher://` URI, passing any manifest `LaunchCommand` plus Epic's offline
//! portal arguments (`-EpicPortal`, `-AUTH_TYPE=exchangecode`, `-epicapp=…`, `-epicuserid=…`,
//! `-epiclocale=…`, `-epicsandboxid=…`, etc.) so games that store saves per Epic account ID keep
//! access to their existing save folders. Classic manifests with `MainWindowProcessName` also name
//! the real game program behind launcher wrappers.
//!
//! Cover art (for `covers.rs`): both launchers cache the store's catalog, whose items list a tall
//! cover's address (`cover_url`, `DieselGameBoxTall` / `OfferImageTall` / `DieselStoreFrontTall`),
//! and the game page's art (for `page_art.rs`): the wide box art (`DieselGameBox` /
//! `DieselGameBoxWide` / `OfferImageWide` / `DieselStoreFrontWide`) and, for a few games, a logo
//! (`DieselGameBoxLogo`).

use crate::page_art::ArtUrls;
use crate::text::{percent_encode, strip_bom};
use crate::{Error, Game, IconRef, Launch, LaunchOption, Result, Store, folder_key, has_extension};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

/// The store's own programs, never a game's: play tracking doesn't count them (`play`).
pub(crate) const CLIENT_PROGRAMS: &[&str] = &[
    "EpicGamesLauncher.exe",
    "EpicWebHelper.exe",
    "EpicGamesUpdater.exe",
    "EpicOnlineServicesHost.exe",
    "EpicOnlineServicesUserHelper.exe",
    "EpicOnlineServicesUIHelper.exe",
    "EOSOverlayRenderer-Win64-Shipping.exe",
    "EOSOverlayRenderer-Win32-Shipping.exe",
    "EOSBootStrapper.exe",
];

const LEGACY_LAUNCHER_KEYS: [&str; 2] = [
    r"SOFTWARE\WOW6432Node\Epic Games\EpicGamesLauncher",
    r"SOFTWARE\Epic Games\EpicGamesLauncher",
];

/// Scans both launcher generations for installed games.
pub fn scan() -> Result<Vec<Game>> {
    let mut games = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut seen_dirs: HashSet<String> = HashSet::new();
    let user = EpicUserContext::detect();

    if let Some(data) = eglv2_dir() {
        let log = data.join("installations.jsonl");
        if let Ok(text) = fs::read_to_string(&log) {
            let mut titles = fs::read_to_string(data.join(r"cache\prod\catalog-cache.json"))
                .map_or_default(|text| parse_catalog_titles(&text));
            if let Some(legacy_catalog) = legacy_catalog_path().and_then(|p| fs::read(p).ok()) {
                titles.merge(parse_legacy_catalog_titles(&legacy_catalog));
            }
            for game in parse_installations(&text, &titles, &user, &|path| path.is_file()) {
                if !install_dir_exists(&game) {
                    continue;
                }
                let id_key = game.id.to_ascii_lowercase();
                let dir_key = game.install_dir.as_deref().map(folder_key);
                if seen_ids.contains(&id_key)
                    || dir_key.as_ref().is_some_and(|k| seen_dirs.contains(k))
                {
                    continue;
                }
                seen_ids.insert(id_key);
                if let Some(k) = dir_key {
                    seen_dirs.insert(k);
                }
                games.push(game);
            }
        }
    }

    if let Some(dir) = legacy_manifests_dir() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if games.is_empty() => return Err(Error::io(&dir)(error)),
            Err(_) => return Ok(games),
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("item"))
                && let Ok(text) = fs::read_to_string(&path)
                && let Some(game) = parse_legacy_manifest(&text, &user, &|p| p.is_file())
                && install_dir_exists(&game)
            {
                let id_key = game.id.to_ascii_lowercase();
                let dir_key = game.install_dir.as_deref().map(folder_key);
                if seen_ids.contains(&id_key)
                    || dir_key.as_ref().is_some_and(|k| seen_dirs.contains(k))
                {
                    continue;
                }
                seen_ids.insert(id_key);
                if let Some(k) = dir_key {
                    seen_dirs.insert(k);
                }
                games.push(game);
            }
        }
    }

    Ok(games)
}

fn install_dir_exists(game: &Game) -> bool {
    game.install_dir.as_deref().is_some_and(Path::is_dir)
}

fn trim_path(raw: &str) -> PathBuf {
    PathBuf::from(raw.trim().trim_matches('"').trim().replace('/', "\\"))
}

/// Joins `relative` safely inside `dir`, normalizing slashes and rejecting traversal (`..`), drive
/// prefixes, and rooted paths. Leading slashes (as seen in some Epic manifests) are trimmed.
fn join_inside(dir: &Path, relative: &str) -> Option<PathBuf> {
    let normalized = relative.trim().replace('/', "\\");
    let trimmed = normalized.trim_start_matches('\\');
    if trimmed.is_empty() {
        return None;
    }
    let mut joined = dir.to_path_buf();
    let mut pushed = false;
    for component in Path::new(trimmed).components() {
        match component {
            Component::Normal(part) => {
                joined.push(part);
                pushed = true;
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    pushed.then_some(joined)
}

/// Resolves `launch_executable` safely inside `dir` and verifies that it exists on disk.
fn launch_exe_path(
    dir: &Path,
    launch_executable: &str,
    file_exists: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let path = join_inside(dir, launch_executable)?;
    file_exists(&path).then_some(path)
}

fn launch_uri(namespace: &str, item_id: &str, app_name: &str) -> Launch {
    let app = percent_encode(app_name.trim());
    let ns = namespace.trim();
    let item = item_id.trim();
    let target = if !ns.is_empty() && !item.is_empty() {
        format!("{}%3A{}%3A{app}", percent_encode(ns), percent_encode(item))
    } else {
        app
    };
    Launch::Uri(format!(
        "com.epicgames.launcher://apps/{target}?action=launch&silent=true"
    ))
}

/// Local Epic user identity and language passed to `"Play offline"` so games that store saves
/// under `<SaveGames>\<epicuserid>\` (e.g. Sifu, Hogwarts Legacy, Tomb Raider IV-VI Remastered)
/// still locate their existing save files and keep the user's language.
#[derive(Default)]
struct EpicUserContext {
    user_id: Option<String>,
    locale: Option<String>,
}

impl EpicUserContext {
    fn detect() -> Self {
        let saved_dir = epic_launcher_saved_dir();
        let ini_text = saved_dir.as_deref().and_then(|dir| {
            fs::read_to_string(dir.join(r"Config\WindowsEditor\GameUserSettings.ini")).ok()
        });
        let user_id = detect_epic_user_id(saved_dir.as_deref(), ini_text.as_deref());
        let locale = detect_epic_locale(ini_text.as_deref());
        Self { user_id, locale }
    }
}

fn epic_launcher_saved_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"EpicGamesLauncher\Saved");
    dir.is_dir().then_some(dir)
}

fn normalize_epic_account_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (trimmed.len() == 32 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| trimmed.to_ascii_lowercase())
}

fn detect_epic_user_id(saved_dir: Option<&Path>, ini_text: Option<&str>) -> Option<String> {
    // 1. Official Unreal Engine / Epic Games Launcher registry key (non-secret 32-hex account id).
    if let Ok(key) =
        windows_registry::CURRENT_USER.open(r"Software\Epic Games\Unreal Engine\Identifiers")
        && let Ok(raw) = key.get_string("AccountId")
        && let Some(id) = normalize_epic_account_id(&raw)
    {
        return Some(id);
    }
    // 2. Fallback: most recently touched <32-hex>.dat in Saved\Data or <32-hex>\ in Saved\Saves.
    if let Some(saved) = saved_dir {
        if let Some(id) = newest_account_id_in_dir(&saved.join("Data"), false) {
            return Some(id);
        }
        if let Some(id) = newest_account_id_in_dir(&saved.join("Saves"), true) {
            return Some(id);
        }
    }
    // 3. Fallback: per-account section header in GameUserSettings.ini.
    ini_text.and_then(parse_user_id_from_ini)
}

fn newest_account_id_in_dir(dir: &Path, expect_dirs: bool) -> Option<String> {
    let mut best: Option<(SystemTime, String)> = None;
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let candidate = if expect_dirs {
            if !kind.is_dir() {
                continue;
            }
            entry
                .file_name()
                .to_str()
                .and_then(normalize_epic_account_id)
        } else {
            if !kind.is_file() {
                continue;
            }
            let path = entry.path();
            if !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("dat"))
            {
                continue;
            }
            path.file_stem()
                .and_then(|s| s.to_str())
                .and_then(normalize_epic_account_id)
        };
        let Some(id) = candidate else {
            continue;
        };
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let replace = match &best {
            None => true,
            Some((best_time, best_id)) => {
                modified > *best_time || (modified == *best_time && id < *best_id)
            }
        };
        if replace {
            best = Some((modified, id));
        }
    }
    best.map(|(_, id)| id)
}

fn parse_user_id_from_ini(text: &str) -> Option<String> {
    for line in strip_bom(text).lines() {
        let trimmed = line.trim();
        let Some(section) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
            continue;
        };
        if let Some(id) = normalize_epic_account_id(section) {
            return Some(id);
        }
        if let Some((prefix, _)) = section.split_once('_')
            && let Some(id) = normalize_epic_account_id(prefix)
        {
            return Some(id);
        }
    }
    None
}

fn detect_epic_locale(ini_text: Option<&str>) -> Option<String> {
    if let Some(culture) = ini_text
        .and_then(parse_culture_from_ini)
        .and_then(|raw| normalize_epic_locale(&raw))
    {
        return Some(culture);
    }
    windows_registry::CURRENT_USER
        .open(r"Control Panel\International")
        .and_then(|key| key.get_string("LocaleName"))
        .ok()
        .and_then(|raw| normalize_epic_locale(&raw))
}

fn parse_culture_from_ini(text: &str) -> Option<String> {
    let mut in_i18n = false;
    for line in strip_bom(text).lines() {
        let trimmed = line.trim();
        if let Some(section) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_i18n = section.eq_ignore_ascii_case("Internationalization");
            continue;
        }
        if in_i18n
            && let Some((key, value)) = trimmed.split_once('=')
            && key.trim().eq_ignore_ascii_case("Culture")
        {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

/// Normalizes a Windows/Unreal locale tag (e.g. `pt-PT`, `en-US`, `pt-BR`, `zh-CN`) to Epic
/// Games Launcher's `-epiclocale=` format (`pt`, `en`, `pt-BR`, `zh-CN`).
fn normalize_epic_locale(raw: &str) -> Option<String> {
    let cleaned = raw.trim().replace('_', "-");
    if cleaned.is_empty()
        || !cleaned.is_ascii()
        || cleaned
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '"')
    {
        return None;
    }
    let lower = cleaned.to_ascii_lowercase();
    match lower.as_str() {
        "pt-br" => return Some("pt-BR".to_owned()),
        "es-mx" | "es-419" => return Some("es-MX".to_owned()),
        "zh-cn" | "zh-sg" => return Some("zh-CN".to_owned()),
        "zh-tw" | "zh-hk" | "zh-mo" => return Some("zh-Hant".to_owned()),
        _ if lower.starts_with("zh-hans") => return Some("zh-CN".to_owned()),
        _ if lower.starts_with("zh-hant") => return Some("zh-Hant".to_owned()),
        _ => {}
    }
    let primary = lower.split('-').next()?;
    ((2..=3).contains(&primary.len()) && primary.bytes().all(|b| b.is_ascii_alphabetic()))
        .then(|| primary.to_owned())
}

/// Builds the `"Play offline"` alternative launch option for an Epic game: launches its executable
/// directly with any manifest `LaunchCommand` first, followed by Epic's standard offline portal
/// flags (`-AUTH_LOGIN=unused -AUTH_PASSWORD= -AUTH_TYPE=exchangecode -epicapp=<AppName>
/// -epicenv=Prod -EpicPortal`, plus `-epicuserid`, `-epiclocale`, `-epicsandboxid`, and
/// `-epicdeploymentid` when known). Many DRM-free/offline Epic games refuse to start without
/// `-EpicPortal` or `-AUTH_TYPE=exchangecode` (even when their manifest sets `bCanRunOffline:
/// false`), and games that key saves by Epic account ID need `-epicuserid` to open their saves.
fn offline_launch_option(
    exe: &Path,
    launch_command: &str,
    app_name: &str,
    namespace: &str,
    deployment_id: &str,
    user: &EpicUserContext,
) -> LaunchOption {
    LaunchOption {
        label: "Play offline".to_owned(),
        launch: Launch::Exe {
            path: exe.to_path_buf(),
            args: offline_launch_args(launch_command, app_name, namespace, deployment_id, user),
            working_dir: None,
        },
    }
}

fn offline_launch_args(
    launch_command: &str,
    app_name: &str,
    namespace: &str,
    deployment_id: &str,
    user: &EpicUserContext,
) -> String {
    let base = launch_command.trim();
    let has_flag = |flag: &str| {
        base.split_ascii_whitespace().any(|token| {
            let token = token.trim_matches('"');
            if flag.ends_with('=') {
                token
                    .get(..flag.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(flag))
            } else {
                token.eq_ignore_ascii_case(flag)
            }
        })
    };
    let mut parts: Vec<String> = Vec::new();
    if !base.is_empty() {
        parts.push(base.to_owned());
    }
    let mut push_flag = |flag: &str, value: Option<&str>| {
        if has_flag(flag) {
            return;
        }
        match value {
            None => parts.push(flag.to_owned()),
            Some(raw) => {
                let val = raw.trim();
                if val.chars().any(|c| c.is_control() || c == '"') {
                    return;
                }
                if val.chars().any(char::is_whitespace) {
                    parts.push(format!("{flag}\"{val}\""));
                } else {
                    parts.push(format!("{flag}{val}"));
                }
            }
        }
    };

    push_flag("-AUTH_LOGIN=", Some("unused"));
    push_flag("-AUTH_PASSWORD=", Some(""));
    push_flag("-AUTH_TYPE=", Some("exchangecode"));
    push_flag("-epicapp=", Some(app_name.trim()));
    push_flag("-epicenv=", Some("Prod"));
    push_flag("-EpicPortal", None);
    if let Some(user_id) = user.user_id.as_deref() {
        push_flag("-epicuserid=", Some(user_id));
    }
    if let Some(locale) = user.locale.as_deref() {
        push_flag("-epiclocale=", Some(locale));
    }
    if !namespace.trim().is_empty() {
        push_flag("-epicsandboxid=", Some(namespace));
    }
    if !deployment_id.trim().is_empty() {
        push_flag("-epicdeploymentid=", Some(deployment_id));
    }
    parts.join(" ")
}

// ---------------------------------------------------------------------------------------------
// Current launcher (eglv2)
// ---------------------------------------------------------------------------------------------

/// The folders whose files list Epic's games, for `watch`: the current launcher's data
/// (`installations.jsonl`) and the legacy launcher's `Manifests`.
pub(crate) fn watched_folders() -> Vec<PathBuf> {
    eglv2_dir()
        .into_iter()
        .chain(legacy_manifests_dir())
        .collect()
}

/// `%LOCALAPPDATA%\com.epicgames.eglv2`, the current launcher's data folder.
pub fn eglv2_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("com.epicgames.eglv2");
    dir.is_dir().then_some(dir)
}

/// One line of `installations.jsonl`. The header line has no `installationId`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Installation {
    #[serde(default)]
    installation_id: String,
    #[serde(default)]
    complete: bool,
    #[serde(default)]
    dir: String,
    #[serde(default)]
    platform: String,
    #[serde(default)]
    namespace: String,
    #[serde(default)]
    item_id: String,
    #[serde(default)]
    artifact_id: String,
    #[serde(default)]
    launch_executable: String,
}

#[derive(Default)]
struct CatalogTitles {
    by_item_id: HashMap<String, String>,
    by_app_id: HashMap<String, String>,
}

impl CatalogTitles {
    fn get(&self, item_id: &str, app_id: &str) -> Option<&str> {
        self.by_item_id
            .get(item_id)
            .or_else(|| self.by_app_id.get(app_id))
            .map(String::as_str)
    }

    fn merge(&mut self, other: Self) {
        for (id, title) in other.by_item_id {
            self.by_item_id.entry(id).or_insert(title);
        }
        for (app, title) in other.by_app_id {
            self.by_app_id.entry(app).or_insert(title);
        }
    }
    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.by_item_id.is_empty() && self.by_app_id.is_empty()
    }
}

/// Replays the installation log: later lines for the same installation replace earlier ones, and
/// if the same game (`artifactId`) appears under multiple installation IDs, the latest one wins.
fn parse_installations(
    text: &str,
    titles: &CatalogTitles,
    user: &EpicUserContext,
    file_exists: &dyn Fn(&Path) -> bool,
) -> Vec<Game> {
    let mut latest: Vec<Installation> = Vec::new();
    for line in strip_bom(text)
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        let Ok(record) = serde_json::from_str::<Installation>(line) else {
            continue;
        };
        if record.installation_id.is_empty() {
            continue;
        }
        latest.retain(|r| r.installation_id != record.installation_id);
        latest.push(record);
    }

    // If the same artifactId was reinstalled under a new installationId, keep the latest complete
    // entry while preserving log order of the surviving entries.
    let mut deduped: Vec<(Installation, PathBuf, PathBuf)> = Vec::new();
    for r in latest {
        let artifact = r.artifact_id.trim();
        let dir = trim_path(&r.dir);
        if !r.complete
            || dir.as_os_str().is_empty()
            || artifact.is_empty()
            || (!r.platform.is_empty() && !r.platform.eq_ignore_ascii_case("windows"))
        {
            continue;
        }
        // DLC and add-ons have no launch executable; ghost installs lack their executable on disk.
        let Some(exe) = launch_exe_path(&dir, &r.launch_executable, file_exists) else {
            continue;
        };
        let key = artifact.to_ascii_lowercase();
        if let Some(pos) = deduped
            .iter()
            .position(|(prev, _, _)| prev.artifact_id.trim().eq_ignore_ascii_case(&key))
        {
            deduped.remove(pos);
        }
        deduped.push((r, dir, exe));
    }

    deduped
        .into_iter()
        .map(|(r, dir, exe)| {
            let artifact = r.artifact_id.trim();
            let name = titles
                .get(r.item_id.trim(), artifact)
                .map(str::to_owned)
                .or_else(|| dir.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| artifact.to_owned());
            let alt_launches = vec![offline_launch_option(
                &exe,
                "",
                artifact,
                &r.namespace,
                "",
                user,
            )];
            Game {
                id: format!("epic:{artifact}"),
                name,
                store: Store::Epic,
                icon: Some(IconRef::file(exe)),
                install_dir: Some(dir),
                launch: launch_uri(&r.namespace, &r.item_id, artifact),
                alt_launches,
                program: None,
                arch: None,
                edits: None,
                pinned: None,
                hidden: false,
                installed: None,
            }
        })
        .collect()
}

#[derive(Deserialize)]
struct Catalog {
    #[serde(default)]
    items: HashMap<String, CatalogEntry>,
}

#[derive(Deserialize)]
struct CatalogEntry {
    item: CatalogItem,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CatalogItem {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    release_info: Vec<ReleaseInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseInfo {
    #[serde(default)]
    app_id: String,
}

/// Maps catalog item id and `releaseInfo[].appId` → title from `catalog-cache.json`.
fn parse_catalog_titles(text: &str) -> CatalogTitles {
    let mut titles = CatalogTitles::default();
    let Ok(catalog) = serde_json::from_str::<Catalog>(strip_bom(text)) else {
        return titles;
    };
    for (id, entry) in catalog.items {
        let title = entry.item.title.trim();
        if title.is_empty() {
            continue;
        }
        titles.by_item_id.insert(id, title.to_owned());
        for release in entry.item.release_info {
            let app_id = release.app_id.trim();
            if !app_id.is_empty() {
                titles
                    .by_app_id
                    .entry(app_id.to_owned())
                    .or_insert_with(|| title.to_owned());
            }
        }
    }
    titles
}

/// Maps catalog item id and `releaseInfo[].appId` → title from legacy `catcache.bin`.
fn parse_legacy_catalog_titles(file: &[u8]) -> CatalogTitles {
    let mut titles = CatalogTitles::default();
    let Some(json) = crate::text::base64_decode(file.trim_ascii()) else {
        return titles;
    };
    let json = json.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&json);
    let Ok(items) = serde_json::from_slice::<Vec<CatalogItem>>(json) else {
        return titles;
    };
    for item in items {
        let title = item.title.trim();
        if title.is_empty() {
            continue;
        }
        if !item.id.trim().is_empty() {
            titles
                .by_item_id
                .entry(item.id.trim().to_owned())
                .or_insert_with(|| title.to_owned());
        }
        for release in item.release_info {
            let app_id = release.app_id.trim();
            if !app_id.is_empty() {
                titles
                    .by_app_id
                    .entry(app_id.to_owned())
                    .or_insert_with(|| title.to_owned());
            }
        }
    }
    titles
}

// ---------------------------------------------------------------------------------------------
// Legacy / classic launcher
// ---------------------------------------------------------------------------------------------

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Manifest {
    display_name: String,
    app_name: String,
    #[serde(default)]
    catalog_namespace: String,
    #[serde(default)]
    catalog_item_id: String,
    #[serde(default)]
    install_location: String,
    #[serde(default)]
    main_game_app_name: String,
    #[serde(default)]
    app_categories: Vec<String>,
    #[serde(default, rename = "bIsIncompleteInstall")]
    is_incomplete_install: bool,
    #[serde(default = "default_true", rename = "bIsExecutable")]
    is_executable: bool,
    #[serde(default)]
    preload_state: i64,
    #[serde(default)]
    launch_executable: String,
    #[serde(default)]
    launch_command: String,
    #[serde(default)]
    main_window_process_name: String,
    #[serde(default)]
    sidecar_deployment_id: String,
}

/// Locates the classic launcher's manifest folder.
pub fn legacy_manifests_dir() -> Option<PathBuf> {
    let data = LEGACY_LAUNCHER_KEYS
        .iter()
        .find_map(|key_path| {
            windows_registry::LOCAL_MACHINE
                .open(key_path)
                .and_then(|key| key.get_string("AppDataPath"))
                .ok()
                .map(|raw| trim_path(&raw))
                .filter(|dir| !dir.as_os_str().is_empty())
        })
        .or_else(|| {
            std::env::var_os("ProgramData")
                .map(|p| PathBuf::from(p).join(r"Epic\EpicGamesLauncher\Data"))
        })?;
    let dir = data.join("Manifests");
    dir.is_dir().then_some(dir)
}

fn legacy_catalog_path() -> Option<PathBuf> {
    let path = legacy_manifests_dir()?
        .parent()?
        .join(r"Catalog\catcache.bin");
    path.is_file().then_some(path)
}

/// Resolves `MainWindowProcessName` to an existing `.exe` inside `install_dir` (checking `dir`
/// first, then `launch_exe`'s parent folder) when it names a real game executable behind a
/// launcher wrapper (e.g. GTA V's `PlayGTAV.exe` -> `GTA5.exe`).
fn resolve_main_window_program(
    dir: &Path,
    launch_exe: &Path,
    main_window_process: &str,
    file_exists: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let name = main_window_process.trim();
    if name.is_empty() {
        return None;
    }
    let mut bases = vec![dir];
    if let Some(parent) = launch_exe.parent()
        && folder_key(parent) != folder_key(dir)
    {
        bases.push(parent);
    }
    bases.into_iter().find_map(|base| {
        let path = join_inside(base, name)?;
        (has_extension(&path, &["exe"]) && file_exists(&path)).then_some(path)
    })
}

/// Converts one classic manifest into a game, or `None` for DLC, non-game apps, preloads, and
/// broken/ghost installs whose launch executable is missing.
fn parse_legacy_manifest(
    text: &str,
    user: &EpicUserContext,
    file_exists: &dyn Fn(&Path) -> bool,
) -> Option<Game> {
    let manifest: Manifest = serde_json::from_str(strip_bom(text)).ok()?;

    if manifest.is_incomplete_install || !manifest.is_executable || manifest.preload_state != 0 {
        return None;
    }
    let app_name = manifest.app_name.trim();
    if app_name.is_empty() {
        return None;
    }
    // DLC manifests point at the base game through MainGameAppName.
    let main_game = manifest.main_game_app_name.trim();
    if !main_game.is_empty() && !main_game.eq_ignore_ascii_case(app_name) {
        return None;
    }
    // Engine versions, plug-ins, and digital extras are installed through the launcher too.
    if !manifest.app_categories.is_empty()
        && !manifest
            .app_categories
            .iter()
            .any(|c| c.eq_ignore_ascii_case("games"))
    {
        return None;
    }

    let dir = trim_path(&manifest.install_location);
    if dir.as_os_str().is_empty() {
        return None;
    }
    let exe = launch_exe_path(&dir, &manifest.launch_executable, file_exists)?;
    let program =
        resolve_main_window_program(&dir, &exe, &manifest.main_window_process_name, file_exists);
    let alt_launches = vec![offline_launch_option(
        &exe,
        &manifest.launch_command,
        app_name,
        &manifest.catalog_namespace,
        &manifest.sidecar_deployment_id,
        user,
    )];
    let name = {
        let trimmed = manifest.display_name.trim();
        if !trimmed.is_empty() {
            trimmed.to_owned()
        } else {
            dir.file_name()
                .map_or_else(|| app_name.to_owned(), |n| n.to_string_lossy().into_owned())
        }
    };

    Some(Game {
        id: format!("epic:{app_name}"),
        name,
        store: Store::Epic,
        icon: Some(IconRef::file(exe)),
        install_dir: Some(dir),
        launch: launch_uri(
            &manifest.catalog_namespace,
            &manifest.catalog_item_id,
            app_name,
        ),
        alt_launches,
        program,
        arch: None,
        edits: None,
        pinned: None,
        hidden: false,
        installed: None,
    })
}

// ---------------------------------------------------------------------------------------------
// Cover art (`covers.rs`)
// ---------------------------------------------------------------------------------------------

/// The address of the tall cover (`DieselGameBoxTall`, else `OfferImageTall` /
/// `DieselStoreFrontTall`) the launcher's catalog cache lists for a game: the original file, a
/// 1200 × 1600 PNG (the image server would resize it on `?h=600&w=450&resize=1`, re-encoded as a
/// JPEG, which isn't asked for). The launcher keeps the catalog on disk, not the pictures. Both
/// launchers hold the same catalog items:
/// - the current one in `cache\prod\catalog-cache.json`, by catalog item id;
/// - the legacy one in `Data\Catalog\catcache.bin`, a base64-encoded JSON array.
pub(crate) fn cover_url(game: &Game) -> Option<String> {
    catalog_find(game, &tall_cover)
}

/// The addresses of a game's page art in the launcher's catalog cache: its wide box art
/// (`DieselGameBox`, `DieselGameBoxWide`, `OfferImageWide`, or `DieselStoreFrontWide`, 2560 × 1440,
/// often with the title in it) and its logo (`DieselGameBoxLogo`, which few games have: 18 of the
/// 858 items of one catalog).
pub(crate) fn page_art_urls(game: &Game) -> ArtUrls {
    catalog_find(game, &page_art).unwrap_or_default()
}

/// What `pick` finds in the game's catalog item: in the current launcher's catalog, else in the
/// legacy one's.
fn catalog_find<T>(game: &Game, pick: &dyn Fn(&serde_json::Value) -> Option<T>) -> Option<T> {
    let app_name = game.id.strip_prefix("epic:")?;
    let item_id = item_id(&game.launch);
    let current = eglv2_dir()
        .and_then(|dir| fs::read_to_string(dir.join(r"cache\prod\catalog-cache.json")).ok())
        .and_then(|text| catalog_cover(&text, item_id, app_name, pick));
    current.or_else(|| {
        let catalog = legacy_catalog_path()?;
        legacy_catalog_cover(&fs::read(catalog).ok()?, item_id, app_name, pick)
    })
}

/// The catalog item id in the game's own launch link (`…apps/<namespace>%3A<item>%3A<app>?…`).
fn item_id(launch: &Launch) -> Option<&str> {
    let Launch::Uri(uri) = launch else {
        return None;
    };
    let ids = uri
        .strip_prefix("com.epicgames.launcher://apps/")?
        .split('?')
        .next()?;
    ids.split("%3A").nth(1).filter(|id| !id.is_empty())
}

/// `catalog-cache.json`: `items.<item id>.item` is a catalog item.
fn catalog_cover<T>(
    text: &str,
    item_id: Option<&str>,
    app_name: &str,
    pick: &dyn Fn(&serde_json::Value) -> Option<T>,
) -> Option<T> {
    let catalog: serde_json::Value = serde_json::from_str(strip_bom(text)).ok()?;
    let items = catalog["items"].as_object()?;
    item_id
        .and_then(|id| items.get(id))
        .and_then(|entry| pick(&entry["item"]))
        .or_else(|| {
            items
                .values()
                .map(|entry| &entry["item"])
                .find(|item| releases(item, app_name))
                .and_then(pick)
        })
}

/// `catcache.bin`: a JSON array of catalog items, base64-encoded.
fn legacy_catalog_cover<T>(
    file: &[u8],
    item_id: Option<&str>,
    app_name: &str,
    pick: &dyn Fn(&serde_json::Value) -> Option<T>,
) -> Option<T> {
    let json = crate::text::base64_decode(file.trim_ascii())?;
    let json = json.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&json);
    let items: serde_json::Value = serde_json::from_slice(json).ok()?;
    items
        .as_array()?
        .iter()
        .filter(|item| {
            item_id.is_some_and(|id| item["id"].as_str() == Some(id)) || releases(item, app_name)
        })
        .find_map(pick)
}

/// Whether a catalog item is released as this app (`releaseInfo[].appId`).
fn releases(item: &serde_json::Value, app_name: &str) -> bool {
    item["releaseInfo"].as_array().is_some_and(|releases| {
        releases
            .iter()
            .any(|release| release["appId"].as_str() == Some(app_name))
    })
}

/// A catalog item's tall box cover (`DieselGameBoxTall`, else `OfferImageTall` or
/// `DieselStoreFrontTall`).
fn tall_cover(item: &serde_json::Value) -> Option<String> {
    [
        "DieselGameBoxTall",
        "OfferImageTall",
        "DieselStoreFrontTall",
    ]
    .iter()
    .find_map(|kind| key_image(item, kind))
}

/// A catalog item's wide box art and logo; `None` when it has neither.
fn page_art(item: &serde_json::Value) -> Option<ArtUrls> {
    let mut background = Vec::new();
    for kind in [
        "DieselGameBox",
        "DieselGameBoxWide",
        "OfferImageWide",
        "DieselStoreFrontWide",
    ] {
        if let Some(url) = key_image(item, kind)
            && !background.contains(&url)
        {
            background.push(url);
        }
    }
    let urls = ArtUrls {
        background,
        logo: key_image(item, "DieselGameBoxLogo").into_iter().collect(),
    };
    (!urls.background.is_empty() || !urls.logo.is_empty()).then_some(urls)
}

/// The address of a catalog item's key image of `kind`.
fn key_image(item: &serde_json::Value, kind: &str) -> Option<String> {
    item["keyImages"]
        .as_array()?
        .iter()
        .find(|image| image["type"].as_str() == Some(kind))
        .and_then(|image| image["url"].as_str())
        .filter(|url| url.starts_with("https://"))
        // Spaces are part of some names.
        .map(|url| url.replace(' ', "%20"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn always_exists(_: &Path) -> bool {
        true
    }

    fn no_user() -> EpicUserContext {
        EpicUserContext::default()
    }

    // Trimmed copy of a real installations.jsonl: header, then an install that was logged
    // incomplete and later complete.
    const INSTALLATIONS: &str = r#"{"version":1,"writtenAt":"2026-10-16T21:08:27Z","entries":1}
{"installationId":"EB19","complete":true,"dir":"C:\\Program Files\\Epic Games\\RollerCoasterTycoon3","platform":"Windows","namespace":"f01b","itemId":"df38","artifactId":"281a","launchExecutable":"RCT3.exe"}
{"installationId":"F72B","complete":false,"dir":"C:\\Users\\me\\Epic Games\\BrothersATOTS","platform":"Windows","namespace":"6156","itemId":"77a5","artifactId":"Tamarind","launchExecutable":"Binaries/Win32/brothers.exe"}
{"installationId":"F72B","complete":true,"dir":"C:\\Users\\me\\Epic Games\\BrothersATOTS","platform":"Windows","namespace":"6156","itemId":"77a5","artifactId":"Tamarind","launchExecutable":"Binaries/Win32/brothers.exe"}
"#;

    const CATALOG: &str = r#"{"items":{
        "df38":{"item":{"id":"df38","title":"RollerCoaster Tycoon® 3: Complete Edition","keyImages":[]},"expiresAt":1},
        "zzzz":{"item":{"id":"zzzz","title":"Other"}}
    }}"#;

    #[test]
    fn replays_installation_log() {
        let titles = parse_catalog_titles(CATALOG);
        let user = EpicUserContext {
            user_id: Some("0123456789abcdef0123456789abcdef".into()),
            locale: Some("pt".into()),
        };
        let games = parse_installations(INSTALLATIONS, &titles, &user, &always_exists);
        assert_eq!(games.len(), 2);

        let rct = &games[0];
        assert_eq!(rct.id, "epic:281a");
        assert_eq!(rct.name, "RollerCoaster Tycoon® 3: Complete Edition");
        assert_eq!(
            rct.launch,
            Launch::Uri(
                "com.epicgames.launcher://apps/f01b%3Adf38%3A281a?action=launch&silent=true".into()
            )
        );
        assert_eq!(
            rct.alt_launches,
            vec![LaunchOption {
                label: "Play offline".into(),
                launch: Launch::Exe {
                    path: PathBuf::from(
                        r"C:\Program Files\Epic Games\RollerCoasterTycoon3\RCT3.exe"
                    ),
                    args: "-AUTH_LOGIN=unused -AUTH_PASSWORD= -AUTH_TYPE=exchangecode \
                           -epicapp=281a -epicenv=Prod -EpicPortal \
                           -epicuserid=0123456789abcdef0123456789abcdef -epiclocale=pt \
                           -epicsandboxid=f01b"
                        .into(),
                    working_dir: None,
                },
            }]
        );

        // No catalog title: falls back to the install folder name.
        let brothers = &games[1];
        assert_eq!(brothers.id, "epic:Tamarind");
        assert_eq!(brothers.name, "BrothersATOTS");
        // launchExecutable uses forward slashes.
        assert_eq!(
            brothers.icon,
            Some(IconRef::file(
                r"C:\Users\me\Epic Games\BrothersATOTS\Binaries\Win32\brothers.exe"
            ))
        );
    }

    #[test]
    fn latest_incomplete_record_hides_game() {
        let log = format!(
            "{INSTALLATIONS}{}",
            r#"{"installationId":"EB19","complete":false,"dir":"C:\\x","artifactId":"281a","launchExecutable":"RCT3.exe"}"#
        );
        let games =
            parse_installations(&log, &CatalogTitles::default(), &no_user(), &always_exists);
        assert!(games.iter().all(|g| g.id != "epic:281a"));
    }

    #[test]
    fn skips_installs_without_executable_or_missing_on_disk() {
        let log = r#"{"installationId":"D1","complete":true,"dir":"C:\\dlc","artifactId":"dlc","launchExecutable":""}"#;
        assert!(
            parse_installations(log, &CatalogTitles::default(), &no_user(), &always_exists)
                .is_empty()
        );

        // Ghost install whose executable is missing on disk.
        let ghost = r#"{"installationId":"G1","complete":true,"dir":"C:\\Games\\Ghost","artifactId":"ghost","launchExecutable":"Ghost.exe"}"#;
        assert!(
            parse_installations(ghost, &CatalogTitles::default(), &no_user(), &|_| false)
                .is_empty()
        );

        // Path traversal in launchExecutable is rejected.
        let escape = r#"{"installationId":"E1","complete":true,"dir":"C:\\Games\\Foo","artifactId":"foo","launchExecutable":"..\\cmd.exe"}"#;
        assert!(
            parse_installations(
                escape,
                &CatalogTitles::default(),
                &no_user(),
                &always_exists
            )
            .is_empty()
        );
    }

    #[test]
    fn deduplicates_reinstalled_artifact_and_resolves_titles_via_app_id_and_legacy_catalog() {
        let log = "\u{feff}\
{\"installationId\":\"OLD\",\"complete\":true,\"dir\":\"D:\\\\Old\\\\Sifu\",\"platform\":\"Windows\",\"namespace\":\"ns\",\"itemId\":\"old_item\",\"artifactId\":\"d363\",\"launchExecutable\":\"Sifu.exe\"}\n\
{\"installationId\":\"NEW\",\"complete\":true,\"dir\":\"C:\\\\Games\\\\Sifu\",\"platform\":\"Windows\",\"namespace\":\"\",\"itemId\":\"\",\"artifactId\":\"d363\",\"launchExecutable\":\"/Sifu.exe\"}\n";
        let mut titles = parse_catalog_titles(
            r#"{"items":{"x":{"item":{"title":"From AppId","releaseInfo":[{"appId":"other"}]}}}}"#,
        );
        titles.merge(parse_legacy_catalog_titles(CATCACHE.as_bytes()));
        let games = parse_installations(log, &titles, &no_user(), &always_exists);
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].id, "epic:d363");
        assert_eq!(games[0].name, "Sifu");
        assert_eq!(
            games[0].install_dir.as_deref(),
            Some(Path::new(r"C:\Games\Sifu"))
        );
        // Empty namespace/itemId falls back to bare app id instead of "%3A%3Ad363".
        assert_eq!(
            games[0].launch,
            Launch::Uri("com.epicgames.launcher://apps/d363?action=launch&silent=true".into())
        );
    }

    #[test]
    fn tolerates_bad_lines_and_catalog() {
        let log = format!("not json\n\n{INSTALLATIONS}");
        assert_eq!(
            parse_installations(&log, &CatalogTitles::default(), &no_user(), &always_exists).len(),
            2
        );
        assert!(parse_catalog_titles("{ broken").is_empty());
        assert!(parse_legacy_catalog_titles(b"not base64 !").is_empty());
    }

    const LEGACY: &str = r#"{
        "FormatVersion": 0,
        "bIsIncompleteInstall": false,
        "bIsExecutable": true,
        "bCanRunOffline": false,
        "PreloadState": 0,
        "DisplayName": "Fortnite",
        "InstallLocation": "C:\\Program Files\\Epic Games\\Fortnite",
        "LaunchExecutable": "Fortnite.exe",
        "LaunchCommand": "",
        "MainWindowProcessName": "",
        "AppName": "Fortnite",
        "CatalogNamespace": "fn",
        "CatalogItemId": "4fe7",
        "MainGameAppName": "Fortnite",
        "AppCategories": ["public", "games", "applications"]
    }"#;

    #[test]
    fn parses_legacy_manifest() {
        let game = parse_legacy_manifest(LEGACY, &no_user(), &always_exists).unwrap();
        assert_eq!(game.id, "epic:Fortnite");
        assert_eq!(game.name, "Fortnite");
        assert_eq!(
            game.icon,
            Some(IconRef::file(
                r"C:\Program Files\Epic Games\Fortnite\Fortnite.exe"
            ))
        );
        assert_eq!(game.program, None);
        assert_eq!(
            game.alt_launches,
            vec![LaunchOption {
                label: "Play offline".into(),
                launch: Launch::Exe {
                    path: PathBuf::from(r"C:\Program Files\Epic Games\Fortnite\Fortnite.exe"),
                    args: "-AUTH_LOGIN=unused -AUTH_PASSWORD= -AUTH_TYPE=exchangecode \
                           -epicapp=Fortnite -epicenv=Prod -EpicPortal -epicsandboxid=fn"
                        .into(),
                    working_dir: None,
                },
            }]
        );
        assert_eq!(
            game.launch,
            Launch::Uri(
                "com.epicgames.launcher://apps/fn%3A4fe7%3AFortnite?action=launch&silent=true"
                    .into()
            )
        );
    }

    #[test]
    fn legacy_resolves_main_window_program_and_offline_direct_launch() {
        let user = EpicUserContext {
            user_id: Some("0123456789abcdef0123456789abcdef".into()),
            locale: Some("pt".into()),
        };
        // MainWindowProcessName names the real game executable behind a launcher wrapper, and
        // "Play offline" is offered even when the manifest sets bCanRunOffline: false.
        let gtav = r#"{
            "bIsIncompleteInstall": false,
            "bIsExecutable": true,
            "bCanRunOffline": false,
            "DisplayName": "Grand Theft Auto V",
            "InstallLocation": "C:\\Program Files\\Epic Games\\GTAV",
            "LaunchExecutable": "PlayGTAV.exe",
            "MainWindowProcessName": "GTA5.exe",
            "AppName": "9d2d0eb64d5c44529cece33fe2a46482",
            "CatalogNamespace": "0584d2013f0149a791e7b9bad0eec102",
            "CatalogItemId": "6e563a2c0f5f46e3b4e88b5f4ed50cca",
            "MainGameAppName": "9d2d0eb64d5c44529cece33fe2a46482",
            "AppCategories": ["public", "games", "applications"]
        }"#;
        let game = parse_legacy_manifest(gtav, &user, &always_exists).unwrap();
        assert_eq!(
            game.program.as_deref(),
            Some(Path::new(r"C:\Program Files\Epic Games\GTAV\GTA5.exe"))
        );
        assert_eq!(game.alt_launches.len(), 1);
        assert_eq!(game.alt_launches[0].label, "Play offline");

        // MainWindowProcessName resolved inside LaunchExecutable's subfolder, and "Play offline"
        // preserves LaunchCommand plus Epic's standard offline portal flags including -epicuserid
        // and -epiclocale so games access their per-account save folders.
        let offline = "\u{feff}".to_owned()
            + r#"{
            "bIsIncompleteInstall": false,
            "bIsExecutable": true,
            "bCanRunOffline": true,
            "DisplayName": "Crysis Remastered",
            "InstallLocation": "C:\\Program Files\\Epic Games\\CrysisRemastered",
            "LaunchExecutable": "Bin64/CrysisRemastered.exe",
            "LaunchCommand": "-dx11",
            "MainWindowProcessName": "CrysisRemastered.exe",
            "AppName": "4297b2c324a0477c8942d6df498994f1",
            "CatalogNamespace": "ns",
            "CatalogItemId": "item",
            "SidecarDeploymentId": "dep42",
            "MainGameAppName": "4297b2c324a0477c8942d6df498994f1",
            "AppCategories": ["Public", "Games"]
        }"#;
        let only_sub = |p: &Path| {
            p == Path::new(
                r"C:\Program Files\Epic Games\CrysisRemastered\Bin64\CrysisRemastered.exe",
            )
        };
        let game = parse_legacy_manifest(&offline, &user, &only_sub).unwrap();
        assert_eq!(
            game.program.as_deref(),
            Some(Path::new(
                r"C:\Program Files\Epic Games\CrysisRemastered\Bin64\CrysisRemastered.exe"
            ))
        );
        assert_eq!(
            game.alt_launches,
            vec![LaunchOption {
                label: "Play offline".into(),
                launch: Launch::Exe {
                    path: PathBuf::from(
                        r"C:\Program Files\Epic Games\CrysisRemastered\Bin64\CrysisRemastered.exe"
                    ),
                    args: "-dx11 -AUTH_LOGIN=unused -AUTH_PASSWORD= -AUTH_TYPE=exchangecode \
                           -epicapp=4297b2c324a0477c8942d6df498994f1 -epicenv=Prod -EpicPortal \
                           -epicuserid=0123456789abcdef0123456789abcdef -epiclocale=pt \
                           -epicsandboxid=ns -epicdeploymentid=dep42"
                        .into(),
                    working_dir: None,
                },
            }]
        );

        // Flags already present in LaunchCommand are not duplicated, and empty namespace /
        // deployment ids are omitted.
        let minimal = r#"{
            "bCanRunOffline": true,
            "DisplayName": "Minimal",
            "InstallLocation": "C:\\Games\\Minimal",
            "LaunchExecutable": "game.exe",
            "LaunchCommand": "-epicportal -auth_type=exchangecode -epicuserid=custom",
            "AppName": "MinimalApp"
        }"#;
        let game = parse_legacy_manifest(minimal, &user, &always_exists).unwrap();
        assert_eq!(
            game.alt_launches,
            vec![LaunchOption {
                label: "Play offline".into(),
                launch: Launch::Exe {
                    path: PathBuf::from(r"C:\Games\Minimal\game.exe"),
                    args: "-epicportal -auth_type=exchangecode -epicuserid=custom \
                           -AUTH_LOGIN=unused -AUTH_PASSWORD= -epicapp=MinimalApp \
                           -epicenv=Prod -epiclocale=pt"
                        .into(),
                    working_dir: None,
                },
            }]
        );
    }

    #[test]
    fn parses_epic_account_id_and_locale_from_ini_and_windows_tags() {
        assert_eq!(
            normalize_epic_account_id(" 0123456789ABCDEF0123456789ABCDEF "),
            Some("0123456789abcdef0123456789abcdef".into())
        );
        assert_eq!(
            normalize_epic_account_id("OC_0123456789abcdef0123456789abcdef"),
            None
        );
        assert_eq!(normalize_epic_account_id("not-a-hex-id"), None);

        let ini = "\u{feff}[Launcher]\nLastActiveVersion=20.3.11\n\
                   [0123456789abcdef0123456789abcdef_Offline]\nOfflineMode=True\n\
                   [Internationalization]\nCulture=pt-BR\n";
        assert_eq!(
            parse_user_id_from_ini(ini).as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );
        assert_eq!(parse_culture_from_ini(ini).as_deref(), Some("pt-BR"));

        assert_eq!(normalize_epic_locale("pt-PT").as_deref(), Some("pt"));
        assert_eq!(normalize_epic_locale("pt-BR").as_deref(), Some("pt-BR"));
        assert_eq!(normalize_epic_locale("en-US").as_deref(), Some("en"));
        assert_eq!(normalize_epic_locale("es-MX").as_deref(), Some("es-MX"));
        assert_eq!(normalize_epic_locale("zh-CN").as_deref(), Some("zh-CN"));
        assert_eq!(normalize_epic_locale("zh-TW").as_deref(), Some("zh-Hant"));
        assert_eq!(normalize_epic_locale("bad value"), None);
    }

    #[test]
    fn legacy_skips_incomplete_dlc_preloads_non_games_and_ghosts() {
        for (from, to) in [
            (
                r#""bIsIncompleteInstall": false"#,
                r#""bIsIncompleteInstall": true"#,
            ),
            (r#""bIsExecutable": true"#, r#""bIsExecutable": false"#),
            (r#""PreloadState": 0"#, r#""PreloadState": 1"#),
            (
                r#""LaunchExecutable": "Fortnite.exe""#,
                r#""LaunchExecutable": """#,
            ),
            (
                r#""LaunchExecutable": "Fortnite.exe""#,
                r#""LaunchExecutable": "..\\outside.exe""#,
            ),
            (
                r#""MainGameAppName": "Fortnite""#,
                r#""MainGameAppName": "Other""#,
            ),
            (r#""public", "games", "applications""#, r#""engines""#),
        ] {
            assert!(
                parse_legacy_manifest(&LEGACY.replace(from, to), &no_user(), &always_exists)
                    .is_none(),
                "{to}"
            );
        }
        // Ghost install: LaunchExecutable missing on disk.
        assert!(parse_legacy_manifest(LEGACY, &no_user(), &|_| false).is_none());
        assert!(parse_legacy_manifest("{ not json", &no_user(), &always_exists).is_none());
    }

    /// The legacy launcher's `catcache.bin`: two catalog items, base64-encoded. The second is
    /// item `c80a`, released as app `d363`, with a wide and a tall key image.
    const CATCACHE: &str = "\
W3siaWQiOiJkbGMxIiwidGl0bGUiOiJTaWZ1IFNvdW5kdHJhY2siLCJrZXlJbWFnZXMiOlt7InR5\r\n\
cGUiOiJEaWVzZWxHYW1lQm94VGFsbCIsInVybCI6Imh0dHBzOi8vY2RuMS5lcGljZ2FtZXMuY29t\r\n\
L2l0ZW0veC9kbGNfdGFsbCJ9XSwicmVsZWFzZUluZm8iOlt7ImFwcElkIjoib3RoZXIifV19LHsi\r\n\
aWQiOiJjODBhIiwidGl0bGUiOiJTaWZ1Iiwia2V5SW1hZ2VzIjpbeyJ0eXBlIjoiRGllc2VsR2Ft\r\n\
ZUJveCIsInVybCI6Imh0dHBzOi8vY2RuMS5lcGljZ2FtZXMuY29tL2l0ZW0veC93aWRlIn0seyJ0\r\n\
eXBlIjoiRGllc2VsR2FtZUJveFRhbGwiLCJ1cmwiOiJodHRwczovL2NkbjEuZXBpY2dhbWVzLmNv\r\n\
bS9pdGVtL3gvU2lmdSBUYWxsXzEyMDB4MTYwMCJ9XSwicmVsZWFzZUluZm8iOlt7ImFwcElkIjoi\r\n\
ZDM2MyIsInBsYXRmb3JtIjpbIldpbmRvd3MiXX1dfV0=\r\n";
    /// Its space as the address needs it.
    const SIFU_TALL: &str = "https://cdn1.epicgames.com/item/x/Sifu%20Tall_1200x1600";

    #[test]
    fn finds_the_tall_cover_in_the_legacy_catalog() {
        let cover = |item, app| legacy_catalog_cover(CATCACHE.as_bytes(), item, app, &tall_cover);
        // By the app it is released as, or by the item id of the game's launch link.
        assert_eq!(cover(None, "d363").as_deref(), Some(SIFU_TALL));
        assert_eq!(cover(Some("c80a"), "renamed").as_deref(), Some(SIFU_TALL));
        assert_eq!(cover(Some("zzzz"), "unknown"), None);
        assert_eq!(
            legacy_catalog_cover(b"not base64 !", None, "d363", &tall_cover),
            None
        );
        assert_eq!(
            legacy_catalog_cover(b"e30=", None, "d363", &tall_cover),
            None
        );
    }

    #[test]
    fn finds_the_tall_cover_in_the_current_catalog() {
        let catalog = r#"{"items":{
            "df38":{"item":{"title":"RollerCoaster Tycoon 3","keyImages":[
                {"type":"DieselGameBox","url":"https://cdn1.epicgames.com/a/wide.jpg"},
                {"type":"DieselGameBoxTall","url":"https://cdn1.epicgames.com/a/tall.jpg"}]}},
            "77a5":{"item":{"title":"Brothers","releaseInfo":[{"appId":"Tamarind"}],"keyImages":[
                {"type":"DieselGameBoxTall","url":"https://cdn1.epicgames.com/b/tall.jpg"}]}},
            "owsc":{"item":{"title":"Outer Worlds","keyImages":[
                {"type":"OfferImageTall","url":"https://cdn1.epicgames.com/ow/offer_tall.jpg"},
                {"type":"DieselGameBoxWide","url":"https://cdn1.epicgames.com/ow/wide.jpg"}]}},
            "sf1":{"item":{"title":"StoreFront Only","keyImages":[
                {"type":"DieselStoreFrontTall","url":"https://cdn1.epicgames.com/sf/tall.jpg"},
                {"type":"OfferImageWide","url":"https://cdn1.epicgames.com/sf/offer_wide.jpg"}]}},
            "0000":{"item":{"title":"No art","keyImages":null}}}}"#;
        let tall = |item, app| catalog_cover(catalog, item, app, &tall_cover);
        assert_eq!(
            tall(Some("df38"), "281a").as_deref(),
            Some("https://cdn1.epicgames.com/a/tall.jpg")
        );
        assert_eq!(
            tall(None, "Tamarind").as_deref(),
            Some("https://cdn1.epicgames.com/b/tall.jpg")
        );
        assert_eq!(
            tall(Some("owsc"), "x").as_deref(),
            Some("https://cdn1.epicgames.com/ow/offer_tall.jpg")
        );
        assert_eq!(
            tall(Some("sf1"), "x").as_deref(),
            Some("https://cdn1.epicgames.com/sf/tall.jpg")
        );
        assert_eq!(tall(Some("0000"), "none"), None);
        assert_eq!(
            catalog_cover("{ not json", Some("df38"), "281a", &tall_cover),
            None
        );
        // The page's art: the wide box art, and a logo when the item has one.
        let art = catalog_cover(catalog, Some("df38"), "281a", &page_art).unwrap();
        assert_eq!(art.background, ["https://cdn1.epicgames.com/a/wide.jpg"]);
        assert!(art.logo.is_empty());
        // Items with DieselGameBoxWide or OfferImageWide instead of DieselGameBox still resolve.
        let art = catalog_cover(catalog, Some("owsc"), "x", &page_art).unwrap();
        assert_eq!(art.background, ["https://cdn1.epicgames.com/ow/wide.jpg"]);
        let art = catalog_cover(catalog, Some("sf1"), "x", &page_art).unwrap();
        assert_eq!(
            art.background,
            ["https://cdn1.epicgames.com/sf/offer_wide.jpg"]
        );
        let logo = r#"{"items":{"e1":{"item":{"keyImages":[
            {"type":"DieselGameBoxLogo","url":"https://cdn1.epicgames.com/c/logo name.png"}]}}}}"#;
        let art = catalog_cover(logo, Some("e1"), "x", &page_art).unwrap();
        assert!(art.background.is_empty());
        assert_eq!(art.logo, ["https://cdn1.epicgames.com/c/logo%20name.png"]);
        assert!(catalog_cover(catalog, Some("77a5"), "Tamarind", &page_art).is_none());
    }

    #[test]
    fn the_launch_link_names_the_catalog_item() {
        assert_eq!(item_id(&launch_uri("fn", "4fe7", "Fortnite")), Some("4fe7"));
        assert_eq!(item_id(&launch_uri("fn", "", "Fortnite")), None);
        assert_eq!(
            launch_uri("", "", "Fortnite"),
            Launch::Uri("com.epicgames.launcher://apps/Fortnite?action=launch&silent=true".into())
        );
        assert_eq!(item_id(&Launch::Uri("steam://rungameid/220".into())), None);
        let exe = Launch::Exe {
            path: PathBuf::from(r"C:\Games\game.exe"),
            args: String::new(),
            working_dir: None,
        };
        assert_eq!(item_id(&exe), None);
    }
}
