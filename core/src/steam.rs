//! Finds games installed through Steam.
//!
//! Games come from each library's `appmanifest_<appid>.acf`. Play goes through Steam
//! (`steam://rungameid/<appid>`), so the game's own program is read from Steam's binary app info
//! cache, `appcache\appinfo.vdf`: the launch entry Steam would use on 64-bit Windows.
//!
//! Cover art (for `covers.rs`): the client's own copy in `appcache\librarycache`, the store's
//! address of the 600 × 900 one, and the store's search by name for other stores' games. The game
//! page's art (for `page_art.rs`) the same way: the client's `library_hero` and `logo`, and the
//! store's `library_hero_2x` (3840 × 1240) and `logo_2x.png`.

use crate::page_art::ArtUrls;
use crate::text::{letters, percent_encode, search_name};
use crate::vdf::BinaryKeys;
use crate::{Error, Game, IconRef, Launch, Result, Store, UNINSTALL_KEYS, on_disk_case, vdf};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// `appinfo.vdf` versions: 28 writes keys in place, 29 keeps them in a string table.
/// The store's own programs, never a game's: play tracking doesn't count them (`play`).
pub(crate) const CLIENT_PROGRAMS: &[&str] = &["steam.exe", "steamwebhelper.exe"];

const APPINFO_V28: u32 = 0x0756_4428;
const APPINFO_V29: u32 = 0x0756_4429;
/// Bytes between an app's size and its KeyValues: info state, last update, PICS token, SHA-1 of
/// the text form, change number and SHA-1 of the binary form.
const APPINFO_ENTRY_HEADER: usize = 60;

/// Whether `game_id` is a Steam game id (`steam:<app_id>`).
pub fn is_steam_id(game_id: &str) -> bool {
    game_id
        .strip_prefix("steam:")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

/// Locates the Steam install directory from the registry.
pub fn install_dir() -> Option<PathBuf> {
    let from_user = windows_registry::CURRENT_USER
        .open(r"Software\Valve\Steam")
        .and_then(|key| key.get_string("SteamPath"));
    let from_machine = || {
        windows_registry::LOCAL_MACHINE
            .open(r"SOFTWARE\WOW6432Node\Valve\Steam")
            .and_then(|key| key.get_string("InstallPath"))
    };
    let path = from_user.or_else(|_| from_machine()).ok()?;
    let path = PathBuf::from(path.replace('/', "\\"));
    path.is_dir().then_some(path)
}

/// Scans every Steam library folder for installed games.
pub fn scan() -> Result<Vec<Game>> {
    let Some(steam) = install_dir() else {
        return Ok(Vec::new());
    };

    let mut games = Vec::new();
    for library in library_folders(&steam)? {
        let steamapps = library.join("steamapps");
        let Ok(dir) = fs::read_dir(&steamapps) else {
            continue;
        };
        for entry in dir.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("appmanifest_")
                && name.ends_with(".acf")
                && let Some(game) = read_manifest(&entry.path(), &steamapps)
            {
                games.push(game);
            }
        }
    }
    add_programs(&steam, &mut games);
    Ok(games)
}

/// Sets each game's program from the app info cache. Without a readable cache the games simply
/// have no program.
fn add_programs(steam: &Path, games: &mut [Game]) {
    let wanted: HashSet<u32> = games.iter().filter_map(app_id).collect();
    let Ok(data) = fs::read(steam.join("appcache").join("appinfo.vdf")) else {
        return;
    };
    let Some(apps) = parse_app_info(&data, &wanted) else {
        return;
    };
    for game in games.iter_mut() {
        let Some(app) = app_id(game).and_then(|id| apps.get(&id)) else {
            continue;
        };
        if let Some(dir) = &game.install_dir {
            game.program = launch_program(app, dir);
        }
    }
}

fn app_id(game: &Game) -> Option<u32> {
    game.id.strip_prefix("steam:")?.parse().ok()
}

