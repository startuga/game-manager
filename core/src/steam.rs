//! Finds games installed through Steam.
//!
//! Games come from each library's `appmanifest_<appid>.acf`. Play goes through Steam
//! (`steam://rungameid/<appid>`), so the game's own program is read from Steam's binary app info
//! cache — either the sharded V2A (v42) files in `appcache\appinfo\appinfo_<xx>.vdf` or a legacy
//! monolithic `appcache\appinfo.vdf` (V28/V29): the launch entry Steam would use on 64-bit Windows.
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

/// The store's own programs, never a game's: play tracking doesn't count them (`play`).
pub(crate) const CLIENT_PROGRAMS: &[&str] = &["steam.exe", "steamwebhelper.exe"];

/// `appinfo` cache versions (low byte in hex: 0x28 = v40, 0x29 = v41, 0x2A = v42):
/// - V28: monolithic `appcache\appinfo.vdf` with inline null-terminated keys.
/// - V29: monolithic `appcache\appinfo.vdf` with a trailing string table.
/// - V2A: 256 shards in `appcache\appinfo\appinfo_<xx>.vdf` (`00`..`ff`), addressed by the low
///   byte of the MurmurHash3 finalizer (`fmix32`) of the app id.
const APPINFO_V28: u32 = 0x0756_4428;
const APPINFO_V29: u32 = 0x0756_4429;
const APPINFO_V2A: u32 = 0x0756_442A;
/// Bytes between an app's size and its KeyValues in monolithic V28/V29: info state, last update,
/// PICS token, SHA-1 of the text form, change number and SHA-1 of the binary form.
const APPINFO_ENTRY_HEADER: usize = 60;
/// V2A shard header: magic, universe, shard index, shard count, app count, index size, string
/// count, string table size, data size (9 × u32) plus 8 trailing header bytes.
const SHARD_HEADER: usize = 44;
/// Fixed prefix of each variable-length V2A index entry: app id, data offset, data size, and
/// trailing metadata byte count (`meta_size`).
const SHARD_INDEX_FIXED: usize = 16;
/// Leading SHA-1 hash of the binary KeyValues inside each V2A app data slice.
const SHARD_BINARY_HASH: usize = 20;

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
    let mut beta_keys = HashMap::new();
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
                && let Some((game, beta_key)) = read_manifest(&entry.path(), &steamapps)
            {
                if let (Some(id), Some(beta)) = (app_id(&game), beta_key) {
                    beta_keys.insert(id, beta);
                }
                games.push(game);
            }
        }
    }
    add_programs(&steam, &mut games, &beta_keys);
    Ok(games)
}

/// Sets each game's program from the app info cache. Without a readable cache the games simply
/// have no program.
fn add_programs(steam: &Path, games: &mut [Game], beta_keys: &HashMap<u32, String>) {
    let wanted: HashSet<u32> = games.iter().filter_map(app_id).collect();
    let apps = load_app_info(steam, &wanted);
    for game in games.iter_mut() {
        let Some(id) = app_id(game) else {
            continue;
        };
        let Some(app) = apps.get(&id) else {
            continue;
        };
        if let Some(dir) = &game.install_dir {
            game.program = launch_program(app, dir, beta_keys.get(&id).map(String::as_str));
        }
    }
}

/// Loads `wanted` apps from Steam's sharded V2A cache (`appcache\appinfo\appinfo_<xx>.vdf`),
/// falling back to a legacy monolithic `appcache\appinfo.vdf` (V28/V29) for any apps not found.
fn load_app_info(steam: &Path, wanted: &HashSet<u32>) -> HashMap<u32, vdf::Value> {
    if wanted.is_empty() {
        return HashMap::new();
    }
    let mut apps = HashMap::new();
    let appcache = steam.join("appcache");
    let shards_dir = appcache.join("appinfo");
    if shards_dir.is_dir() {
        let mut by_shard: HashMap<u8, HashSet<u32>> = HashMap::new();
        for &id in wanted {
            by_shard.entry(shard_index(id)).or_default().insert(id);
        }
        for (shard, ids) in by_shard {
            let file = shards_dir.join(format!("appinfo_{shard:02x}.vdf"));
            if let Ok(data) = fs::read(file)
                && let Some(parsed) = parse_app_info_shard(&data, &ids)
            {
                apps.extend(parsed);
            }
        }
    }
    let remaining: HashSet<u32> = wanted
        .iter()
        .copied()
        .filter(|id| !apps.contains_key(id))
        .collect();
    if !remaining.is_empty()
        && let Ok(data) = fs::read(appcache.join("appinfo.vdf"))
        && let Some(legacy) = parse_app_info(&data, &remaining)
    {
        apps.extend(legacy);
    }
    apps
}

