//! Finds games installed through the EA app (and Origin before it).
//!
//! The EA app's own records are encrypted, so the scanner works from what the EA installer leaves
//! behind:
//! - Every EA-installed game folder has `__Installer\installerdata.xml` (content IDs, titles and,
//!   for newer games, the runtime launchers to start). Folders are found through Windows uninstall
//!   entries (including recovering blank `InstallLocation` values from `DisplayIcon` when the
//!   uninstaller is EA's `Cleanup.exe`) and `Install Dir` values under EA and subsidiary studio
//!   registry keys.
//! - `HKLM\SOFTWARE\WOW6432Node\Origin Games\<contentID>` holds the store title and language.
//! - When `<runtime>` lists multiple non-trial, non-hidden launchers (for example a game and its
//!   configuration tool, or 32-bit and 64-bit builds), primary game launchers rank ahead of
//!   setup/configuration utilities and 64-bit launchers are preferred; extra launchers become
//!   `alt_launches`.
//! - Older games with an empty `<runtime>` list their program in the Game Definition File (GDF)
//!   embedded in `GDFBinary*.dll` in the game folder or `__Installer\` (also referenced by
//!   `<localeFilters>` and studio `GDFBinary` registry values), with the uninstall entry's
//!   `DisplayIcon` `.exe` as a final fallback.
//!
//! An `__Installer` folder alone does not mean the EA app installed the game: copies set up by
//! other installers carry it too. A game is listed only when the EA app knows it, i.e. it has an
//! `Origin Games\<contentID>` key or an uninstall entry that runs EA's installer cleanup.

use crate::data_module::DataModule;
use crate::text::{decode_text, read_text, search_name};
use crate::xml;
use crate::{
    Game, IconRef, Launch, LaunchOption, Result, Store, UNINSTALL_KEYS, folder_key, has_extension,
};
use std::fs;
use std::path::{Component, Path, PathBuf};
use windows::core::w;

/// The store's own programs, never a game's: play tracking doesn't count them (`play`).
/// Note: `EALaunchHelper.exe` is intentionally excluded because some classic EA DOSBox titles
/// (e.g. Theme Hospital) run their game through a bundled `EALaunchHelper.exe`.
pub(crate) const CLIENT_PROGRAMS: &[&str] = &[
    "EADesktop.exe",
    "EABackgroundService.exe",
    "EALauncher.exe",
    "Origin.exe",
];

const EA_ROOT_KEYS: [&str; 4] = [
    r"SOFTWARE\Electronic Arts",
    r"SOFTWARE\WOW6432Node\Electronic Arts",
    r"SOFTWARE\EA Games",
    r"SOFTWARE\WOW6432Node\EA Games",
];

/// Publisher and subsidiary studio registry keys where EA installers write `Install Dir` and
/// `GDFBinary`. Scanned in addition to Windows Uninstall entries.
const PUBLISHER_KEYS: &[&str] = &[
    r"SOFTWARE\Electronic Arts",
    r"SOFTWARE\WOW6432Node\Electronic Arts",
    r"SOFTWARE\EA Games",
    r"SOFTWARE\WOW6432Node\EA Games",
    r"SOFTWARE\EA Sports",
    r"SOFTWARE\WOW6432Node\EA Sports",
    r"SOFTWARE\BioWare",
    r"SOFTWARE\WOW6432Node\BioWare",
    r"SOFTWARE\Maxis",
    r"SOFTWARE\WOW6432Node\Maxis",
    r"SOFTWARE\EA Maxis",
    r"SOFTWARE\WOW6432Node\EA Maxis",
    r"SOFTWARE\PopCap",
    r"SOFTWARE\WOW6432Node\PopCap",
    r"SOFTWARE\Respawn",
    r"SOFTWARE\WOW6432Node\Respawn",
    r"SOFTWARE\Bullfrog Productions",
    r"SOFTWARE\WOW6432Node\Bullfrog Productions",
    r"SOFTWARE\Origin Systems",
    r"SOFTWARE\WOW6432Node\Origin Systems",
    r"SOFTWARE\Criterion",
    r"SOFTWARE\WOW6432Node\Criterion",
    r"SOFTWARE\Criterion Games",
    r"SOFTWARE\WOW6432Node\Criterion Games",
    r"SOFTWARE\DICE",
    r"SOFTWARE\WOW6432Node\DICE",
    r"SOFTWARE\Motive",
    r"SOFTWARE\WOW6432Node\Motive",
    r"SOFTWARE\Visceral Games",
    r"SOFTWARE\WOW6432Node\Visceral Games",
];
const ORIGIN_GAMES_KEY: &str = r"SOFTWARE\WOW6432Node\Origin Games";
/// The keys that list the EA app's games, for `watch` (kept compact for the 64-handle wait cap).
pub(crate) const WATCHED_KEYS: &[&str] = &[
    ORIGIN_GAMES_KEY,
    EA_ROOT_KEYS[0],
    EA_ROOT_KEYS[1],
    EA_ROOT_KEYS[2],
    EA_ROOT_KEYS[3],
];
const DEFAULT_LOCALE: &str = "en_US";

/// EA Desktop's `InstallData` folder, where each currently installed EA app game has a subfolder,
/// for `watch`.
pub(crate) fn watched_folders() -> Vec<PathBuf> {
    std::env::var_os("ProgramData")
        .map(|root| PathBuf::from(root).join(r"EA Desktop\InstallData"))
        .filter(|dir| dir.is_dir())
        .into_iter()
        .collect()
}

/// A folder that may hold an EA game, with what the registry says about it.
#[derive(Debug, Default, PartialEq)]
struct Candidate {
    dir: PathBuf,
    display_name: String,
    product_guid: String,
    /// The folder's uninstall entry runs EA's installer cleanup (`EAInstaller\...\Cleanup.exe`).
    ea_uninstaller: bool,
    /// The uninstall entry's `DisplayIcon`: `game.ico` or the game's program.
    icon: Option<IconRef>,
    /// The `GDFBinary` path from a studio registry key, when present.
    gdf_binary: Option<PathBuf>,
}