/// The app info of the `wanted` apps in `appinfo.vdf`; `None` for an unknown file version. Other
/// apps are skipped without being parsed.
fn parse_app_info(data: &[u8], wanted: &HashSet<u32>) -> Option<HashMap<u32, vdf::Value>> {
    let u32_at = |pos: usize| crate::bytes::u32_at(data, pos);
    let (table, mut pos) = match u32_at(0)? {
        APPINFO_V28 => (None, 8),
        APPINFO_V29 => {
            let offset = u64::from_le_bytes(data.get(8..16)?.try_into().ok()?);
            (
                Some(string_table(data.get(usize::try_from(offset).ok()?..)?)?),
                16,
            )
        }
        _ => return None,
    };
    let keys = table
        .as_deref()
        .map_or(BinaryKeys::Inline, BinaryKeys::Table);

    let mut apps = HashMap::new();
    // Each entry: app id (0 ends the list), size of the rest, fixed header, KeyValues.
    while let Some(id) = u32_at(pos).filter(|&id| id != 0) {
        let Some(size) = u32_at(pos + 4) else {
            break;
        };
        let start = pos + 8;
        let end = start + size as usize;
        if wanted.contains(&id)
            && let Some(kv) = data.get(start + APPINFO_ENTRY_HEADER..end)
            && let Ok(app) = vdf::parse_binary(kv, keys)
        {
            apps.insert(id, app);
        }
        pos = end;
    }
    Some(apps)
}

/// Version 29's key table: a count, then that many null-terminated strings, borrowed directly from
/// the `appinfo.vdf` buffer so unused keys incur zero heap allocations.
fn string_table(data: &[u8]) -> Option<Vec<&[u8]>> {
    let count = u32::from_le_bytes(data.get(..4)?.try_into().ok()?) as usize;
    let table: Vec<&[u8]> = data[4..].split(|&b| b == 0).take(count).collect();
    (table.len() == count).then_some(table)
}

/// The program Steam starts for an app on 64-bit Windows: among the launch entries for Windows,
/// default ones before extra options (editors, tools), 64-bit before unmarked before 32-bit, in
/// Steam's order otherwise. The first whose `.exe` exists wins.
fn launch_program(app: &vdf::Value, install_dir: &Path) -> Option<PathBuf> {
    let launch = app.get("appinfo")?.get("config")?.get("launch")?;
    let mut candidates: Vec<((u8, u8), &str)> = launch
        .entries()
        .iter()
        .filter_map(|(_, entry)| {
            let executable = entry.get_str("executable")?;
            let config = entry.get("config");
            let setting = |key| config.and_then(|c| c.get_str(key)).unwrap_or("");
            let oslist = setting("oslist");
            let for_windows = oslist.is_empty()
                || oslist
                    .split(',')
                    .any(|os| os.trim().eq_ignore_ascii_case("windows"));
            if !for_windows {
                return None;
            }
            let kind = entry.get_str("type").unwrap_or("");
            let kind_rank = u8::from(
                !(kind.is_empty()
                    || kind.eq_ignore_ascii_case("default")
                    || kind.eq_ignore_ascii_case("none")),
            );
            let arch_rank = match setting("osarch") {
                "64" => 0,
                "" => 1,
                _ => 2,
            };
            Some(((kind_rank, arch_rank), executable))
        })
        .collect();
    // A stable sort keeps Steam's order among equals.
    candidates.sort_by_key(|(rank, _)| *rank);
    candidates.into_iter().find_map(|(_, executable)| {
        let relative = executable.trim().replace('/', "\\");
        let relative = relative.trim_start_matches(".\\").trim_start_matches('\\');
        let path = install_dir.join(relative);
        let is_exe = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
        (is_exe && path.is_file()).then_some(path)
    })
}

/// The folders whose files list Steam's games, for `watch`: Steam's own `steamapps`
/// (`libraryfolders.vdf`) and each library's (`appmanifest_*.acf`).
pub(crate) fn watched_folders() -> Vec<PathBuf> {
    let Some(steam) = install_dir() else {
        return Vec::new();
    };
    library_folders(&steam)
        .unwrap_or_else(|_| vec![steam.clone()])
        .into_iter()
        .map(|folder| folder.join("steamapps"))
        .collect()
}

fn library_folders(steam: &Path) -> Result<Vec<PathBuf>> {
    let file = steam.join("steamapps").join("libraryfolders.vdf");
    let mut folders = vec![steam.to_path_buf()];

    let Ok(text) = fs::read_to_string(&file) else {
        return Ok(folders);
    };
    let root = vdf::parse(&text).map_err(|source| Error::Vdf {
        path: file.clone(),
        source,
    })?;
    if let Some(list) = root.get("libraryfolders") {
        for (_, folder) in list.entries() {
            if let Some(path) = folder.get_str("path") {
                let path = PathBuf::from(path);
                if !folders.iter().any(|f| paths_equal(f, &path)) {
                    folders.push(path);
                }
            }
        }
    }
    Ok(folders)
}