/// Which shard of `appcache\appinfo\appinfo_<xx>.vdf` holds `app_id`: the low byte of the 32-bit
/// MurmurHash3 finalizer (`fmix32`).
fn shard_index(app_id: u32) -> u8 {
    let mut h = app_id;
    h ^= h >> 16;
    h = h.wrapping_mul(0x85EB_CA6B);
    h ^= h >> 13;
    h = h.wrapping_mul(0xC2B2_AE35);
    h ^= h >> 16;
    (h & 0xFF) as u8
}

fn app_id(game: &Game) -> Option<u32> {
    game.id.strip_prefix("steam:")?.parse().ok()
}

/// The app info of the `wanted` apps in a V2A shard (`appinfo_<xx>.vdf`); `None` for an unknown
/// version or malformed section bounds. Other apps in the shard are skipped without parsing.
fn parse_app_info_shard(data: &[u8], wanted: &HashSet<u32>) -> Option<HashMap<u32, vdf::Value>> {
    let u32_at = |pos: usize| crate::bytes::u32_at(data, pos);
    if data.len() < SHARD_HEADER || u32_at(0)? != APPINFO_V2A {
        return None;
    }
    let app_count = u32_at(16)? as usize;
    let index_size = u32_at(20)? as usize;
    let string_count = u32_at(24)? as usize;
    let string_table_size = u32_at(28)? as usize;
    let data_size = u32_at(32)? as usize;

    if app_count > index_size / SHARD_INDEX_FIXED {
        return None;
    }
    let str_start = SHARD_HEADER.checked_add(index_size)?;
    let data_start = str_start.checked_add(string_table_size)?;
    let data_end = data_start.checked_add(data_size)?;
    if data_end > data.len() {
        return None;
    }

    let mut matches = Vec::new();
    let mut pos = SHARD_HEADER;
    for _ in 0..app_count {
        let meta_start = pos.checked_add(SHARD_INDEX_FIXED)?;
        if meta_start > str_start {
            return None;
        }
        let id = u32_at(pos)?;
        let offset = u32_at(pos + 4)? as usize;
        let size = u32_at(pos + 8)? as usize;
        let meta_size = u32_at(pos + 12)? as usize;
        pos = meta_start.checked_add(meta_size)?;
        if pos > str_start {
            return None;
        }
        if wanted.contains(&id) {
            matches.push((id, offset, size));
        }
    }
    if matches.is_empty() {
        return Some(HashMap::new());
    }

    let table = borrowed_strings(data.get(str_start..data_start)?, string_count)?;
    let keys = BinaryKeys::Table(&table);
    let mut apps = HashMap::with_capacity(matches.len());
    for (id, offset, size) in matches {
        let Some(entry_start) = data_start.checked_add(offset) else {
            continue;
        };
        let Some(entry_end) = entry_start.checked_add(size) else {
            continue;
        };
        if entry_end > data_end || size < SHARD_BINARY_HASH {
            continue;
        }
        if let Some(kv) = data.get(entry_start + SHARD_BINARY_HASH..entry_end)
            && let Ok(app) = vdf::parse_binary(kv, keys)
        {
            apps.insert(id, app);
        }
    }
    Some(apps)
}

/// The app info of the `wanted` apps in a monolithic `appinfo.vdf` (V28/V29); `None` for an
/// unknown file version. Other apps are skipped without being parsed.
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
        let Some(start) = pos.checked_add(8) else {
            break;
        };
        let Some(end) = start.checked_add(size as usize) else {
            break;
        };
        if wanted.contains(&id)
            && let Some(kv_start) = start.checked_add(APPINFO_ENTRY_HEADER)
            && let Some(kv) = data.get(kv_start..end)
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
    borrowed_strings(&data[4..], count)
}