/// Scans the registry for EA-installed game folders.
pub fn scan() -> Result<Vec<Game>> {
    let mut candidates = Vec::new();
    for candidate in uninstall_candidates().chain(publisher_candidates()) {
        add_candidate(&mut candidates, candidate);
    }

    let mut games = Vec::new();
    for candidate in candidates {
        let Some(text) = read_text(&installer_data_path(&candidate.dir)) else {
            continue;
        };
        let data = parse_installer_data(&text).unwrap_or_default();
        let store = data
            .content_ids
            .iter()
            .find_map(|id| origin_games_entry(id));
        if store.is_none() && !candidate.ea_uninstaller {
            continue;
        }
        let locale = store
            .as_ref()
            .map(|s| s.locale.as_str())
            .filter(|l| !l.is_empty())
            .unwrap_or(DEFAULT_LOCALE);
        let gdf = read_gdf(
            &candidate.dir,
            locale,
            candidate.gdf_binary.as_deref(),
            &data.gdf_includes,
        )
        .and_then(|text| parse_gdf(&text));

        let names = Names {
            store: store.as_ref().map(|s| s.display_name.as_str()),
            registry: &candidate.display_name,
            installer: data.title(locale),
            gdf: gdf.as_ref().map(|g| g.name.as_str()),
        };
        let name = names.choose(&candidate.dir);

        let Some((launch, alt_launches)) = resolve_launches(
            &data,
            gdf.as_ref(),
            &candidate,
            locale,
            &name,
            &read_registry_ref,
            &|path| path.is_file(),
        ) else {
            continue;
        };

        games.push(Game {
            id: game_id(&data, &candidate),
            name,
            store: Store::Ea,
            icon: candidate.icon.or_else(|| {
                let ico = candidate.dir.join("game.ico");
                ico.is_file().then(|| IconRef::file(ico))
            }),
            install_dir: Some(candidate.dir),
            launch,
            alt_launches,
            program: None,
            arch: None,
            edits: None,
            pinned: None,
            hidden: false,
            installed: None,
        });
    }
    Ok(games)
}

fn installer_data_path(dir: &Path) -> PathBuf {
    dir.join(r"__Installer\installerdata.xml")
}

fn trim_registry_path(raw: &str) -> PathBuf {
    PathBuf::from(raw.trim().trim_matches('"').trim())
}

/// Adds `candidate` unless its folder is already listed; fills in details the first one lacked.
fn add_candidate(list: &mut Vec<Candidate>, candidate: Candidate) {
    let key = folder_key(&candidate.dir);
    if key.is_empty() {
        return;
    }
    match list.iter_mut().find(|c| folder_key(&c.dir) == key) {
        Some(existing) => {
            if existing.display_name.is_empty() {
                existing.display_name = candidate.display_name;
            }
            if existing.product_guid.is_empty() {
                existing.product_guid = candidate.product_guid;
            }
            existing.ea_uninstaller |= candidate.ea_uninstaller;
            if existing.icon.is_none() {
                existing.icon = candidate.icon;
            }
            if existing.gdf_binary.is_none() {
                existing.gdf_binary = candidate.gdf_binary;
            }
        }
        None => list.push(candidate),
    }
}

/// Whether an uninstall command runs EA's installer cleanup, e.g.
/// `"C:\Program Files (x86)\Common Files\EAInstaller\Syndicate\Cleanup.exe" uninstall_game`.
fn is_ea_uninstaller(command: &str) -> bool {
    let command = command.to_ascii_lowercase().replace('/', "\\");
    command.contains(r"\eainstaller\") && command.contains("cleanup.exe")
}

/// When an EA uninstall entry leaves `InstallLocation` blank, walks up from `DisplayIcon` (at most
/// 4 parent directories) to find the install folder containing `__Installer\installerdata.xml`.
fn infer_dir_from_icon(icon: &IconRef) -> Option<PathBuf> {
    let mut current = icon.path.parent()?;
    for _ in 0..4 {
        if installer_data_path(current).is_file() {
            return Some(current.to_path_buf());
        }
        current = current.parent()?;
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------------------------

/// Uninstall entries whose install folder has an EA installer folder.
fn uninstall_candidates() -> impl Iterator<Item = Candidate> {
    UNINSTALL_KEYS.into_iter().flat_map(|path| {
        subkeys(path)
            .filter_map(|(guid, key)| {
                let ea_uninstaller =
                    is_ea_uninstaller(&key.get_string("UninstallString").unwrap_or_default());
                let icon = key
                    .get_string("DisplayIcon")
                    .ok()
                    .and_then(|location| IconRef::parse(&location));
                let dir = key
                    .get_string("InstallLocation")
                    .ok()
                    .map(|raw| trim_registry_path(&raw))
                    .filter(|dir| !dir.as_os_str().is_empty() && installer_data_path(dir).is_file())
                    .or_else(|| {
                        ea_uninstaller
                            .then_some(icon.as_ref())
                            .flatten()
                            .and_then(infer_dir_from_icon)
                    })?;
                Some(Candidate {
                    dir,
                    display_name: key.get_string("DisplayName").unwrap_or_default(),
                    product_guid: guid,
                    ea_uninstaller,
                    icon,
                    gdf_binary: None,
                })
            })
            .collect::<Vec<_>>()
    })
}

/// Publisher and studio `<game>` keys with an `Install Dir`.
fn publisher_candidates() -> impl Iterator<Item = Candidate> {
    PUBLISHER_KEYS.iter().copied().flat_map(|path| {
        subkeys(path)
            .filter_map(|(_, key)| {
                let dir = trim_registry_path(&key.get_string("Install Dir").ok()?);
                installer_data_path(&dir).is_file().then(|| {
                    let gdf_binary = key
                        .get_string("GDFBinary")
                        .ok()
                        .map(|raw| trim_registry_path(&raw))
                        .filter(|path| !path.as_os_str().is_empty());
                    Candidate {
                        dir,
                        display_name: key.get_string("DisplayName").unwrap_or_default(),
                        product_guid: key.get_string("Product GUID").unwrap_or_default(),
                        ea_uninstaller: false,
                        icon: None,
                        gdf_binary,
                    }
                })
            })
            .collect::<Vec<_>>()
    })
}

fn subkeys(path: &str) -> impl Iterator<Item = (String, windows_registry::Key)> {
    let parent = windows_registry::LOCAL_MACHINE.open(path).ok();
    let names: Vec<String> = parent
        .as_ref()
        .and_then(|key| key.keys().ok())
        .map_or_default(|keys| keys.collect());
    names.into_iter().filter_map(move |name| {
        let key = parent.as_ref()?.open(&name).ok()?;
        Some((name, key))
    })
}

struct OriginGamesEntry {
    display_name: String,
    locale: String,
}

/// `Origin Games\<contentID>`: the store title and the language the game was installed in.
fn origin_games_entry(content_id: &str) -> Option<OriginGamesEntry> {
    let key = windows_registry::LOCAL_MACHINE
        .open(format!(r"{ORIGIN_GAMES_KEY}\{content_id}"))
        .ok()?;
    Some(OriginGamesEntry {
        display_name: key.get_string("DisplayName").unwrap_or_default(),
        locale: key.get_string("Locale").unwrap_or_default(),
    })
}

fn registry_subkey_paths(key_path: &str) -> Vec<String> {
    let mut paths = vec![key_path.to_owned()];
    if let Some((first, tail)) = key_path.split_once('\\')
        && first.eq_ignore_ascii_case("SOFTWARE")
        && !tail
            .split('\\')
            .next()
            .is_some_and(|seg| seg.eq_ignore_ascii_case("WOW6432Node"))
    {
        paths.push(format!(r"SOFTWARE\WOW6432Node\{tail}"));
    }
    paths
}

/// Reads a registry reference like `HKEY_LOCAL_MACHINE\SOFTWARE\Respawn\Titanfall2\Install Dir`.
/// EA's 32-bit installer writes to the WOW6432Node view, so that is tried as well.
fn read_registry_ref(reference: &str) -> Option<String> {
    let (hive, rest) = reference.split_once('\\')?;
    let root = match hive.to_ascii_uppercase().as_str() {
        "HKEY_LOCAL_MACHINE" | "HKLM" => windows_registry::LOCAL_MACHINE,
        "HKEY_CURRENT_USER" | "HKCU" => windows_registry::CURRENT_USER,
        _ => return None,
    };
    let (key_path, value) = rest.rsplit_once('\\')?;
    registry_subkey_paths(key_path)
        .iter()
        .find_map(|path| root.open(path).ok()?.get_string(value).ok())
}

// ---------------------------------------------------------------------------------------------
// installerdata.xml
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Default, PartialEq)]
struct InstallerData {
    content_ids: Vec<String>,
    /// `(locale, title)` pairs.
    titles: Vec<(String, String)>,
    launchers: Vec<RuntimeLauncher>,
    /// `(locale, relative path)` pairs for `GDFBinary*.dll` entries in `<localeFilters>`.
    gdf_includes: Vec<(String, String)>,
}

#[derive(Debug, PartialEq)]
struct RuntimeLauncher {
    /// `(locale, name)` pairs from `<name locale="...">`.
    names: Vec<(String, String)>,
    file_path: String,
    parameters: String,
    trial: bool,
    hidden: bool,
    requires_64_bit: bool,
}

impl InstallerData {
    fn title(&self, locale: &str) -> Option<&str> {
        localized_value(&self.titles, locale)
    }
}

impl RuntimeLauncher {
    fn name(&self, locale: &str) -> Option<&str> {
        localized_value(&self.names, locale)
    }
}

fn localized_value<'a>(entries: &'a [(String, String)], locale: &str) -> Option<&'a str> {
    let find = |target: &str| {
        entries
            .iter()
            .find(|(l, _)| l.eq_ignore_ascii_case(target))
            .map(|(_, value)| value.as_str())
    };
    find(locale)
        .or_else(|| find(DEFAULT_LOCALE))
        .or_else(|| entries.first().map(|(_, value)| value.as_str()))
}