fn read_manifest(manifest: &Path, steamapps: &Path) -> Option<Game> {
    let text = fs::read_to_string(manifest).ok()?;
    let root = vdf::parse(&text).ok()?;
    let state = root.get("AppState")?;
    let app_id = state.get_str("appid")?;
    let name = state.get_str("name")?;
    // Redistributables Steam installs alongside games are hidden by `config/games.json`.

    let install_dir = state
        .get_str("installdir")
        .map(|dir| on_disk_case(&steamapps.join("common").join(dir)));

    Some(Game {
        id: format!("steam:{app_id}"),
        name: name.to_owned(),
        store: Store::Steam,
        install_dir,
        launch: Launch::Uri(format!("steam://rungameid/{app_id}")),
        alt_launches: Vec::new(),
        icon: icon(app_id),
        program: None,
        arch: None,
        edits: None,
        pinned: None,
        hidden: false,
        installed: None,
    })
}

/// The icon Steam uses for the game's shortcuts, from its `Steam App <id>` uninstall entry.
fn icon(app_id: &str) -> Option<IconRef> {
    UNINSTALL_KEYS.iter().find_map(|base| {
        let key = windows_registry::LOCAL_MACHINE
            .open(format!(r"{base}\Steam App {app_id}"))
            .ok()?;
        IconRef::parse(&key.get_string("DisplayIcon").ok()?)
    })
}

/// Steam's Play link with launch options: `steam://rungameid/<appid>` becomes
/// `steam://run/<appid>//<percent-encoded options>/`, which starts the app with those options.
/// Empty options keep the plain link. `None` for links that are not a Steam game's.
pub(crate) fn run_uri_with_args(uri: &str, args: &str) -> Option<String> {
    let app_id = uri.strip_prefix("steam://rungameid/")?;
    if app_id.is_empty() || !app_id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let args = args.trim();
    if args.is_empty() {
        return Some(uri.to_owned());
    }
    Some(format!("steam://run/{app_id}//{}/", percent_encode(args)))
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .trim_end_matches('\\')
        .eq_ignore_ascii_case(b.to_string_lossy().trim_end_matches('\\'))
}

// ---------------------------------------------------------------------------------------------
// Play history (`play.rs`)
// ---------------------------------------------------------------------------------------------

/// Steam's own record of a game's play: when it was last played (seconds since 1970) and for how
/// many minutes in all, every session Steam saw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SteamPlay {
    pub last_played: u64,
    pub minutes: u64,
}

/// The largest `localconfig.vdf` read (it holds every app the account ever touched: a few MB).
const LOCAL_CONFIG_LIMIT_MB: u64 = 64;

/// Steam's play history for the account last signed in on this PC, from its
/// `userdata\<account>\config\localconfig.vdf` (`UserLocalConfigStore > Software > Valve > Steam >
/// apps > <appid>`: `LastPlayed` in seconds since 1970, `Playtime` in minutes), with the file it
/// came from. `None` without Steam or an account. The account: `config\loginusers.vdf`'s user
/// marked `MostRecent`, whose SteamID64's low 32 bits name its `userdata` folder; else the account
/// whose `localconfig.vdf` changed last. Steam writes the file now and then, not after every
/// session. Blocking.
pub fn play_times() -> Result<Option<(PathBuf, std::collections::BTreeMap<u32, SteamPlay>)>> {
    let Some(steam) = install_dir() else {
        return Ok(None);
    };
    let Some(account) = current_account(&steam) else {
        return Ok(None);
    };
    let file = account.join("config").join("localconfig.vdf");
    let Ok(metadata) = fs::metadata(&file) else {
        return Ok(None);
    };
    if metadata.len() > LOCAL_CONFIG_LIMIT_MB << 20 {
        return Err(Error::FileTooLarge {
            path: file,
            limit_mb: LOCAL_CONFIG_LIMIT_MB,
        });
    }
    let bytes = fs::read(&file).map_err(Error::io(&file))?;
    // Read lossily: an app's name can hold any bytes.
    let apps = parse_play_times(&String::from_utf8_lossy(&bytes)).map_err(|source| Error::Vdf {
        path: file.clone(),
        source,
    })?;
    Ok(Some((file, apps)))
}

/// The `userdata` folder of the account last signed in.
fn current_account(steam: &Path) -> Option<PathBuf> {
    let userdata = steam.join("userdata");
    if let Ok(text) = fs::read_to_string(steam.join("config").join("loginusers.vdf"))
        && let Some(id64) = parse_login_users(&text)
    {
        let folder = userdata.join((id64 & 0xFFFF_FFFF).to_string());
        if folder.is_dir() {
            return Some(folder);
        }
    }
    fs::read_dir(&userdata)
        .ok()?
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit())
        })
        .filter_map(|entry| {
            let config = entry.path().join("config").join("localconfig.vdf");
            let changed = fs::metadata(config).and_then(|m| m.modified()).ok()?;
            Some((changed, entry.path()))
        })
        .max_by_key(|(changed, _)| *changed)
        .map(|(_, folder)| folder)
}