/// `count` null-terminated strings borrowed directly from `data`. Rejects counts larger than
/// `data.len()` upfront so a damaged header never triggers a large allocation.
fn borrowed_strings(data: &[u8], count: usize) -> Option<Vec<&[u8]>> {
    if count > data.len() {
        return None;
    }
    let mut table = Vec::with_capacity(count);
    let mut rest = data;
    for _ in 0..count {
        let nul = rest.iter().position(|&b| b == 0)?;
        table.push(&rest[..nul]);
        rest = &rest[nul + 1..];
    }
    Some(table)
}

/// The program Steam starts for an app on 64-bit Windows: among the launch entries for Windows,
/// global realm before regional, the installed beta branch (if any) and public/default entries
/// before other betas, base entries before DLC-gated ones (`ownsdlc`), default play before VR and
/// alternate play options (`vr`, `openxr`, `othervr`, `openvroverlay`, `option*`) before tools
/// (`editor`, `config`, `server`, `safemode`), 64-bit before unmarked before 32-bit, in Steam's
/// order otherwise. The first whose `.exe` exists wins.
fn launch_program(
    app: &vdf::Value,
    install_dir: &Path,
    active_beta: Option<&str>,
) -> Option<PathBuf> {
    let launch = app.get("appinfo")?.get("config")?.get("launch")?;
    let active_beta = active_beta.map(str::trim).filter(|beta| {
        !beta.is_empty()
            && !beta.eq_ignore_ascii_case("default")
            && !beta.eq_ignore_ascii_case("public")
    });
    let list_has = |list: &str, needle: &str| {
        list.split(',')
            .any(|item| item.trim().eq_ignore_ascii_case(needle))
    };
    let mut candidates: Vec<([u8; 5], &str)> = launch
        .entries()
        .iter()
        .filter_map(|(_, entry)| {
            let executable = entry.get_str("executable")?;
            let config = entry.get("config");
            let setting = |key| config.and_then(|c| c.get_str(key)).unwrap_or("");
            let oslist = setting("oslist");
            let for_windows = oslist.is_empty() || list_has(oslist, "windows");
            if !for_windows {
                return None;
            }
            let realm = setting("realm").trim();
            let realm_rank =
                u8::from(!(realm.is_empty() || realm.eq_ignore_ascii_case("steamglobal")));
            let beta = setting("BetaKey").trim();
            let is_public =
                beta.is_empty() || list_has(beta, "default") || list_has(beta, "public");
            let beta_rank = match active_beta {
                Some(active) if !beta.is_empty() && list_has(beta, active) => 0,
                Some(_) if is_public => 1,
                Some(_) => 2,
                None if is_public => 0,
                None => 1,
            };
            let dlc_rank = u8::from(!setting("ownsdlc").trim().is_empty());
            let kind = entry.get_str("type").unwrap_or("").trim();
            let kind_rank = if kind.is_empty()
                || kind.eq_ignore_ascii_case("default")
                || kind.eq_ignore_ascii_case("none")
            {
                0
            } else if kind.eq_ignore_ascii_case("vr")
                || kind.eq_ignore_ascii_case("openxr")
                || kind.eq_ignore_ascii_case("othervr")
                || kind.eq_ignore_ascii_case("openvroverlay")
                || kind
                    .as_bytes()
                    .get(..6)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"option"))
            {
                1
            } else {
                2
            };
            let arch_rank = match setting("osarch").trim() {
                "64" => 0,
                "" => 1,
                _ => 2,
            };
            Some((
                [realm_rank, beta_rank, dlc_rank, kind_rank, arch_rank],
                executable,
            ))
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

fn read_manifest(manifest: &Path, steamapps: &Path) -> Option<(Game, Option<String>)> {
    let text = fs::read_to_string(manifest).ok()?;
    let root = vdf::parse(&text).ok()?;
    let state = root.get("AppState")?;
    let app_id = state.get_str("appid")?;
    let name = state.get_str("name")?;
    // Redistributables Steam installs alongside games are hidden by `config/games.json`.

    let install_dir = state
        .get_str("installdir")
        .map(|dir| on_disk_case(&steamapps.join("common").join(dir)));
    let beta_key = state
        .get("MountedConfig")
        .and_then(|config| config.get_str("BetaKey"))
        .or_else(|| {
            state
                .get("UserConfig")
                .and_then(|config| config.get_str("BetaKey"))
        })
        .map(str::trim)
        .filter(|beta| !beta.is_empty())
        .map(str::to_owned);

    let game = Game {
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
    };
    Some((game, beta_key))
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

    /// A V2A (v42) shard (`appinfo_<xx>.vdf`) with variable-length index entries (`meta_size`).
    fn app_info_shard(shard: u32, apps: &[(u32, usize, Vec<u8>)], table: &[&str]) -> Vec<u8> {
        let mut index = Vec::new();
        let mut payload = Vec::new();
        for (id, meta_size, kv) in apps {
            let offset = payload.len() as u32;
            let entry_size = (SHARD_BINARY_HASH + kv.len()) as u32;
            index.extend(id.to_le_bytes());
            index.extend(offset.to_le_bytes());
            index.extend(entry_size.to_le_bytes());
            index.extend((*meta_size as u32).to_le_bytes());
            index.extend(vec![0xCD; *meta_size]);
            payload.extend([0x5A; SHARD_BINARY_HASH]);
            payload.extend(kv);
        }
        let mut strings = Vec::new();
        for key in table {
            strings.extend(key.as_bytes());
            strings.push(0);
        }
        let mut data = Vec::new();
        data.extend(APPINFO_V2A.to_le_bytes());
        data.extend(1u32.to_le_bytes()); // universe
        data.extend(shard.to_le_bytes());
        data.extend(256u32.to_le_bytes()); // shard count
        data.extend((apps.len() as u32).to_le_bytes());
        data.extend((index.len() as u32).to_le_bytes());
        data.extend((table.len() as u32).to_le_bytes());
        data.extend((strings.len() as u32).to_le_bytes());
        data.extend((payload.len() as u32).to_le_bytes());
        data.extend([0u8; 8]); // trailing header bytes
        debug_assert_eq!(data.len(), SHARD_HEADER);
        data.extend(index);
        data.extend(strings);
        data.extend(payload);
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
    fn shard_index_matches_steams_murmur3_finalizer() {
        for (app_id, expected) in [
            (220, 0xdf),
            (620_980, 0x2e),
            (546_560, 0x69),
            (1_659_040, 0x7e),
            (8_000, 0x30),
            (7_000, 0x77),
            (8_140, 0xab),
        ] {
            assert_eq!(shard_index(app_id), expected, "app_id={app_id}");
        }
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
    fn reads_v2a_shards_with_variable_index_entries_and_falls_back_to_legacy() {
        let table = ["appinfo", "config", "launch", "0", "executable"];
        // Mix standard 64-byte and extended 76-byte index metadata in the same shard, plus an
        // unwanted broken entry that must be skipped without parsing.
        let shard_df = app_info_shard(
            0xdf,
            &[
                (220, 64, app_kv("hl2.exe", Some(&table))),
                (210_894, 76, vec![0xFF; 12]),
                (1_238_080, 76, app_kv("BurnoutPR.exe", Some(&table))),
            ],
            &table,
        );
        let wanted = HashSet::from([220, 1_238_080]);
        let apps = parse_app_info_shard(&shard_df, &wanted).unwrap();
        assert_eq!(apps.len(), 2);
        assert_eq!(executable(&apps, 220), Some("hl2.exe"));
        assert_eq!(executable(&apps, 1_238_080), Some("BurnoutPR.exe"));
        assert!(
            parse_app_info_shard(&shard_df, &HashSet::from([999_999]))
                .unwrap()
                .is_empty()
        );

        // Reject malformed or truncated headers cleanly.
        assert!(parse_app_info_shard(&[], &wanted).is_none());
        assert!(parse_app_info_shard(&shard_df[..SHARD_HEADER - 1], &wanted).is_none());
        let mut wrong_magic = shard_df.clone();
        wrong_magic[..4].copy_from_slice(&APPINFO_V29.to_le_bytes());
        assert!(parse_app_info_shard(&wrong_magic, &wanted).is_none());
        let mut bad_app_count = shard_df.clone();
        bad_app_count[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_app_info_shard(&bad_app_count, &wanted).is_none());
        let mut bad_str_count = shard_df.clone();
        bad_str_count[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_app_info_shard(&bad_str_count, &wanted).is_none());

        // End-to-end `load_app_info`: reads V2A shards and falls back to legacy `appinfo.vdf`
        // for any wanted app missing from the shards.
        let root = std::env::temp_dir().join(format!("GM-Steam-Shards-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let shards_dir = root.join("appcache").join("appinfo");
        fs::create_dir_all(&shards_dir).unwrap();
        fs::write(shards_dir.join("appinfo_df.vdf"), &shard_df).unwrap();
        let legacy = app_info_file(
            &[(620_980, app_kv("Beat Saber.exe", Some(&table)))],
            Some(&table),
        );
        fs::write(root.join("appcache").join("appinfo.vdf"), &legacy).unwrap();

        let loaded = load_app_info(&root, &HashSet::from([220, 620_980]));
        assert_eq!(executable(&loaded, 220), Some("hl2.exe"));
        assert_eq!(executable(&loaded, 620_980), Some("Beat Saber.exe"));
        fs::remove_dir_all(&root).unwrap();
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
        for file in [
            "Game.exe",
            r"bin64\Game64.exe",
            "Editor.exe",
            "VrGame.exe",
            "BetaGame.exe",
            "ChinaGame.exe",
            "DlcTool.exe",
        ] {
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
            launch_program(&app(entries), &dir, None),
            Some(dir.join(r"bin64\Game64.exe"))
        );

        // A missing 64-bit program falls back to the next entry; non-Windows entries never win.
        let missing = entries.replace("bin64/Game64.exe", "bin64/Gone.exe");
        assert_eq!(
            launch_program(&app(&missing), &dir, None),
            Some(dir.join("Game.exe"))
        );
        let linux_only = r#""0" { "executable" "Game.exe" "config" { "oslist" "linux,macos" } }"#;
        assert_eq!(launch_program(&app(linux_only), &dir, None), None);
        // Only an editor: still better than nothing. A leading `./` is ignored.
        let editor = r#""0" { "executable" "./Editor.exe" "type" "editor" }"#;
        assert_eq!(
            launch_program(&app(editor), &dir, None),
            Some(dir.join("Editor.exe"))
        );

        // VR and alternate play entries outrank tools (editor/config), even when the tool is
        // listed first and marked 64-bit.
        let vr_vs_editor = r#"
            "0" { "executable" "Editor.exe" "type" "editor" "config" { "oslist" "windows" "osarch" "64" } }
            "1" { "executable" "VrGame.exe" "type" "vr" "config" { "oslist" "windows" } }
        "#;
        assert_eq!(
            launch_program(&app(vr_vs_editor), &dir, None),
            Some(dir.join("VrGame.exe"))
        );

        // Beta-only entries never beat public/default ones on a standard install, even with
        // osarch=64; opting into that beta branch selects it. Comma-separated BetaKeys work.
        let beta_entries = r#"
            "0" { "executable" "BetaGame.exe" "type" "default" "config" { "oslist" "windows" "osarch" "64" "BetaKey" "development" } }
            "1" { "executable" "Game.exe" "type" "default" "config" { "oslist" "windows" "BetaKey" "default, preview" } }
        "#;
        assert_eq!(
            launch_program(&app(beta_entries), &dir, None),
            Some(dir.join("Game.exe"))
        );
        assert_eq!(
            launch_program(&app(beta_entries), &dir, Some("development")),
            Some(dir.join("BetaGame.exe"))
        );

        // DLC-gated tools and non-global realms lose to regular base entries.
        let dlc_and_realm = r#"
            "0" { "executable" "ChinaGame.exe" "type" "default" "config" { "oslist" "windows" "osarch" "64" "realm" "steamchina" } }
            "1" { "executable" "DlcTool.exe" "type" "default" "config" { "oslist" "windows" "osarch" "64" "ownsdlc" "1295040" } }
            "2" { "executable" "Game.exe" "type" "default" "config" { "oslist" "windows" } }
        "#;
        assert_eq!(
            launch_program(&app(dlc_and_realm), &dir, None),
            Some(dir.join("Game.exe"))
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