fn parse_xml_bool(text: Option<&str>) -> bool {
    text.is_some_and(|t| t == "1" || t.eq_ignore_ascii_case("true"))
}

/// Parses both manifest generations: `<game manifestVersion="3.0">` (titles in
/// `<localeInfo><title>`) and `<DiPManifest>` (titles in `<gameTitles><gameTitle>`).
fn parse_installer_data(text: &str) -> Option<InstallerData> {
    let doc = xml::Document::parse(text)?;
    let mut data = InstallerData::default();

    for node in doc.descendants() {
        match node.tag_name() {
            // Launchers carry their own <contentID>; only the top-level list identifies the game.
            "contentID" if node.parent().is_some_and(|p| p.has_tag_name("contentIDs")) => {
                push_text(&mut data.content_ids, node)
            }
            "localeInfo" => {
                if let Some(title) = node.child_text("title") {
                    let locale = node.attribute("locale").unwrap_or_default();
                    data.titles.push((locale.to_owned(), title.to_owned()));
                }
            }
            "gameTitle" => {
                if let Some(title) = node.text().map(str::trim).filter(|t| !t.is_empty()) {
                    let locale = node.attribute("locale").unwrap_or_default();
                    data.titles.push((locale.to_owned(), title.to_owned()));
                }
            }
            "include" => {
                if let Some(parent) = node.parent().filter(|p| p.has_tag_name("includes"))
                    && let Some(path) = node.text().map(str::trim).filter(|p| !p.is_empty())
                    && is_gdf_dll_path(path)
                {
                    let locale = parent.attribute("locale").unwrap_or_default();
                    data.gdf_includes.push((locale.to_owned(), path.to_owned()));
                }
            }
            "launcher" if node.parent().is_some_and(|p| p.has_tag_name("runtime")) => {
                if let Some(file_path) = node.child_text("filePath") {
                    let names = node
                        .children()
                        .filter(|child| child.has_tag_name("name"))
                        .filter_map(|child| {
                            let label = child.text().map(str::trim).filter(|s| !s.is_empty())?;
                            let locale = child.attribute("locale").unwrap_or_default();
                            Some((locale.to_owned(), label.to_owned()))
                        })
                        .collect();
                    data.launchers.push(RuntimeLauncher {
                        names,
                        file_path: file_path.to_owned(),
                        parameters: node.child_text("parameters").unwrap_or_default().to_owned(),
                        trial: parse_xml_bool(node.child_text("trial")),
                        hidden: parse_xml_bool(node.child_text("hidden")),
                        requires_64_bit: parse_xml_bool(node.child_text("requires64BitOS")),
                    });
                }
            }
            _ => {}
        }
    }
    Some(data)
}

fn push_text(list: &mut Vec<String>, node: xml::Node<'_, '_>) {
    if let Some(text) = node.text().map(str::trim).filter(|t| !t.is_empty()) {
        list.push(text.to_owned());
    }
}

/// Turns a manifest path like `[HKEY_LOCAL_MACHINE\...\Install Dir]bin\game.exe` into a real path.
/// When the registry reference cannot be read, the game's install folder is used instead.
fn resolve_manifest_path(
    file_path: &str,
    install_dir: &Path,
    read_ref: &dyn Fn(&str) -> Option<String>,
) -> PathBuf {
    let file_path = file_path.replace('/', "\\");
    let (base, rest) = match file_path.strip_prefix('[').and_then(|s| s.split_once(']')) {
        Some((reference, rest)) => (
            read_ref(reference)
                .map(|raw| trim_registry_path(&raw))
                .filter(|dir| !dir.as_os_str().is_empty())
                .unwrap_or_else(|| install_dir.to_path_buf()),
            rest.to_owned(),
        ),
        None => (install_dir.to_path_buf(), file_path),
    };
    let rest = rest.trim_start_matches('\\');
    if rest.is_empty() {
        base
    } else {
        base.join(rest)
    }
}

/// Joins `relative` under `dir`, rejecting traversal (`..`), drive prefixes, and root paths.
fn join_inside(dir: &Path, relative: &str) -> Option<PathBuf> {
    let normalized = relative.trim().replace('/', "\\");
    let trimmed = normalized.trim_start_matches('\\');
    if trimmed.is_empty() {
        return None;
    }
    let mut joined = dir.to_path_buf();
    for component in Path::new(trimmed).components() {
        match component {
            Component::Normal(part) => joined.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(joined)
}

/// Whether `path` lies inside `dir` (case-insensitive prefix match).
fn is_inside(dir: &Path, path: &Path) -> bool {
    let prefix = format!("{}\\", folder_key(dir));
    folder_key(path).starts_with(&prefix)
}

fn is_gdf_dll_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("gdfbinary") && lower.ends_with(".dll")
}

fn is_gdf_dll_path(path: &str) -> bool {
    let file_name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    is_gdf_dll_name(file_name)
}

// ---------------------------------------------------------------------------------------------
// Game Definition File
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Default, PartialEq)]
struct Gdf {
    name: String,
    /// Primary play task: `(path relative to the game folder, arguments)`.
    primary: Option<(String, String)>,
    executables: Vec<String>,
}