/// The SteamID64 of `loginusers.vdf`'s user marked `MostRecent`.
fn parse_login_users(text: &str) -> Option<u64> {
    let root = vdf::parse(text).ok()?;
    root.get("users")?
        .entries()
        .iter()
        .find(|(_, user)| user.get_str("MostRecent") == Some("1"))
        .and_then(|(id, _)| id.parse().ok())
}

/// Each app's play from `localconfig.vdf`'s text; apps never played are left out.
fn parse_play_times(
    text: &str,
) -> std::result::Result<std::collections::BTreeMap<u32, SteamPlay>, vdf::VdfError> {
    let root = vdf::parse(text)?;
    let apps = ["UserLocalConfigStore", "Software", "Valve", "Steam", "apps"]
        .iter()
        .try_fold(&root, |node, key| node.get(key));
    let mut played = std::collections::BTreeMap::new();
    for (key, app) in apps.map_or(&[][..], vdf::Value::entries) {
        let Ok(id) = key.parse::<u32>() else {
            continue;
        };
        let number = |name: &str| {
            app.get_str(name)
                .and_then(|value| value.trim().parse::<u64>().ok())
                .unwrap_or(0)
        };
        let play = SteamPlay {
            last_played: number("LastPlayed"),
            minutes: number("Playtime"),
        };
        if play.last_played > 0 || play.minutes > 0 {
            played.insert(id, play);
        }
    }
    Ok(played)
}

// ---------------------------------------------------------------------------------------------
// Cover art (`covers.rs`)
// ---------------------------------------------------------------------------------------------

/// The library cover's file names in Steam's cache, sharpest first: 600 × 900 (`_2x`), then the
/// 300 × 450 one, which older apps call `library_600x900` all the same.
const COVER_FILES: [&str; 4] = [
    "library_600x900_2x.jpg",
    "library_capsule_2x.jpg",
    "library_600x900.jpg",
    "library_capsule.jpg",
];
/// The game page's background in Steam's cache (`library_hero`, 1920 × 620; 3840 × 1240 in `_2x`),
/// sharpest first, and the logo drawn over it.
const BACKGROUND_FILES: [&str; 2] = ["library_hero_2x.jpg", "library_hero.jpg"];
const LOGO_FILES: [&str; 2] = ["logo_2x.png", "logo.png"];
/// Where Steam's store serves an app's art from; `asset_url_format` goes after it.
const ASSET_ROOT: &str = "https://shared.fastly.steamstatic.com/store_item_assets/";

/// The portrait cover Steam's client keeps for an app, if it has one: in
/// `<steam>\appcache\librarycache\<appid>`, or in a folder named after the file's hash in it.
pub(crate) fn cached_cover(steam: &Path, app_id: u32) -> Option<PathBuf> {
    library_cache_file(steam, app_id, &COVER_FILES)
}

/// The game page's background and logo Steam's client keeps for an app, where it keeps its cover.
pub(crate) fn cached_page_art(steam: &Path, app_id: u32) -> (Option<PathBuf>, Option<PathBuf>) {
    (
        library_cache_file(steam, app_id, &BACKGROUND_FILES),
        library_cache_file(steam, app_id, &LOGO_FILES),
    )
}

/// The first of `names` in the app's folder of Steam's library cache, or in a folder in it.
fn library_cache_file(steam: &Path, app_id: u32, names: &[&str]) -> Option<PathBuf> {
    let dir = steam
        .join("appcache")
        .join("librarycache")
        .join(app_id.to_string());
    let mut folders = vec![dir.clone()];
    folders.extend(
        fs::read_dir(&dir)
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir()),
    );
    names.iter().find_map(|name| {
        folders
            .iter()
            .map(|folder| folder.join(name))
            .find(|file| file.is_file())
    })
}

/// The address of an app's 600 × 900 library cover (else its 300 × 450 one), asked of the store's
/// `IStoreBrowseService/GetItems`; `None` when the store lists none. Blocking.
pub(crate) fn cover_url(app_id: u32) -> Result<Option<String>> {
    Ok(parse_cover_url(&store_assets(app_id)?))
}

/// The addresses of an app's page art, sharpest first: its `library_hero` from the store's
/// `IStoreBrowseService/GetItems`, and its logo, which the store serves beside it (`logo_2x.png`,
/// `logo.png`) though `GetItems` doesn't list it. Blocking.
pub(crate) fn page_art_urls(app_id: u32) -> Result<ArtUrls> {
    Ok(parse_page_art_urls(&store_assets(app_id)?))
}

/// What the store's `IStoreBrowseService/GetItems` says of an app, with its art. Blocking.
fn store_assets(app_id: u32) -> Result<serde_json::Value> {
    let input = format!(
        r#"{{"ids":[{{"appid":{app_id}}}],"context":{{"language":"english","country_code":"US"}},"data_request":{{"include_assets":true}}}}"#
    );
    let url = format!(
        "https://api.steampowered.com/IStoreBrowseService/GetItems/v1?input_json={}",
        percent_encode(&input)
    );
    let answer = crate::http::get(&url)?;
    serde_json::from_slice(&answer).map_err(|source| Error::WebJson {
        url: url.clone(),
        source,
    })
}

/// `response.store_items[0].assets`: `asset_url_format` is the address with `${FILENAME}` where
/// the file's name goes ("steam/apps/220/${FILENAME}?t=1745368545").
fn parse_cover_url(answer: &serde_json::Value) -> Option<String> {
    let assets = &answer["response"]["store_items"][0]["assets"];
    ["library_capsule_2x", "library_capsule"]
        .iter()
        .find_map(|key| assets[*key].as_str().filter(|file| !file.is_empty()))
        .and_then(|file| asset_url(assets, file))
}

/// The hero's files as `GetItems` lists them, and the logo's beside them.
fn parse_page_art_urls(answer: &serde_json::Value) -> ArtUrls {
    let assets = &answer["response"]["store_items"][0]["assets"];
    let background = ["library_hero_2x", "library_hero"]
        .iter()
        .filter_map(|key| assets[*key].as_str().filter(|file| !file.is_empty()))
        .filter_map(|file| asset_url(assets, file))
        .collect();
    let logo = LOGO_FILES
        .iter()
        .filter_map(|file| asset_url(assets, file))
        .collect();
    ArtUrls { background, logo }
}

/// `file` at the address `asset_url_format` makes.
fn asset_url(assets: &serde_json::Value, file: &str) -> Option<String> {
    let format = assets["asset_url_format"].as_str()?;
    format
        .contains("${FILENAME}")
        .then(|| format!("{ASSET_ROOT}{}", format.replace("${FILENAME}", file)))
}

/// The app the Steam store lists under exactly this name (case, accents, ™ ® © and punctuation
/// aside), for the cover of a game of another store. Blocking.
pub(crate) fn find_app(name: &str) -> Result<Option<u32>> {
    let term = search_name(name);
    if letters(&term).len() < 2 {
        return Ok(None);
    }
    let url = format!(
        "https://store.steampowered.com/api/storesearch/?term={}&l=english&cc=US",
        percent_encode(&term)
    );
    let answer = crate::http::get(&url)?;
    let answer = serde_json::from_slice(&answer).map_err(|source| Error::WebJson {
        url: url.clone(),
        source,
    })?;
    Ok(parse_search(&answer, name))
}