/// Collects candidate `GDFBinary*.dll` paths in priority order: studio registry value, manifest
/// `<localeFilters>` includes, then direct probes in `dir` and `dir\__Installer`.
fn gdf_candidates(
    dir: &Path,
    locale: &str,
    registry_gdf: Option<&Path>,
    manifest_gdfs: &[(String, String)],
) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut push = |path: PathBuf| {
        let key = folder_key(&path);
        if !key.is_empty() && !candidates.iter().any(|p| folder_key(p) == key) {
            candidates.push(path);
        }
    };

    if let Some(path) = registry_gdf
        && is_inside(dir, path)
    {
        push(path.to_path_buf());
    }

    // Manifest <localeFilters> entries: installed locale first, then en_US, then any other locale.
    for target in [Some(locale), Some(DEFAULT_LOCALE), None] {
        for (entry_locale, rel) in manifest_gdfs {
            let matches = target.is_none_or(|t| entry_locale.eq_ignore_ascii_case(t));
            if matches && let Some(path) = join_inside(dir, rel) {
                push(path);
            }
        }
    }

    let dirs = [dir.to_path_buf(), dir.join("__Installer")];
    for search_dir in &dirs {
        for lang in [locale, DEFAULT_LOCALE] {
            push(search_dir.join(format!("GDFBinary_{lang}_64.dll")));
            push(search_dir.join(format!("GDFBinary_{lang}.dll")));
        }
        push(search_dir.join("GDFBinary_64.dll"));
        push(search_dir.join("GDFBinary.dll"));
    }

    for search_dir in &dirs {
        let mut found: Vec<PathBuf> = fs::read_dir(search_dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(is_gdf_dll_name)
            })
            .collect();
        found.sort();
        for path in found {
            push(path);
        }
    }

    candidates
}

/// Reads the GDF XML from `GDFBinary*.dll` in the game folder or `__Installer\`, preferring the
/// installed locale, then `en_US`, then any language.
fn read_gdf(
    dir: &Path,
    locale: &str,
    registry_gdf: Option<&Path>,
    manifest_gdfs: &[(String, String)],
) -> Option<String> {
    gdf_candidates(dir, locale, registry_gdf, manifest_gdfs)
        .into_iter()
        .filter(|path| path.is_file())
        .find_map(|dll| read_gdf_resource(&dll))
}

/// Loads the DLL as a data file (no code runs) and copies out its `DATA/__GDF_XML` resource.
fn read_gdf_resource(dll: &Path) -> Option<String> {
    let module = DataModule::load(dll)?;
    module
        .resource(w!("__GDF_XML"), w!("DATA"))
        .map(decode_text)
}

fn parse_gdf(text: &str) -> Option<Gdf> {
    let doc = xml::Document::parse(text)?;
    let element = |name: &str| doc.descendants().find(|n| n.has_tag_name(name));

    let mut gdf = Gdf {
        name: element("GameDefinition")
            .and_then(|def| def.child_text("Name"))
            .unwrap_or_default()
            .to_owned(),
        ..Gdf::default()
    };
    gdf.primary = element("Primary").and_then(|primary| {
        let task = primary.children().find(|c| c.has_tag_name("FileTask"))?;
        let path = task.attribute("path").filter(|p| !p.is_empty())?;
        Some((
            path.to_owned(),
            task.attribute("arguments").unwrap_or_default().to_owned(),
        ))
    });
    gdf.executables = doc
        .descendants()
        .filter(|n| n.has_tag_name("GameExecutable"))
        .filter_map(|n| n.attribute("path").filter(|p| !p.is_empty()))
        .map(str::to_owned)
        .collect();
    Some(gdf)
}

// ---------------------------------------------------------------------------------------------
// Building the game
// ---------------------------------------------------------------------------------------------

/// Tokens in a launcher's executable stem that identify a setup, configuration, or utility tool
/// rather than the game itself.
const AUX_EXE_TOKENS: &[&str] = &[
    "setup",
    "config",
    "configure",
    "configuration",
    "settings",
    "benchmark",
    "editor",
    "dedserv",
    "server",
    "unins",
    "uninstall",
    "cleanup",
    "touchup",
    "redist",
    "vcredist",
    "dxsetup",
    "activationui",
    "crashreporter",
    "errorreporter",
];

/// Suffixes on a CamelCase / unseparated executable stem (e.g. `JadeEmpireConfig.exe`).
const AUX_EXE_SUFFIXES: &[&str] = &["config", "setup", "settings", "configtool", "configuration"];

/// Standalone words in a launcher's `<name>` that identify a secondary tool when absent from the
/// game's own title.
const AUX_NAME_WORDS: &[&str] = &[
    "configuration",
    "config",
    "configure",
    "settings",
    "setup",
    "benchmark",
    "editor",
    "manual",
    "readme",
    "documentation",
    "uninstall",
    "repair",
    "utility",
    "tool",
];

/// Executables inside an EA install folder that belong to EA's installer/activation plumbing and
/// must never be used as a fallback launch target.
const INSTALLER_EXES: &[&str] = &[
    "cleanup.exe",
    "touchup.exe",
    "pifc.exe",
    "activationui.exe",
    "eauninstall.exe",
];

fn is_installer_exe(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
        INSTALLER_EXES
            .iter()
            .any(|helper| n.eq_ignore_ascii_case(helper))
    })
}

fn is_auxiliary_exe(path: &Path) -> bool {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let lower = stem.to_ascii_lowercase();
    if lower
        .split(['_', '-', '.', ' '])
        .any(|token| AUX_EXE_TOKENS.contains(&token))
    {
        return true;
    }
    AUX_EXE_SUFFIXES
        .iter()
        .any(|suffix| lower.ends_with(suffix))
}

fn contains_word(text: &str, word: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric())
        .any(|part| part.eq_ignore_ascii_case(word))
}