/// The first app in a store search's `items` whose name has the same letters as `name`. The search
/// is loose ("Alan Wake 2" finds a Beat Saber song), so nothing else is taken.
fn parse_search(answer: &serde_json::Value, name: &str) -> Option<u32> {
    let wanted = letters(name);
    answer["items"].as_array()?.iter().find_map(|item| {
        let same = item["type"].as_str() == Some("app")
            && item["name"].as_str().is_some_and(|n| letters(n) == wanted);
        same.then(|| item["id"].as_u64())
            .flatten()
            .and_then(|id| u32::try_from(id).ok())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Binary KeyValues `appinfo { config { launch { 0 { executable <exe> } } } }` with inline
    /// keys (`table` = None) or string-table keys.
    fn app_kv(exe: &str, table: Option<&[&str]>) -> Vec<u8> {
        let key = |data: &mut Vec<u8>, name: &str| match table {
            Some(table) => {
                let index = table.iter().position(|k| *k == name).unwrap() as u32;
                data.extend(index.to_le_bytes());
            }
            None => {
                data.extend(name.as_bytes());
                data.push(0);
            }
        };
        let mut data = Vec::new();
        for name in ["appinfo", "config", "launch", "0"] {
            data.push(0x00);
            key(&mut data, name);
        }
        data.push(0x01);
        key(&mut data, "executable");
        data.extend(exe.as_bytes());
        data.push(0);
        data.extend([0x08; 5]);
        data
    }

    /// An `appinfo.vdf` with the given apps; version 29 when `table` is given.
    fn app_info_file(apps: &[(u32, Vec<u8>)], table: Option<&[&str]>) -> Vec<u8> {
        let mut data = Vec::new();
        data.extend(
            if table.is_some() {
                APPINFO_V29
            } else {
                APPINFO_V28
            }
            .to_le_bytes(),
        );
        data.extend(1u32.to_le_bytes());
        if table.is_some() {
            data.extend(0u64.to_le_bytes()); // string table offset, set below
        }
        for (id, kv) in apps {
            data.extend(id.to_le_bytes());
            data.extend(((APPINFO_ENTRY_HEADER + kv.len()) as u32).to_le_bytes());
            data.extend([0xAB; APPINFO_ENTRY_HEADER]);
            data.extend(kv);
        }
        data.extend(0u32.to_le_bytes());
        if let Some(table) = table {
            let offset = data.len() as u64;
            data[8..16].copy_from_slice(&offset.to_le_bytes());
            data.extend((table.len() as u32).to_le_bytes());
            for key in table {
                data.extend(key.as_bytes());
                data.push(0);
            }
        }
        data
    }

    fn executable(apps: &HashMap<u32, vdf::Value>, id: u32) -> Option<&str> {
        apps.get(&id)?
            .get("appinfo")?
            .get("config")?
            .get("launch")?
            .get("0")?
            .get_str("executable")
    }

    #[test]
    fn reads_wanted_apps_from_both_versions() {
        let wanted = HashSet::from([620980, 220]);
        let table = ["appinfo", "config", "launch", "0", "executable"];
        for table in [None, Some(table.as_slice())] {
            let file = app_info_file(
                &[
                    (620980, app_kv("Beat Saber.exe", table)),
                    // Not installed: skipped without parsing, even though it is not valid.
                    (12345, vec![0x42; 10]),
                    (220, app_kv("hl2.exe", table)),
                ],
                table,
            );
            let apps = parse_app_info(&file, &wanted).unwrap();
            assert_eq!(apps.len(), 2);
            assert_eq!(executable(&apps, 620980), Some("Beat Saber.exe"));
            assert_eq!(executable(&apps, 220), Some("hl2.exe"));
        }
        assert!(parse_app_info(&[0x27, 0x44, 0x56, 0x07, 1, 0, 0, 0], &wanted).is_none());
        assert!(parse_app_info(&[], &wanted).is_none());
    }

    #[test]
    fn launch_options_go_through_steams_run_link() {
        let run = |args: &str| run_uri_with_args("steam://rungameid/220", args);
        assert_eq!(
            run(" -novid -console ").as_deref(),
            Some("steam://run/220//-novid%20-console/")
        );
        assert_eq!(
            run(r#"+map "c1a0" /x"#).as_deref(),
            Some("steam://run/220//%2Bmap%20%22c1a0%22%20%2Fx/")
        );
        assert_eq!(run("  ").as_deref(), Some("steam://rungameid/220"));
        assert_eq!(
            run_uri_with_args("com.epicgames.launcher://apps/x", "-x"),
            None
        );
        assert_eq!(run_uri_with_args("steam://rungameid/", "-x"), None);
        assert_eq!(run_uri_with_args("steam://rungameid/22a", "-x"), None);
    }

    #[test]
    fn chooses_the_launch_entry_steam_uses() {
        let dir = std::env::temp_dir().join(format!("GM-Steam-Launch-{}", std::process::id()));
        fs::create_dir_all(dir.join("bin64")).unwrap();
        for file in ["Game.exe", r"bin64\Game64.exe", "Editor.exe"] {
            fs::write(dir.join(file), b"MZ").unwrap();
        }
        let app = |launch: &str| {
            vdf::parse(&format!(
                r#""appinfo" {{ "config" {{ "launch" {{ {launch} }} }} }}"#
            ))
            .unwrap()
        };
        let entries = r#"
            "0" { "executable" "Editor.exe" "type" "editor" }
            "1" { "executable" "Game.exe" "type" "default" "config" { "oslist" "windows" "osarch" "32" } }
            "2" { "executable" "bin64/Game64.exe" "type" "default" "config" { "oslist" "windows" "osarch" "64" } }
            "3" { "executable" "game.sh" "config" { "oslist" "linux" } }
        "#;
        assert_eq!(
            launch_program(&app(entries), &dir),
            Some(dir.join(r"bin64\Game64.exe"))
        );

        // A missing 64-bit program falls back to the next entry; non-Windows entries never win.
        let missing = entries.replace("bin64/Game64.exe", "bin64/Gone.exe");
        assert_eq!(
            launch_program(&app(&missing), &dir),
            Some(dir.join("Game.exe"))
        );
        let linux_only = r#""0" { "executable" "Game.exe" "config" { "oslist" "linux,macos" } }"#;
        assert_eq!(launch_program(&app(linux_only), &dir), None);
        // Only an editor: still better than nothing. A leading `./` is ignored.
        let editor = r#""0" { "executable" "./Editor.exe" "type" "editor" }"#;
        assert_eq!(
            launch_program(&app(editor), &dir),
            Some(dir.join("Editor.exe"))
        );

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn finds_the_clients_cover_in_its_folder_or_a_hash_folder() {
        let steam =
            std::env::temp_dir().join(format!("gm-core-steam-covers-{}", std::process::id()));
        let _ = fs::remove_dir_all(&steam);
        let cache = steam.join("appcache").join("librarycache");
        let put = |file: &str| {
            let file = cache.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, b"jpg").unwrap();
            file
        };
        // As Steam lays them out: in the app's folder, or in a folder named after a hash.
        let plain = put(r"546560\library_600x900.jpg");
        put(r"546560\library_hero.jpg");
        let hashed = put(r"220\ac2f074d\library_600x900.jpg");
        put(r"220\5925343a\library_hero.jpg");
        let capsule = put(r"1659040\893b14fe\library_capsule.jpg");
        put(r"1659040\logo.png");
        assert_eq!(cached_cover(&steam, 546_560), Some(plain));
        assert_eq!(cached_cover(&steam, 220), Some(hashed));
        assert_eq!(cached_cover(&steam, 1_659_040), Some(capsule));
        // The sharper one wins when Steam keeps both.
        let sharp = put(r"220\ffff0000\library_600x900_2x.jpg");
        assert_eq!(cached_cover(&steam, 220), Some(sharp));
        // No portrait cover, or no folder at all.
        put(r"7\header.jpg");
        assert_eq!(cached_cover(&steam, 7), None);
        assert_eq!(cached_cover(&steam, 8), None);
        // The page's background and logo, wherever the cover is, the sharper first.
        assert_eq!(
            cached_page_art(&steam, 546_560),
            (Some(cache.join(r"546560\library_hero.jpg")), None)
        );
        assert_eq!(
            cached_page_art(&steam, 220),
            (Some(cache.join(r"220\5925343a\library_hero.jpg")), None)
        );
        let logo_2x = put(r"1659040\logo_2x.png");
        assert_eq!(cached_page_art(&steam, 1_659_040), (None, Some(logo_2x)));
        assert_eq!(cached_page_art(&steam, 8), (None, None));
        fs::remove_dir_all(&steam).unwrap();
    }

    #[test]
    fn reads_the_stores_page_art_addresses() {
        // Trimmed from a real GetItems answer (Half-Life 2).
        let answer: serde_json::Value = serde_json::from_str(
            r#"{"response":{"store_items":[{"appid":220,"assets":{
                "asset_url_format":"steam/apps/220/${FILENAME}?t=1745368545",
                "library_capsule":"ac2f074d/library_600x900.jpg",
                "library_hero":"5925343a/library_hero.jpg",
                "library_hero_2x":"5925343a/library_hero_2x.jpg"}}]}}"#,
        )
        .unwrap();
        let root = "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/220/";
        let urls = parse_page_art_urls(&answer);
        assert_eq!(
            urls.background,
            [
                format!("{root}5925343a/library_hero_2x.jpg?t=1745368545"),
                format!("{root}5925343a/library_hero.jpg?t=1745368545")
            ]
        );
        assert_eq!(
            urls.logo,
            [
                format!("{root}logo_2x.png?t=1745368545"),
                format!("{root}logo.png?t=1745368545")
            ]
        );
        // No hero listed: only the logo is tried; nothing at all without the address format.
        let no_hero: serde_json::Value = serde_json::from_str(
            r#"{"response":{"store_items":[{"assets":{"asset_url_format":"steam/apps/7/${FILENAME}"}}]}}"#,
        )
        .unwrap();
        let urls = parse_page_art_urls(&no_hero);
        assert!(urls.background.is_empty() && urls.logo.len() == 2);
        let none = parse_page_art_urls(&serde_json::json!({"response":{}}));
        assert!(none.background.is_empty() && none.logo.is_empty());
    }

    #[test]
    fn reads_the_stores_cover_address() {
        // Trimmed from a real GetItems answer.
        let answer: serde_json::Value = serde_json::from_str(
            r#"{"response":{"store_items":[{"appid":1659040,"assets":{
                "asset_url_format":"steam/apps/1659040/${FILENAME}?t=1794221782",
                "header":"c62446d5/header.jpg",
                "library_capsule":"893b14fe/library_capsule.jpg",
                "library_capsule_2x":"893b14fe/library_capsule_2x.jpg"}}]}}"#,
        )
        .unwrap();
        assert_eq!(
            parse_cover_url(&answer).as_deref(),
            Some(
                "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/1659040/893b14fe/library_capsule_2x.jpg?t=1794221782"
            )
        );
        // Only the small one, then none: a tool or an app taken off the store.
        let small: serde_json::Value = serde_json::from_str(
            r#"{"response":{"store_items":[{"assets":{
                "asset_url_format":"steam/apps/7/${FILENAME}","library_capsule":"library_600x900.jpg"}}]}}"#,
        )
        .unwrap();
        assert_eq!(
            parse_cover_url(&small).as_deref(),
            Some(
                "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/7/library_600x900.jpg"
            )
        );
        for none in [
            r#"{"response":{"store_items":[{"assets":{"asset_url_format":"steam/apps/7/${FILENAME}"}}]}}"#,
            r#"{"response":{"store_items":[{"appid":7,"success":8}]}}"#,
            r#"{"response":{}}"#,
        ] {
            assert_eq!(parse_cover_url(&serde_json::from_str(none).unwrap()), None);
        }
    }

    #[test]
    fn a_store_search_counts_only_for_the_same_name() {
        // Trimmed from real storesearch answers.
        let dead_space: serde_json::Value = serde_json::from_str(
            r#"{"total":10,"items":[
                {"type":"app","name":"Dead Space™ 3","id":1238060},
                {"type":"app","name":"Dead Space","id":1693980},
                {"type":"app","name":"Dead Space (2008)","id":17470}]}"#,
        )
        .unwrap();
        assert_eq!(parse_search(&dead_space, "Dead Space™"), Some(1_693_980));
        assert_eq!(parse_search(&dead_space, "dead space 3"), Some(1_238_060));
        let loose: serde_json::Value = serde_json::from_str(
            r#"{"total":1,"items":[{"type":"app","id":3274290,
                "name":"Beat Saber - Monstercat Mixtape 2 - Alan Walker - \"Wake Up\""}]}"#,
        )
        .unwrap();
        assert_eq!(parse_search(&loose, "Alan Wake 2"), None);
        // Not an app, or nothing found.
        let bundle: serde_json::Value =
            serde_json::from_str(r#"{"items":[{"type":"sub","name":"Prey","id":5}]}"#).unwrap();
        assert_eq!(parse_search(&bundle, "Prey"), None);
        let nothing: serde_json::Value = serde_json::from_str(r#"{"total":0,"items":[]}"#).unwrap();
        assert_eq!(parse_search(&nothing, "UltraPlus Manager"), None);
    }

    #[test]
    fn play_times_come_from_localconfig() {
        // Steam writes "Software" or "software", "apps" or "Apps": the keys' case is ignored.
        let text = r#"
            "UserLocalConfigStore"
            {
                "software"
                {
                    "Valve" { "Steam" { "Apps" {
                        "220" { "LastPlayed" "1795000000" "Playtime" "754" "cloud" { "last_sync" "1" } }
                        "570" { "Playtime" "12" }
                        "730" { "LaunchOptions" "-novid" }
                        "not a number" { "Playtime" "5" }
                    } } }
                }
            }"#;
        let played = parse_play_times(text).unwrap();
        assert_eq!(
            played.get(&220),
            Some(&SteamPlay {
                last_played: 1_795_000_000,
                minutes: 754
            })
        );
        assert_eq!(played.get(&570).map(|play| play.minutes), Some(12));
        assert!(!played.contains_key(&730), "never played");
        assert_eq!(played.len(), 2);
        assert!(
            parse_play_times(r#""UserLocalConfigStore" { }"#)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn the_most_recent_user_is_picked() {
        let text = r#"
            "users"
            {
                "76561197960265729" { "AccountName" "first" "MostRecent" "0" }
                "76561198000000000" { "AccountName" "second" "MostRecent" "1" }
            }"#;
        let id = parse_login_users(text).unwrap();
        assert_eq!(id, 76_561_198_000_000_000);
        // Its userdata folder is the account id: SteamID64 less 76561197960265728.
        assert_eq!(id & 0xFFFF_FFFF, id - 76_561_197_960_265_728);
        assert_eq!(
            parse_login_users(r#""users" { "1" { "MostRecent" "0" } }"#),
            None
        );
    }
}