fn is_auxiliary_launcher(
    launcher: &RuntimeLauncher,
    path: &Path,
    locale: &str,
    game_name: &str,
) -> bool {
    if is_auxiliary_exe(path) {
        return true;
    }
    let game_lower = game_name.to_lowercase();
    for name in [launcher.name(DEFAULT_LOCALE), launcher.name(locale)]
        .into_iter()
        .flatten()
    {
        let lower = name.to_lowercase();
        if lower.contains("dedicated server") && !game_lower.contains("dedicated server") {
            return true;
        }
        if AUX_NAME_WORDS
            .iter()
            .any(|word| contains_word(&lower, word) && !contains_word(&game_lower, word))
        {
            return true;
        }
    }
    false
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

/// Builds a concise label for an alternate EA `<runtime>` launcher by stripping the repeated game
/// or primary launcher title prefix when present.
fn alt_launch_label(raw_name: Option<&str>, prefixes: &[&str], path: &Path) -> String {
    if let Some(raw) = raw_name {
        let clean = search_name(raw);
        for prefix in prefixes {
            let clean_prefix = search_name(prefix);
            if clean_prefix.is_empty() {
                continue;
            }
            if let Some(rest) = strip_prefix_boundary(&clean, &clean_prefix) {
                let trimmed = rest
                    .trim_start_matches([' ', '-', ':', '–', '—', '|'])
                    .trim();
                let unwrapped = trimmed
                    .strip_prefix('(')
                    .and_then(|inner| inner.strip_suffix(')'))
                    .filter(|inner| !inner.contains(['(', ')']))
                    .map_or(trimmed, str::trim);
                if !unwrapped.is_empty() {
                    return unwrapped.to_owned();
                }
            }
        }
        if !clean.is_empty() {
            return clean;
        }
    }
    path.file_stem()
        .map_or_default(|stem| stem.to_string_lossy().into_owned())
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

/// Chooses the game's primary `Play` action and any secondary `<runtime>` launchers for
/// `alt_launches`.
///
/// Sources in priority order:
/// 1. Non-trial, non-hidden `<runtime>` launchers from `installerdata.xml`, ranked so primary
///    game executables beat setup/configuration utilities and 64-bit launchers are preferred.
/// 2. The GDF's `<Primary>` task, then its `<GameExecutable>` list.
/// 3. The uninstall entry's `DisplayIcon` `.exe` inside `candidate.dir` as a final fallback.
fn resolve_launches(
    data: &InstallerData,
    gdf: Option<&Gdf>,
    candidate: &Candidate,
    locale: &str,
    game_name: &str,
    read_ref: &dyn Fn(&str) -> Option<String>,
    file_exists: &dyn Fn(&Path) -> bool,
) -> Option<(Launch, Vec<LaunchOption>)> {
    let icon_exe = candidate
        .icon
        .as_ref()
        .map(|icon| icon.path.as_path())
        .filter(|path| {
            has_extension(path, &["exe"])
                && is_inside(&candidate.dir, path)
                && !is_installer_exe(path)
        });
    let icon_key = icon_exe.map(folder_key);

    // 1. Runtime launchers from installerdata.xml.
    let mut runtime: Vec<(usize, &RuntimeLauncher, PathBuf, String)> = data
        .launchers
        .iter()
        .filter(|launcher| !launcher.trial && !launcher.hidden)
        .enumerate()
        .filter_map(|(idx, launcher)| {
            let path = resolve_manifest_path(&launcher.file_path, &candidate.dir, read_ref);
            file_exists(&path).then(|| (idx, launcher, path, launcher.parameters.trim().to_owned()))
        })
        .collect();

    if !runtime.is_empty() {
        runtime.sort_by_key(|(idx, launcher, path, _)| {
            let auxiliary = is_auxiliary_launcher(launcher, path, locale, game_name);
            let matches_icon = icon_key
                .as_deref()
                .is_some_and(|key| folder_key(path) == key);
            (auxiliary, !launcher.requires_64_bit, !matches_icon, *idx)
        });

        let (_, primary_launcher, primary_path, primary_args) = runtime.remove(0);
        let primary_name = primary_launcher.name(locale).unwrap_or_default();
        let prefixes = [primary_name, game_name];
        let primary = Launch::Exe {
            path: primary_path,
            args: primary_args,
            working_dir: None,
        };

        let mut alt_launches: Vec<LaunchOption> = Vec::new();
        for (_, launcher, path, args) in runtime {
            let label = alt_launch_label(launcher.name(locale), &prefixes, &path);
            let launch = Launch::Exe {
                path,
                args,
                working_dir: None,
            };
            let duplicate = same_launch(&primary, &launch)
                || alt_launches.iter().any(|other| {
                    same_launch(&other.launch, &launch) || other.label.eq_ignore_ascii_case(&label)
                });
            if !duplicate && !label.is_empty() {
                alt_launches.push(LaunchOption { label, launch });
            }
        }
        return Some((primary, alt_launches));
    }

    // 2. Game Definition File: <Primary> task, then <GameExecutable> list (game exes before tools).
    if let Some(gdf) = gdf {
        if let Some((rel, args)) = &gdf.primary
            && let Some(path) = join_inside(&candidate.dir, rel)
            && file_exists(&path)
        {
            return Some((
                Launch::Exe {
                    path,
                    args: args.trim().to_owned(),
                    working_dir: None,
                },
                Vec::new(),
            ));
        }

        let mut executables: Vec<(usize, PathBuf)> = gdf
            .executables
            .iter()
            .enumerate()
            .filter_map(|(idx, rel)| {
                let path = join_inside(&candidate.dir, rel)?;
                (file_exists(&path) && !is_installer_exe(&path)).then_some((idx, path))
            })
            .collect();
        executables.sort_by_key(|(idx, path)| {
            let auxiliary = is_auxiliary_exe(path);
            let matches_icon = icon_key
                .as_deref()
                .is_some_and(|key| folder_key(path) == key);
            (auxiliary, !matches_icon, *idx)
        });
        if let Some((_, path)) = executables.into_iter().next() {
            return Some((
                Launch::Exe {
                    path,
                    args: String::new(),
                    working_dir: None,
                },
                Vec::new(),
            ));
        }
    }

    // 3. Final fallback: the uninstall entry's DisplayIcon .exe inside the install folder.
    let path = icon_exe.filter(|path| file_exists(path))?;
    Some((
        Launch::Exe {
            path: path.to_path_buf(),
            args: String::new(),
            working_dir: None,
        },
        Vec::new(),
    ))
}

struct Names<'a> {
    store: Option<&'a str>,
    registry: &'a str,
    installer: Option<&'a str>,
    gdf: Option<&'a str>,
}

impl Names<'_> {
    /// Store title first, so EA names match how Steam and Epic names appear (with ™ and ®).
    fn choose(&self, dir: &Path) -> String {
        [self.store, Some(self.registry), self.installer, self.gdf]
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|name| !name.is_empty())
            .map(str::to_owned)
            .or_else(|| dir.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default()
    }
}

fn game_id(data: &InstallerData, candidate: &Candidate) -> String {
    let id = data
        .content_ids
        .first()
        .cloned()
        .or_else(|| (!candidate.product_guid.is_empty()).then(|| candidate.product_guid.clone()))
        .unwrap_or_else(|| folder_key(&candidate.dir));
    format!("ea:{id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Real installerdata.xml of Syndicate (manifestVersion 3.0, trimmed).
    const SYNDICATE_DATA: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<game gameVersion="2.0.0.3" manifestVersion="3.0">
  <contentIDs>
    <contentID>1025174</contentID>
    <contentID>1009340</contentID>
  </contentIDs>
  <metadata>
    <localeInfo locale="en_US">
      <title>Syndicate</title>
      <eula name="Syndicate End User License Agreement">/Support/eula/en_US_eula.rtf</eula>
    </localeInfo>
  </metadata>
  <executable>
    <filePath>/__Installer/touchup.exe</filePath>
    <parameters>install -locale {locale} -installPath "{installLocation}" -autologging</parameters>
  </executable>
</game>"#;

    // Newer manifest generation (DiPManifest), from EA's documented layout.
    const DIP_DATA: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<DiPManifest version="4.0">
  <contentIDs><contentID>1035052</contentID></contentIDs>
  <gameTitles>
    <gameTitle locale="de_DE">Titanfall 2 DE</gameTitle>
    <gameTitle locale="en_US">Titanfall 2</gameTitle>
  </gameTitles>
  <runtime>
    <launcher uid="trial">
      <filePath>[HKEY_LOCAL_MACHINE\SOFTWARE\Respawn\Titanfall2\Install Dir]Titanfall2_trial.exe</filePath>
      <trial>1</trial>
    </launcher>
    <launcher uid="full">
      <name locale="en_US">Titanfall 2</name>
      <filePath>[HKEY_LOCAL_MACHINE\SOFTWARE\Respawn\Titanfall2\Install Dir]Titanfall2.exe</filePath>
      <parameters> -multiple </parameters>
      <trial>0</trial>
      <contentID>999</contentID>
    </launcher>
  </runtime>
</DiPManifest>"#;

    // GDF XML from Theme Hospital's GDFBinary_en_US.dll (trimmed); stored there as UTF-16 LE.
    const THEME_HOSPITAL_GDF: &str = r#"<?xml version="1.0" encoding="utf-16"?>
<GameDefinitionFile xmlns:baseTypes="urn:schemas-microsoft-com:GamesExplorerBaseTypes.v1" xmlns="urn:schemas-microsoft-com:GameDescription.v1">
	<GameDefinition gameID="{5118A4C2-C8A4-4CE5-AC37-F3E51C25402F}">
		<Name>Theme Hospital</Name>
		<GameExecutables>
			<GameExecutable path="data\Game\DOSBox\EALaunchHelper.exe" />
		</GameExecutables>
		<ExtendedProperties>
			<GameTasks>
				<Play>
					<Primary>
						<FileTask path="data\Game\DOSBox\EALaunchHelper.exe" arguments="" />
					</Primary>
					<Task index="1" name="Theme Hospital End User License Agreement">
						<FileTask path="support\eula\en_US_eula.rtf" arguments="" />
					</Task>
				</Play>
			</GameTasks>
		</ExtendedProperties>
	</GameDefinition>
</GameDefinitionFile>"#;

    fn no_registry(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn parses_legacy_installer_data() {
        let data = parse_installer_data(SYNDICATE_DATA).unwrap();
        assert_eq!(data.content_ids, ["1025174", "1009340"]);
        assert_eq!(data.title("en_US"), Some("Syndicate"));
        assert_eq!(data.title("fr_FR"), Some("Syndicate"));
        // <executable> is EA's installer, not the game.
        assert!(data.launchers.is_empty());
    }

    #[test]
    fn parses_dip_manifest() {
        let data = parse_installer_data(DIP_DATA).unwrap();
        assert_eq!(data.content_ids, ["1035052"]);
        assert_eq!(data.title("de_DE"), Some("Titanfall 2 DE"));
        assert_eq!(data.title("pt_PT"), Some("Titanfall 2"));
        assert_eq!(data.launchers.len(), 2);
        assert!(data.launchers[0].trial);
        assert!(!data.launchers[1].trial);
    }

    fn all_exist(_: &Path) -> bool {
        true
    }

    #[test]
    fn runtime_launcher_resolves_registry_path_and_skips_trial() {
        let data = parse_installer_data(DIP_DATA).unwrap();
        let read = |reference: &str| {
            (reference == r"HKEY_LOCAL_MACHINE\SOFTWARE\Respawn\Titanfall2\Install Dir")
                .then(|| r"D:\Games\Titanfall2\".to_owned())
        };
        let candidate = Candidate {
            dir: PathBuf::from(r"C:\x"),
            ..Default::default()
        };
        let (launch, alts) = resolve_launches(
            &data,
            None,
            &candidate,
            "en_US",
            "Titanfall 2",
            &read,
            &all_exist,
        )
        .unwrap();
        assert_eq!(
            launch,
            Launch::Exe {
                path: PathBuf::from(r"D:\Games\Titanfall2\Titanfall2.exe"),
                args: "-multiple".into(),
                working_dir: None,
            }
        );
        assert!(alts.is_empty());
    }

    #[test]
    fn unreadable_registry_reference_falls_back_to_install_dir() {
        let path = resolve_manifest_path(
            r"[HKEY_LOCAL_MACHINE\SOFTWARE\Missing\Install Dir]bin/game.exe",
            Path::new(r"C:\Games\X"),
            &no_registry,
        );
        assert_eq!(path, PathBuf::from(r"C:\Games\X\bin\game.exe"));
        let relative = resolve_manifest_path("game.exe", Path::new(r"C:\Games\X"), &no_registry);
        assert_eq!(relative, PathBuf::from(r"C:\Games\X\game.exe"));
    }

    #[test]
    fn gdf_primary_task_is_the_launch_target() {
        let gdf = parse_gdf(THEME_HOSPITAL_GDF).unwrap();
        assert_eq!(gdf.name, "Theme Hospital");
        assert_eq!(
            gdf.primary,
            Some((r"data\Game\DOSBox\EALaunchHelper.exe".into(), String::new()))
        );

        let dir = Path::new(r"C:\Program Files\EA Games\Theme Hospital");
        let data = parse_installer_data(SYNDICATE_DATA).unwrap();
        let candidate = Candidate {
            dir: dir.to_path_buf(),
            ..Default::default()
        };
        let (launch, alts) = resolve_launches(
            &data,
            Some(&gdf),
            &candidate,
            "en_US",
            "Theme Hospital",
            &no_registry,
            &all_exist,
        )
        .unwrap();
        assert_eq!(
            launch,
            Launch::Exe {
                path: dir.join(r"data\Game\DOSBox\EALaunchHelper.exe"),
                args: String::new(),
                working_dir: None,
            }
        );
        assert!(alts.is_empty());
    }

    #[test]
    fn prefers_game_over_configuration_and_keeps_config_as_alt_launch() {
        // Real runtime layout of Medal of Honor: Pacific Assault (Configuration listed first).
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<DiPManifest version="4.0">
  <contentIDs><contentID>1019521</contentID></contentIDs>
  <runtime>
    <launcher uid="1-2">
      <name locale="en_US">Medal of Honor: Pacific Assault Configuration</name>
      <name locale="fr_FR">Medal of Honor Batailles du Pacifique Configuration</name>
      <filePath>[HKEY_LOCAL_MACHINE\SOFTWARE\EA Games\Medal of Honor Pacific Assault\Install Dir]mohpa_setup.exe</filePath>
      <parameters />
      <requires64BitOS>0</requires64BitOS>
      <trial>0</trial>
    </launcher>
    <launcher uid="2-2">
      <name locale="en_US">Medal of Honor: Pacific Assault</name>
      <name locale="fr_FR">Medal of Honor Batailles du Pacifique</name>
      <filePath>[HKEY_LOCAL_MACHINE\SOFTWARE\EA Games\Medal of Honor Pacific Assault\Install Dir]mohpa.exe</filePath>
      <parameters />
      <requires64BitOS>0</requires64BitOS>
      <trial>0</trial>
    </launcher>
  </runtime>
</DiPManifest>"#;
        let data = parse_installer_data(xml).unwrap();
        let dir = PathBuf::from(r"C:\Program Files\EA Games\Medal of Honor Pacific Assault");
        let candidate = Candidate {
            dir: dir.clone(),
            icon: Some(IconRef::file(dir.join("mohpa.exe"))),
            ..Default::default()
        };
        let (launch, alts) = resolve_launches(
            &data,
            None,
            &candidate,
            "en_US",
            "Medal of Honor™ Pacific Assault",
            &no_registry,
            &all_exist,
        )
        .unwrap();
        assert_eq!(
            launch,
            Launch::Exe {
                path: dir.join("mohpa.exe"),
                args: String::new(),
                working_dir: None,
            }
        );
        assert_eq!(
            alts,
            [LaunchOption {
                label: "Configuration".into(),
                launch: Launch::Exe {
                    path: dir.join("mohpa_setup.exe"),
                    args: String::new(),
                    working_dir: None,
                },
            }]
        );
    }

    #[test]
    fn skips_hidden_launchers_and_prefers_64_bit_build() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<DiPManifest version="4.0">
  <contentIDs><contentID>100</contentID></contentIDs>
  <runtime>
    <launcher uid="hidden">
      <name locale="en_US">Hidden Tool</name>
      <filePath>hidden.exe</filePath>
      <hidden>1</hidden>
      <requires64BitOS>1</requires64BitOS>
    </launcher>
    <launcher uid="x86">
      <name locale="en_US">Sample Game (32-bit)</name>
      <filePath>game_x86.exe</filePath>
      <hidden>0</hidden>
      <requires64BitOS>0</requires64BitOS>
    </launcher>
    <launcher uid="x64">
      <name locale="en_US">Sample Game (64-bit)</name>
      <filePath>game_x64.exe</filePath>
      <hidden>0</hidden>
      <requires64BitOS>1</requires64BitOS>
    </launcher>
  </runtime>
</DiPManifest>"#;
        let data = parse_installer_data(xml).unwrap();
        let dir = PathBuf::from(r"C:\Games\Sample");
        let candidate = Candidate {
            dir: dir.clone(),
            ..Default::default()
        };
        let (launch, alts) = resolve_launches(
            &data,
            None,
            &candidate,
            "en_US",
            "Sample Game",
            &no_registry,
            &all_exist,
        )
        .unwrap();
        assert_eq!(
            launch,
            Launch::Exe {
                path: dir.join("game_x64.exe"),
                args: String::new(),
                working_dir: None,
            }
        );
        assert_eq!(
            alts,
            [LaunchOption {
                label: "32-bit".into(),
                launch: Launch::Exe {
                    path: dir.join("game_x86.exe"),
                    args: String::new(),
                    working_dir: None,
                },
            }]
        );
    }

    #[test]
    fn gdf_candidates_cover_installer_folder_manifest_and_registry() {
        // Real Jade Empire manifest shape: empty <runtime /> and GDF inside __Installer\.
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<DiPManifest version="4.0">
  <contentIDs><contentID>1019681</contentID></contentIDs>
  <runtime />
  <installMetaData>
    <localeFilters>
      <includes locale="en_US">
        <include>/Support/readme/readme.txt</include>
        <include>/__Installer/GDFBinary_en_US.dll</include>
        <include>/../outside/GDFBinary_en_US.dll</include>
      </includes>
      <includes locale="de_DE">
        <include>/__Installer/GDFBinary_de_DE.dll</include>
      </includes>
    </localeFilters>
  </installMetaData>
</DiPManifest>"#;
        let data = parse_installer_data(xml).unwrap();
        assert_eq!(
            data.gdf_includes,
            [
                ("en_US".into(), "/__Installer/GDFBinary_en_US.dll".into()),
                ("en_US".into(), "/../outside/GDFBinary_en_US.dll".into()),
                ("de_DE".into(), "/__Installer/GDFBinary_de_DE.dll".into()),
            ]
        );

        let dir = Path::new(r"C:\Program Files\EA Games\Jade Empire");
        let reg_gdf = dir.join(r"__Installer\GDFBinary_en_US.dll");
        let outside = Path::new(r"C:\Other\GDFBinary_en_US.dll");

        // Registry path inside dir comes first; traversal and outside-dir paths are rejected.
        let list = gdf_candidates(dir, "en_US", Some(&reg_gdf), &data.gdf_includes);
        assert_eq!(list.first(), Some(&reg_gdf));
        assert!(list.iter().all(|path| is_inside(dir, path)));
        assert!(list.contains(&dir.join("GDFBinary.dll")));
        assert!(list.contains(&dir.join(r"__Installer\GDFBinary_en_US_64.dll")));

        let without_reg = gdf_candidates(dir, "en_US", Some(outside), &[]);
        assert!(!without_reg.contains(&outside.to_path_buf()));
        assert!(without_reg.contains(&reg_gdf));
    }

    #[test]
    fn falls_back_to_display_icon_exe_when_runtime_and_gdf_are_empty() {
        let dir = PathBuf::from(r"C:\Program Files\EA Games\Jade Empire");
        let data = InstallerData::default();
        let candidate = Candidate {
            dir: dir.clone(),
            icon: Some(IconRef::file(dir.join("JadeEmpire.exe"))),
            ..Default::default()
        };
        let (launch, alts) = resolve_launches(
            &data,
            None,
            &candidate,
            "en_US",
            "Jade Empire",
            &no_registry,
            &all_exist,
        )
        .unwrap();
        assert_eq!(
            launch,
            Launch::Exe {
                path: dir.join("JadeEmpire.exe"),
                args: String::new(),
                working_dir: None,
            }
        );
        assert!(alts.is_empty());

        // Installer helpers and icons outside the install folder are never chosen as Play.
        let cleanup = Candidate {
            dir: dir.clone(),
            icon: Some(IconRef::file(dir.join(r"__Installer\Cleanup.exe"))),
            ..Default::default()
        };
        assert!(
            resolve_launches(
                &data,
                None,
                &cleanup,
                "en_US",
                "Jade Empire",
                &no_registry,
                &all_exist
            )
            .is_none()
        );
        let outside = Candidate {
            dir,
            icon: Some(IconRef::file(r"C:\Other\Game.exe")),
            ..Default::default()
        };
        assert!(
            resolve_launches(
                &data,
                None,
                &outside,
                "en_US",
                "Jade Empire",
                &no_registry,
                &all_exist
            )
            .is_none()
        );
    }

    #[test]
    fn infers_install_dir_from_display_icon_when_location_is_blank() {
        let dir = std::env::temp_dir().join(format!("gm-core-ea-infer-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("__Installer")).unwrap();
        fs::create_dir_all(dir.join(r"Game\Bin")).unwrap();
        fs::write(installer_data_path(&dir), SYNDICATE_DATA).unwrap();

        let icon = IconRef::file(dir.join(r"Game\Bin\Game.exe"));
        assert_eq!(infer_dir_from_icon(&icon), Some(dir.clone()));

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn registry_subkey_paths_adds_wow64_case_insensitively() {
        assert_eq!(
            registry_subkey_paths(r"Software\BioWare\Jade Empire"),
            [
                r"Software\BioWare\Jade Empire",
                r"SOFTWARE\WOW6432Node\BioWare\Jade Empire",
            ]
        );
        assert_eq!(
            registry_subkey_paths(r"SOFTWARE\Wow6432Node\BioWare\Jade Empire"),
            [r"SOFTWARE\Wow6432Node\BioWare\Jade Empire"]
        );
    }

    #[test]
    fn trims_quotes_from_registry_paths() {
        assert_eq!(
            trim_registry_path(r#"  "C:\Program Files\EA Games\Jade Empire\"  "#),
            PathBuf::from(r"C:\Program Files\EA Games\Jade Empire\")
        );
    }

    #[test]
    fn decodes_utf16_resource_text() {
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(THEME_HOSPITAL_GDF.encode_utf16().flat_map(u16::to_le_bytes));
        bytes.extend([0, 0]);
        let text = decode_text(&bytes);
        assert_eq!(text, THEME_HOSPITAL_GDF);
        assert_eq!(parse_gdf(&text).unwrap().name, "Theme Hospital");

        assert_eq!(decode_text(b"<a/>"), "<a/>");
    }

    // Real installerdata.xml of Bejeweled 3 (manifestVersion 2.1, trimmed). On disk it is UTF-16 LE
    // with a BOM, unlike the UTF-8 files of newer manifests.
    const BEJEWELED_DATA: &str = r#"<?xml version="1.0" encoding="utf-16"?>
<game gameVersion="1.1.13.4753" manifestVersion="2.1">
  <contentIDs>
    <contentID>71715</contentID>
  </contentIDs>
  <metadata>
    <os minVersion="5.1"></os>
    <localeInfo locale="en_US">
      <title>Bejeweled® 3</title>
      <exclude>/Bejeweled 3 BP/Bejeweled3.exe</exclude>
    </localeInfo>
    <localeInfo locale="pt_BR">
      <title>Bejeweled® 3</title>
    </localeInfo>
  </metadata>
</game>"#;

    fn utf16_file(text: &str) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        bytes
    }

    #[test]
    fn reads_utf16_installer_data() {
        let text = decode_text(&utf16_file(BEJEWELED_DATA));
        let data = parse_installer_data(&text).unwrap();
        assert_eq!(data.content_ids, ["71715"]);
        assert_eq!(data.title("pt_BR"), Some("Bejeweled® 3"));
    }

    #[test]
    fn reads_installer_data_files_in_both_encodings() {
        let dir = std::env::temp_dir().join(format!("gm-core-ea-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let utf16 = dir.join("utf16.xml");
        let utf8 = dir.join("utf8.xml");
        fs::write(&utf16, utf16_file(BEJEWELED_DATA)).unwrap();
        fs::write(&utf8, SYNDICATE_DATA).unwrap();

        let ids = |path: &Path| {
            parse_installer_data(&read_text(path).unwrap())
                .unwrap()
                .content_ids
        };
        assert_eq!(ids(&utf16), ["71715"]);
        assert_eq!(ids(&utf8), ["1025174", "1009340"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rejects_broken_xml() {
        assert!(parse_installer_data("<game><contentIDs>").is_none());
        assert!(parse_gdf("not xml").is_none());
    }

    #[test]
    fn name_prefers_store_title() {
        let dir = Path::new(r"C:\Program Files\EA Games\Syndicate (1993)");
        let mut names = Names {
            store: Some("Syndicate™ (1993)"),
            registry: "Syndicate",
            installer: Some("Syndicate"),
            gdf: Some("Syndicate"),
        };
        assert_eq!(names.choose(dir), "Syndicate™ (1993)");
        names.store = None;
        names.registry = "";
        assert_eq!(names.choose(dir), "Syndicate");
        names.installer = None;
        names.gdf = None;
        assert_eq!(names.choose(dir), "Syndicate (1993)");
    }

    #[test]
    fn candidates_are_merged_by_folder() {
        let mut list = Vec::new();
        add_candidate(
            &mut list,
            Candidate {
                dir: PathBuf::from(r"C:\Program Files\EA Games\Theme Hospital\"),
                product_guid: "{5118A4C2}".into(),
                ea_uninstaller: true,
                ..Default::default()
            },
        );
        add_candidate(
            &mut list,
            Candidate {
                dir: PathBuf::from(r"c:\program files\ea games\theme hospital"),
                display_name: "Theme Hospital".into(),
                ..Default::default()
            },
        );
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].display_name, "Theme Hospital");
        assert_eq!(list[0].product_guid, "{5118A4C2}");
        assert!(list[0].ea_uninstaller);
    }

    #[test]
    fn recognizes_ea_installer_cleanup() {
        // Real UninstallString values: Syndicate (EA app) and The Sims 4 (other installer).
        assert!(is_ea_uninstaller(
            r#""C:\Program Files (x86)\Common Files\EAInstaller\Syndicate\Cleanup.exe" uninstall_game -autologging"#
        ));
        assert!(!is_ea_uninstaller(r#""C:\Games\The Sims 4\unins000.exe""#));
        assert!(!is_ea_uninstaller(""));
    }

    #[test]
    fn id_uses_first_content_id() {
        let data = parse_installer_data(SYNDICATE_DATA).unwrap();
        assert_eq!(game_id(&data, &Candidate::default()), "ea:1025174");
        let candidate = Candidate {
            product_guid: "{64CF}".into(),
            ..Default::default()
        };
        assert_eq!(game_id(&InstallerData::default(), &candidate), "ea:{64CF}");
    }
}
