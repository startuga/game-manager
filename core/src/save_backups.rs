//! Save backups: ZIP copies of a game's saves folder (the one `game_data` finds on this PC), in
//! `Documents\Game Manager\Save backups\<game>\`, the newest `KEEP` of each game kept.
//!
//! - **Where**: Documents is Windows' known folder, wherever the user moved it (OneDrive). Each
//!   game gets a folder named after it once (`save-backups.json` in `%APPDATA%\Game Manager`, the
//!   characters Windows refuses left out, a number added when two games would share one), kept
//!   when the game is renamed.
//! - **A backup** is `YYYY-MM-DD HH-MM-SS.zip` on this PC's clock, the saves folder inside it
//!   under its own name, packed by the shipped 7-Zip into a `.part` file and renamed once whole,
//!   so one that stopped halfway never lists. A folder that is empty, over `LIMIT_GB`, contains
//!   NTFS `:` streams, or resolves to a shared system/user root (or ancestor of the backup folder)
//!   isn't packed or replaced; symbolic links and junctions inside a saves folder are skipped and
//!   excluded from 7-Zip, while a saves folder that is itself a link isn't replaced by restore.
//!   Only files named as this module names them are ever pruned.
//! - **After each session** (`back_up_after_session`, on unless turned off for the game): the app
//!   backs up a game's saves when one of its sessions ends, only when a file in them is newer
//!   than the newest backup.
//! - **Restore**: the saves as they are now are backed up first ("before restore", `… before
//!   restore.zip`); the backup is unpacked beside the saves folder (`mods::scratch`, removed
//!   however it ends) and must hold one folder, which takes the saves folder's place through
//!   `<saves>.gm-old`, put back if the swap fails. The links the saves folder had, which no backup
//!   holds, are moved back to their places in it (`put_links_back`), unless the backup has a file
//!   or folder of its own there; one that can't be moved keeps `.gm-old`, links and all. The
//!   backup restored is never pruned by the one made before it. A game's store can bring its
//!   cloud copy back over a restore: the app says so when it asks.
//! - One backup or restore at a time across threads and separate app copies (`WORK` +
//!   `json_file::lock`), as a session's end and a click can meet.

use crate::local_time::{self, LocalTime};
use crate::{Error, Game, Result, game_data, json_file, mods, seven_zip, text};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

/// How many backups of a game are kept.
pub const KEEP: usize = 10;
/// The largest saves folder backed up.
const LIMIT_GB: u64 = 2;
const SETTINGS_FILE: &str = "save-backups.json";
const BEFORE_RESTORE: &str = " before restore";

/// One backup or restore at a time; the settings file is read and written under it too.
static WORK: Mutex<()> = Mutex::new(());

/// A backup of a game's saves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backup {
    pub file: PathBuf,
    /// When it was made, on this PC's clock (from its name).
    pub taken: LocalTime,
    pub size: u64,
    /// Made by a restore, of the saves it replaced.
    pub before_restore: bool,
}

/// A game's backups and their settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backups {
    /// Where they are (it may not exist yet).
    pub folder: PathBuf,
    /// Whether `folder` exists on disk (computed off the UI thread).
    pub folder_exists: bool,
    /// The newest first.
    pub list: Vec<Backup>,
    /// After each session.
    pub auto: bool,
}

/// `save-backups.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Settings {
    #[serde(default)]
    games: BTreeMap<String, GameEntry>,
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct GameEntry {
    /// The game's folder under the backups folder.
    folder: String,
    /// After each session; written only when off.
    #[serde(default = "on", skip_serializing_if = "is_on")]
    auto: bool,
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

fn on() -> bool {
    true
}

fn is_on(value: &bool) -> bool {
    *value
}

/// Where backups and their settings go.
struct Places {
    root: PathBuf,
    settings: PathBuf,
    system: game_data::Places,
    program_files_x86: Option<PathBuf>,
}

impl Places {
    fn of_this_pc() -> Result<Self> {
        let system = game_data::Places::of_this_pc();
        let documents = system.documents.as_ref().ok_or(Error::NoDocumentsFolder)?;
        Ok(Self {
            root: documents.join("Game Manager").join("Save backups"),
            settings: json_file::user_file(SETTINGS_FILE)?,
            system,
            program_files_x86: std::env::var_os("ProgramFiles(x86)").map(PathBuf::from),
        })
    }
}

/// The game's backups, newest first, where they go and whether they are made after each session.
/// Writes nothing. Blocking.
pub fn list(game: &Game) -> Result<Backups> {
    let _work = WORK.lock().unwrap_or_else(PoisonError::into_inner);
    list_in(&Places::of_this_pc()?, game)
}

/// Backs up the game's saves folder now. Blocking (7-Zip).
pub fn back_up(game: &Game, saves: &Path) -> Result<Backup> {
    let _work = WORK.lock().unwrap_or_else(PoisonError::into_inner);
    let places = Places::of_this_pc()?;
    let _cross = json_file::lock(&places.root.join(".backup-work"))?;
    back_up_in(&places, game, saves, false, None)
}

/// After a session: backs up the game's saves when they are made after each session for it and
/// a file in them is newer than the newest backup; `None` otherwise. Blocking.
pub fn back_up_after_session(game: &Game, saves: &Path) -> Result<Option<Backup>> {
    let _work = WORK.lock().unwrap_or_else(PoisonError::into_inner);
    let places = Places::of_this_pc()?;
    let _cross = json_file::lock(&places.root.join(".backup-work"))?;
    if !entry(&places, game, false)?.auto {
        return Ok(None);
    }
    back_up_if_changed_in(&places, game, saves)
}

/// After a counted session: checks the game's after-session setting, looks up its saves folder,
/// and backs it up if any save file changed since the last backup. Quietly returns `Ok(None)` when
/// auto-backup is off, the saves folder is unknown/unlisted/missing/empty, or resolves to a folder
/// refused by save backups. Blocking.
pub fn after_session(game: &Game) -> Result<Option<Backup>> {
    if !backs_up_after_sessions(game)? {
        return Ok(None);
    }
    let Ok(folders) = game_data::folders(game) else {
        return Ok(None);
    };
    let game_data::Folder::Found(saves) = folders.saves else {
        return Ok(None);
    };
    match back_up_after_session(game, &saves) {
        Err(
            Error::EmptyFolder(_)
            | Error::NotFound(_)
            | Error::UnsafeBackupFolder(_)
            | Error::SymlinkBackupFolder(_),
        ) => Ok(None),
        other => other,
    }
}

/// Whether the game's saves are backed up after each session (on unless turned off).
pub fn backs_up_after_sessions(game: &Game) -> Result<bool> {
    let _work = WORK.lock().unwrap_or_else(PoisonError::into_inner);
    Ok(entry(&Places::of_this_pc()?, game, false)?.auto)
}

/// Turns backing up after each session on or off for the game.
pub fn set_auto(game: &Game, auto: bool) -> Result<()> {
    let _work = WORK.lock().unwrap_or_else(PoisonError::into_inner);
    set_auto_in(&Places::of_this_pc()?, game, auto)
}

/// Puts a backup in place of the game's saves folder, the saves as they are first backed up
/// ("before restore"). Blocking (7-Zip).
pub fn restore(game: &Game, saves: &Path, backup: &Path) -> Result<()> {
    let _work = WORK.lock().unwrap_or_else(PoisonError::into_inner);
    let places = Places::of_this_pc()?;
    let _cross = json_file::lock(&places.root.join(".backup-work"))?;
    restore_in(&places, game, saves, backup)
}

fn list_in(places: &Places, game: &Game) -> Result<Backups> {
    let entry = entry(places, game, false)?;
    let folder = places.root.join(&entry.folder);
    let folder_exists = folder.is_dir();
    Ok(Backups {
        list: backups_in(&folder)?,
        folder,
        folder_exists,
        auto: entry.auto,
    })
}

/// The game's entry: the saved one, else one made from its name, saved when `keep`.
fn entry(places: &Places, game: &Game, keep: bool) -> Result<GameEntry> {
    let _file_lock = if keep {
        Some(json_file::lock(&places.settings)?)
    } else {
        None
    };
    let mut settings: Settings = json_file::load(&places.settings)?;
    if let Some(entry) = settings.games.get(&game.id) {
        return Ok(entry.clone());
    }
    let taken: Vec<&str> = settings
        .games
        .values()
        .map(|entry| entry.folder.as_str())
        .collect();
    let entry = GameEntry {
        folder: unique(text::file_name_for(&game.name, &game.id), &taken),
        auto: true,
        other: serde_json::Map::new(),
    };
    if keep {
        settings.games.insert(game.id.clone(), entry.clone());
        json_file::save(&places.settings, &settings)?;
    }
    Ok(entry)
}

fn set_auto_in(places: &Places, game: &Game, auto: bool) -> Result<()> {
    let _file_lock = json_file::lock(&places.settings)?;
    let mut settings: Settings = json_file::load(&places.settings)?;
    let existing = settings.games.get(&game.id).cloned().unwrap_or_else(|| {
        let taken: Vec<&str> = settings
            .games
            .values()
            .map(|entry| entry.folder.as_str())
            .collect();
        GameEntry {
            folder: unique(text::file_name_for(&game.name, &game.id), &taken),
            auto: true,
            other: serde_json::Map::new(),
        }
    });
    settings
        .games
        .insert(game.id.clone(), GameEntry { auto, ..existing });
    json_file::save(&places.settings, &settings)
}

/// `base`, or `base 2`, `base 3`… when another game has it (Windows ignores case in names).
fn unique(base: String, taken: &[&str]) -> String {
    let free = |name: &str| !taken.iter().any(|other| other.eq_ignore_ascii_case(name));
    if free(&base) {
        return base;
    }
    let mut number = 2;
    loop {
        let name = format!("{base} {number}");
        if free(&name) {
            return name;
        }
        number += 1;
    }
}

/// A backup's file name: `2026-11-19 21-05-33.zip`, `2026-11-19 21-05-33 (2).zip`, or
/// `… before restore.zip`.
fn file_name_numbered(taken: LocalTime, before_restore: bool, copy: usize) -> String {
    let suffix = if copy <= 1 {
        String::new()
    } else {
        format!(" ({copy})")
    };
    format!(
        "{:04}-{:02}-{:02} {:02}-{:02}-{:02}{suffix}{}.zip",
        taken.year,
        taken.month,
        taken.day,
        taken.hour,
        taken.minute,
        taken.second,
        if before_restore { BEFORE_RESTORE } else { "" }
    )
}

#[cfg(test)]
fn file_name(taken: LocalTime, before_restore: bool) -> String {
    file_name_numbered(taken, before_restore, 1)
}

/// First unused backup file name for `taken` so same-second or DST fall-back collisions never
/// overwrite an existing backup.
fn unique_backup_path(folder: &Path, taken: LocalTime, before_restore: bool) -> (String, PathBuf) {
    let mut copy = 1usize;
    loop {
        let name = file_name_numbered(taken, before_restore, copy);
        let file = folder.join(&name);
        if !file.exists() {
            return (name, file);
        }
        copy += 1;
    }
}

/// Strips an optional ` (n)` (`n >= 2`) collision suffix after the 19-byte timestamp.
fn strip_copy_suffix(stamp: &str) -> Option<(&str, usize)> {
    if stamp.len() == 19 {
        return Some((stamp, 1));
    }
    let (base, rest) = stamp.split_at_checked(19)?;
    let digits = rest.strip_prefix(" (")?.strip_suffix(')')?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let copy: usize = digits.parse().ok()?;
    (copy >= 2).then_some((base, copy))
}

/// When a backup was taken, its same-second copy number, and whether a restore made it, from its
/// file name; `None` for a file this module didn't name.
fn parse_name_with_copy(name: &str) -> Option<(LocalTime, usize, bool)> {
    let stem = name.strip_suffix(".zip")?;
    let (stamp, before_restore) = match stem.strip_suffix(BEFORE_RESTORE) {
        Some(stamp) => (stamp, true),
        None => (stem, false),
    };
    let (stamp, copy) = strip_copy_suffix(stamp)?;
    let bytes = stamp.as_bytes();
    let shape = bytes.len() == 19
        && bytes.iter().enumerate().all(|(i, &b)| match i {
            4 | 7 | 13 | 16 => b == b'-',
            10 => b == b' ',
            _ => b.is_ascii_digit(),
        });
    if !shape {
        return None;
    }
    let number = |range: std::ops::Range<usize>| stamp.get(range)?.parse::<u16>().ok();
    let small = |range| number(range).and_then(|n| u8::try_from(n).ok());
    Some((
        LocalTime {
            year: number(0..4)?,
            month: small(5..7)?,
            day: small(8..10)?,
            hour: small(11..13)?,
            minute: small(14..16)?,
            second: small(17..19)?,
        },
        copy,
        before_restore,
    ))
}

#[cfg(test)]
fn parse_name(name: &str) -> Option<(LocalTime, bool)> {
    parse_name_with_copy(name).map(|(taken, _, before_restore)| (taken, before_restore))
}

/// The backups in a game's folder, newest first; none when it doesn't exist yet.
fn backups_in(folder: &Path) -> Result<Vec<Backup>> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(Error::io(folder)(error)),
    };
    let mut backups: Vec<(usize, Backup)> = entries
        .flatten()
        .filter_map(|entry| {
            let (taken, copy, before_restore) =
                parse_name_with_copy(&entry.file_name().to_string_lossy())?;
            let metadata = entry.metadata().ok().filter(fs::Metadata::is_file)?;
            Some((
                copy,
                Backup {
                    file: entry.path(),
                    taken,
                    size: metadata.len(),
                    before_restore,
                },
            ))
        })
        .collect();
    backups.sort_by(|(ac, a), (bc, b)| (b.taken, bc, &b.file).cmp(&(a.taken, ac, &a.file)));
    Ok(backups.into_iter().map(|(_, backup)| backup).collect())
}

/// Normalizes `path` lexically (expanding relative paths and collapsing `.` / `..`). Returns
/// `None` if the path has no normal folder component (e.g. empty or a drive root like `C:\`) or
/// contains NTFS stream syntax (`:` inside a normal component).
fn lexical_folder(path: &Path) -> Option<PathBuf> {
    let abs = std::path::absolute(path).ok()?;
    let mut clean = PathBuf::new();
    let mut normal_count = 0usize;
    for component in abs.components() {
        match component {
            Component::Prefix(prefix) => clean.push(prefix.as_os_str()),
            Component::RootDir => clean.push(r"\"),
            Component::CurDir => {}
            Component::ParentDir => {
                if normal_count > 0 {
                    clean.pop();
                    normal_count -= 1;
                }
            }
            Component::Normal(part) => {
                if part.as_encoded_bytes().contains(&b':') {
                    return None;
                }
                clean.push(part);
                normal_count += 1;
            }
        }
    }
    (normal_count > 0).then_some(clean)
}

fn normalized_keys(path: &Path) -> Option<[String; 2]> {
    let lexical = lexical_folder(path)?;
    let resolved = crate::resolve_existing_prefix(&lexical);
    // Reject paths whose canonical target resolves to a drive root (e.g., junction `Link -> D:\`).
    let resolved_clean = lexical_folder(&resolved)?;
    Some([
        crate::folder_key(&lexical),
        crate::folder_key(&resolved_clean),
    ])
}

fn is_same_or_inside(path_key: &str, root_key: &str) -> bool {
    path_key == root_key
        || path_key
            .strip_prefix(root_key)
            .is_some_and(|rest| rest.starts_with('\\'))
}

/// Refuses to back up or replace drive roots, shared system/user folders, ancestors of the backup
/// folder, `Steam\userdata` (or a direct `<uid>` root), or the game's install root.
fn reject_unsafe_target(places: &Places, game: &Game, saves: &Path) -> Result<()> {
    let refuse = || Err(Error::UnsafeBackupFolder(saves.to_path_buf()));
    let Some(target_keys) = normalized_keys(saves) else {
        return refuse();
    };
    let backup_root_keys = normalized_keys(&places.root);
    let windows_keys = places.system.windows.as_deref().and_then(normalized_keys);

    let mut exact_denied: Vec<String> = Vec::new();
    let mut push_denied = |path: &Path| {
        if let Some([lex, res]) = normalized_keys(path) {
            exact_denied.push(lex);
            exact_denied.push(res);
        }
    };
    for path in [
        &places.system.user_profile,
        &places.system.documents,
        &places.system.saved_games,
        &places.system.app_data,
        &places.system.local_app_data,
        &places.system.local_low,
        &places.system.program_data,
        &places.system.public,
        &places.system.program_files,
        &places.program_files_x86,
        &places.system.temp,
        &places.system.steam,
        &places.system.ubisoft,
        &game.install_dir,
    ]
    .into_iter()
    .flatten()
    {
        push_denied(path);
    }
    if let Some(docs) = &places.system.documents {
        push_denied(&docs.join("My Games"));
    }
    let mut container_parents: Vec<String> = Vec::new();
    if let Some(steam) = &places.system.steam {
        let userdata = steam.join("userdata");
        push_denied(&userdata);
        push_denied(&steam.join("steamapps"));
        push_denied(&steam.join(r"steamapps\common"));
        if let Some([lex, res]) = normalized_keys(&userdata) {
            container_parents.push(lex);
            container_parents.push(res);
        }
    }
    if let Some(ubisoft) = &places.system.ubisoft {
        let savegames = ubisoft.join("savegames");
        push_denied(&savegames);
        if let Some([lex, res]) = normalized_keys(&savegames) {
            container_parents.push(lex);
            container_parents.push(res);
        }
    }

    for key in &target_keys {
        if let Some(root_keys) = &backup_root_keys {
            for root_key in root_keys {
                if is_same_or_inside(root_key, key) || is_same_or_inside(key, root_key) {
                    return refuse();
                }
            }
        }
        if let Some(win_keys) = &windows_keys
            && win_keys
                .iter()
                .any(|win_key| is_same_or_inside(key, win_key))
        {
            return refuse();
        }
        if exact_denied.iter().any(|denied| denied == key) {
            return refuse();
        }
        if let Some((parent, _)) = key.rsplit_once('\\')
            && container_parents.iter().any(|root| root == parent)
        {
            return refuse();
        }
    }
    Ok(())
}

/// What a saves folder holds.
struct Contents {
    files: usize,
    bytes: u64,
    /// The latest a file in it was changed.
    newest: Option<SystemTime>,
    /// Symbolic links or junctions inside the folder (relative to it), skipped here and excluded
    /// from 7-Zip so they are never followed past `LIMIT_GB`.
    skipped_links: Vec<PathBuf>,
}

/// The files under `folder` to back up, skipping symbolic links or junctions inside it and
/// returning their relative paths so 7-Zip excludes them too.
fn contents(folder: &Path) -> Result<Contents> {
    if !folder.is_dir() {
        return Err(Error::NotFound(folder.to_path_buf()));
    }
    let found = walk(folder)?;
    if found.files == 0 {
        return Err(Error::EmptyFolder(folder.to_path_buf()));
    }
    if found.bytes > LIMIT_GB << 30 {
        return Err(Error::FolderTooLarge {
            folder: folder.to_path_buf(),
            limit_gb: LIMIT_GB,
        });
    }
    Ok(found)
}

/// Everything under `folder`: its files counted, symbolic links and junctions listed (relative
/// to it) but not followed.
fn walk(folder: &Path) -> Result<Contents> {
    let mut found = Contents {
        files: 0,
        bytes: 0,
        newest: None,
        skipped_links: Vec::new(),
    };
    let mut folders = vec![folder.to_path_buf()];
    while let Some(dir) = folders.pop() {
        for entry in fs::read_dir(&dir).map_err(Error::io(&dir))?.flatten() {
            let entry_path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&entry_path) else {
                continue;
            };
            if metadata.file_type().is_symlink() {
                if let Ok(relative) = entry_path.strip_prefix(folder) {
                    found.skipped_links.push(relative.to_path_buf());
                }
                continue;
            }
            if metadata.is_dir() {
                folders.push(entry_path);
            } else {
                found.files += 1;
                found.bytes = found.bytes.saturating_add(metadata.len());
                if let Ok(changed) = metadata.modified() {
                    found.newest = Some(found.newest.map_or(changed, |newest| newest.max(changed)));
                }
            }
        }
    }
    Ok(found)
}

/// Packs `saves` into a new backup of the game, then prunes the oldest beyond `KEEP`, never
/// `keep`.
fn back_up_in(
    places: &Places,
    game: &Game,
    saves: &Path,
    before_restore: bool,
    keep: Option<&Path>,
) -> Result<Backup> {
    reject_unsafe_target(places, game, saves)?;
    let found = contents(saves)?;
    pack_backup(places, game, saves, &found, before_restore, keep)
}

/// Packs already-validated `found` contents of `saves` into a new backup, avoiding duplicate
/// safety/directory walks in `back_up_if_changed_in` and `restore_in`.
fn pack_backup(
    places: &Places,
    game: &Game,
    saves: &Path,
    found: &Contents,
    before_restore: bool,
    keep: Option<&Path>,
) -> Result<Backup> {
    let entry = entry(places, game, true)?;
    let folder = places.root.join(&entry.folder);
    fs::create_dir_all(&folder).map_err(Error::io(&folder))?;
    let now = local_time::now();
    let taken = local_time::local(now).unwrap_or_else(|| local_time::utc(now));
    let (name, file) = unique_backup_path(&folder, taken, before_restore);
    let part = folder.join(format!("{name}.{}.part", std::process::id()));
    if let Err(error) = seven_zip::zip_folder_excluding(saves, &part, &found.skipped_links) {
        let _ = fs::remove_file(&part);
        return Err(error);
    }
    if let Err(error) = fs::rename(&part, &file) {
        let _ = fs::remove_file(&part);
        return Err(Error::io(&file)(error));
    }
    prune(&folder, keep)?;
    let size = fs::metadata(&file).map_err(Error::io(&file))?.len();
    Ok(Backup {
        file,
        taken,
        size,
        before_restore,
    })
}

/// A new backup only when a file in `saves` is newer than the newest backup.
fn back_up_if_changed_in(places: &Places, game: &Game, saves: &Path) -> Result<Option<Backup>> {
    reject_unsafe_target(places, game, saves)?;
    let found = contents(saves)?;
    let entry = entry(places, game, false)?;
    let newest_backup = backups_in(&places.root.join(&entry.folder))?
        .first()
        .and_then(|backup| fs::metadata(&backup.file).ok()?.modified().ok());
    if let (Some(file), Some(backup)) = (found.newest, newest_backup)
        && file <= backup
    {
        return Ok(None);
    }
    pack_backup(places, game, saves, &found, false, None).map(Some)
}

/// Removes the oldest backups beyond `KEEP`, never `keep`.
fn prune(folder: &Path, keep: Option<&Path>) -> Result<()> {
    let keep_key = keep.map(crate::folder_key);
    for old in backups_in(folder)?.iter().skip(KEEP) {
        if keep_key.as_deref() != Some(crate::folder_key(&old.file).as_str()) {
            fs::remove_file(&old.file).map_err(Error::io(&old.file))?;
        }
    }
    Ok(())
}

/// `<saves><suffix>`, beside it.
fn beside(saves: &Path, suffix: &str) -> Result<PathBuf> {
    let name = saves
        .file_name()
        .ok_or_else(|| Error::NotFound(saves.to_path_buf()))?;
    let mut name = name.to_os_string();
    name.push(suffix);
    Ok(saves.with_file_name(name))
}

/// Clears Windows' `FILE_ATTRIBUTE_READONLY` flag so a replaced saves folder can be deleted.
#[expect(
    clippy::permissions_set_readonly_false,
    reason = "Windows-only: clears FILE_ATTRIBUTE_READONLY and does not change ACLs"
)]
fn clear_readonly(path: &Path, meta: &fs::Metadata) {
    let mut perms = meta.permissions();
    if perms.readonly() {
        perms.set_readonly(false);
        let _ = fs::set_permissions(path, perms);
    }
}

/// Removes `dir` even when files inside it carry the read-only attribute, without following links.
fn remove_dir_clearing_readonly(dir: &Path) -> std::io::Result<()> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        if let Ok(meta) = fs::symlink_metadata(&current) {
            clear_readonly(&current, &meta);
            if meta.file_type().is_symlink() {
                continue;
            }
        }
        if let Ok(entries) = fs::read_dir(&current) {
            for entry in entries.flatten() {
                let path = entry.path();
                if let Ok(meta) = fs::symlink_metadata(&path) {
                    clear_readonly(&path, &meta);
                    if meta.file_type().is_dir() && !meta.file_type().is_symlink() {
                        stack.push(path);
                    }
                }
            }
        }
    }
    fs::remove_dir_all(dir)
}

fn restore_in(places: &Places, game: &Game, saves: &Path, backup: &Path) -> Result<()> {
    reject_unsafe_target(places, game, saves)?;
    if !backup.is_file() {
        return Err(Error::NotFound(backup.to_path_buf()));
    }
    if fs::symlink_metadata(saves).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(Error::SymlinkBackupFolder(saves.to_path_buf()));
    }
    let old = beside(saves, ".gm-old")?;
    if old.exists() {
        return Err(Error::InTheWay(old));
    }
    // The saves as they are first: a folder too large to back up isn't replaced.
    match contents(saves) {
        Ok(found) => {
            pack_backup(places, game, saves, &found, true, Some(backup))?;
        }
        Err(Error::NotFound(_) | Error::EmptyFolder(_)) => {}
        Err(error) => return Err(error),
    }
    let unpacked = mods::scratch(beside(saves, ".gm-restore")?)?;
    seven_zip::extract(backup, &unpacked)?;
    let top = single_folder(&unpacked).ok_or_else(|| Error::NotInArchive {
        archive: backup.to_path_buf(),
        what: "saves folder",
    })?;
    let had = saves.exists();
    if had {
        fs::rename(saves, &old).map_err(Error::io(saves))?;
    }
    if let Err(error) = fs::rename(&top, saves) {
        if had && let Err(rollback_error) = fs::rename(&old, saves) {
            return Err(Error::RestoreRollbackFailed {
                saves: saves.to_path_buf(),
                previous: old,
                error: error.to_string(),
                rollback_error: rollback_error.to_string(),
            });
        }
        return Err(Error::io(saves)(error));
    }
    if had {
        // Backups never hold the links the saves folder had: they go back where they were.
        if let Err(links) = put_links_back(&old, saves) {
            return Err(Error::LinksNotPutBack {
                saves: saves.to_path_buf(),
                previous: old,
                links,
            });
        }
        let _ = remove_dir_clearing_readonly(&old);
    }
    Ok(())
}

/// Moves the symbolic links and junctions `old` holds (the links themselves, never what they point
/// to) to the same places in the restored `saves`, making the folders they were in when the backup
/// has none. Where the backup has a file or folder of its own, the backup's stays and the link
/// goes with `old`. `Err` with the links that couldn't be moved (none listed when `old` couldn't
/// be read), so `old` is kept.
fn put_links_back(old: &Path, saves: &Path) -> std::result::Result<(), Vec<PathBuf>> {
    if !old.is_dir() {
        return Ok(());
    }
    let links = walk(old).map_err(|_| Vec::new())?.skipped_links;
    let mut failed = Vec::new();
    for relative in links {
        let (from, to) = (old.join(&relative), saves.join(&relative));
        if fs::symlink_metadata(&to).is_ok() {
            continue;
        }
        let moved = to
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| fs::rename(&from, &to));
        if moved.is_err() {
            failed.push(relative);
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed)
    }
}

/// The one folder in `dir`, when it holds exactly that.
fn single_folder(dir: &Path) -> Option<PathBuf> {
    let mut entries = fs::read_dir(dir).ok()?.flatten();
    let first = entries.next()?;
    (entries.next().is_none() && first.file_type().ok()?.is_dir()).then(|| first.path())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Launch, Store};

    fn temp_dir(test: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("GM-SaveBackups-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn game(id: &str, name: &str) -> Game {
        Game {
            id: id.into(),
            name: name.into(),
            store: Store::Custom,
            install_dir: None,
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

    fn places(dir: &Path) -> Places {
        Places {
            root: dir.join("Save backups"),
            settings: dir.join(SETTINGS_FILE),
            system: game_data::Places::default(),
            program_files_x86: None,
        }
    }

    fn at(day: u8, second: u8) -> LocalTime {
        LocalTime {
            year: 2026,
            month: 11,
            day,
            hour: 21,
            minute: 5,
            second,
        }
    }

    #[test]
    fn names_say_when_and_why() {
        assert_eq!(file_name(at(19, 3), false), "2026-11-19 21-05-03.zip");
        assert_eq!(
            file_name(at(19, 3), true),
            "2026-11-19 21-05-03 before restore.zip"
        );
        assert_eq!(
            parse_name("2026-11-19 21-05-03 before restore.zip"),
            Some((at(19, 3), true))
        );
        assert_eq!(
            parse_name("2026-11-19 21-05-03.zip"),
            Some((at(19, 3), false))
        );
        // Anything else in the folder is the user's: never listed, never pruned.
        for other in [
            "2026-11-19 21-05-03.zip.part",
            "notes.zip",
            "2026-11-19 21-05.zip",
            "2026-11-19T21-05-03.zip",
        ] {
            assert_eq!(parse_name(other), None, "{other}");
        }
    }

    #[test]
    fn folder_names_are_unique() {
        assert_eq!(unique("Doom".into(), &["doom", "Doom 2"]), "Doom 3");
        assert_eq!(unique("Quake".into(), &["doom"]), "Quake");
    }

    #[test]
    fn games_keep_their_folder_and_switch() {
        let dir = temp_dir("entries");
        let places = places(&dir);
        let first = game("steam:1", "Doom");
        let second = game("gog:1", "DOOM");
        // Listing writes nothing.
        assert_eq!(
            list_in(&places, &first).unwrap().folder,
            places.root.join("Doom")
        );
        assert!(!places.settings.exists());
        entry(&places, &first, true).unwrap();
        assert_eq!(entry(&places, &second, true).unwrap().folder, "DOOM 2");
        // A renamed game keeps its folder.
        let renamed = game("steam:1", "Doom (1993)");
        assert_eq!(
            list_in(&places, &renamed).unwrap().folder,
            places.root.join("Doom")
        );
        assert!(list_in(&places, &renamed).unwrap().auto);
        set_auto_in(&places, &renamed, false).unwrap();
        assert!(!list_in(&places, &first).unwrap().auto);
        let text = fs::read_to_string(&places.settings).unwrap();
        assert!(text.contains("\"auto\": false"), "{text}");
        set_auto_in(&places, &first, true).unwrap();
        assert!(
            !fs::read_to_string(&places.settings)
                .unwrap()
                .contains("auto")
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn backs_up_keeps_ten_and_skips_unchanged_saves() {
        let dir = temp_dir("keep");
        let places = places(&dir);
        let saves = dir.join("Saves");
        fs::create_dir_all(saves.join("slot")).unwrap();
        fs::write(saves.join(r"slot\save1.sav"), b"level 1").unwrap();
        let game = game("custom:1", "Test Game");

        let backup = back_up_in(&places, &game, &saves, false, None).unwrap();
        assert!(backup.file.is_file() && backup.size > 0);
        assert_eq!(backup.file.parent().unwrap(), places.root.join("Test Game"));
        // Nothing changed since: no new backup after a session.
        assert_eq!(back_up_if_changed_in(&places, &game, &saves).unwrap(), None);

        // Older backups (made up, by name) and a file of the user's beside them.
        let folder = places.root.join("Test Game");
        for day in 1..=12 {
            fs::copy(&backup.file, folder.join(file_name(at(day, 0), false))).unwrap();
        }
        fs::write(folder.join("readme.txt"), b"mine").unwrap();
        prune(&folder, Some(&folder.join(file_name(at(1, 0), false)))).unwrap();
        let left = backups_in(&folder).unwrap();
        // The ten newest, and the oldest one kept as asked.
        assert_eq!(left.len(), KEEP + 1);
        assert_eq!(left.last().unwrap().taken, at(1, 0));
        assert_eq!(left[0].file, backup.file);
        assert!(folder.join("readme.txt").is_file());

        // An empty folder isn't backed up.
        let empty = dir.join("Empty");
        fs::create_dir_all(&empty).unwrap();
        assert!(matches!(
            back_up_in(&places, &game, &empty, false, None),
            Err(Error::EmptyFolder(_))
        ));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn restore_puts_a_backup_back_and_keeps_the_saves_it_replaced() {
        let dir = temp_dir("restore");
        let places = places(&dir);
        let saves = dir.join("My Games").join("Saves");
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("save1.sav"), b"level 1").unwrap();
        let game = game("custom:1", "Test Game");
        let backup = back_up_in(&places, &game, &saves, false, None).unwrap();

        fs::write(saves.join("save1.sav"), b"level 9").unwrap();
        fs::write(saves.join("save2.sav"), b"new").unwrap();
        restore_in(&places, &game, &saves, &backup.file).unwrap();
        assert_eq!(fs::read(saves.join("save1.sav")).unwrap(), b"level 1");
        assert!(!saves.join("save2.sav").exists());
        // Nothing left beside it.
        let beside: Vec<_> = fs::read_dir(dir.join("My Games"))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(beside, ["Saves"]);
        // The saves it replaced, as a "before restore" backup.
        let list = list_in(&places, &game).unwrap().list;
        let before = list.iter().find(|backup| backup.before_restore).unwrap();
        let unpacked = dir.join("check");
        seven_zip::extract(&before.file, &unpacked).unwrap();
        assert_eq!(
            fs::read(unpacked.join(r"Saves\save1.sav")).unwrap(),
            b"level 9"
        );

        // A saves folder that isn't there any more is made again.
        fs::remove_dir_all(&saves).unwrap();
        restore_in(&places, &game, &saves, &backup.file).unwrap();
        assert_eq!(fs::read(saves.join("save1.sav")).unwrap(), b"level 1");

        // Something in the way, and an archive that isn't one folder: refused, nothing touched.
        let old = dir.join(r"My Games\Saves.gm-old");
        fs::create_dir_all(&old).unwrap();
        assert!(matches!(
            restore_in(&places, &game, &saves, &backup.file),
            Err(Error::InTheWay(_))
        ));
        fs::remove_dir_all(&old).unwrap();
        let loose = dir.join("loose");
        fs::create_dir_all(&loose).unwrap();
        fs::write(loose.join("a.sav"), b"a").unwrap();
        fs::write(loose.join("b.sav"), b"b").unwrap();
        let bad = dir.join("bad.zip");
        seven_zip::tests::seven_zip(
            &loose,
            &["a", "-tzip", bad.to_str().unwrap(), "a.sav", "b.sav"],
        );
        assert!(matches!(
            restore_in(&places, &game, &saves, &bad),
            Err(Error::NotInArchive { .. })
        ));
        assert_eq!(fs::read(saves.join("save1.sav")).unwrap(), b"level 1");
        assert!(!dir.join(r"My Games\Saves.gm-restore").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn restore_puts_the_saves_folders_links_back() {
        let dir = temp_dir("restore-links");
        let places = places(&dir);
        let saves = dir.join("My Games").join("Saves");
        fs::create_dir_all(saves.join("Shared")).unwrap();
        fs::write(saves.join("save1.sav"), b"level 1").unwrap();
        fs::write(saves.join(r"Shared\own.sav"), b"own").unwrap();
        let game = game("custom:1", "Test Game");
        let backup = back_up_in(&places, &game, &saves, false, None).unwrap();

        // Since that backup, saves kept elsewhere through junctions: one at the top, one in a
        // folder the backup doesn't have, and one where the backup has a folder of its own.
        let elsewhere = dir.join("Elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join("cloud.sav"), b"cloud").unwrap();
        crate::security::junction(&saves.join("Cloud"), &elsewhere);
        fs::create_dir_all(saves.join("New")).unwrap();
        crate::security::junction(&saves.join(r"New\Linked"), &elsewhere);
        fs::remove_dir_all(saves.join("Shared")).unwrap();
        crate::security::junction(&saves.join("Shared"), &elsewhere);
        restore_in(&places, &game, &saves, &backup.file).unwrap();

        let is_link = |path: &Path| {
            fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
        };
        assert_eq!(fs::read(saves.join("save1.sav")).unwrap(), b"level 1");
        assert!(is_link(&saves.join("Cloud")));
        assert_eq!(fs::read(saves.join(r"Cloud\cloud.sav")).unwrap(), b"cloud");
        assert!(is_link(&saves.join(r"New\Linked")));
        // The backup's own folder stays; the link in its place went, not what it pointed to.
        assert!(!is_link(&saves.join("Shared")));
        assert_eq!(fs::read(saves.join(r"Shared\own.sav")).unwrap(), b"own");
        assert_eq!(fs::read(elsewhere.join("cloud.sav")).unwrap(), b"cloud");
        assert!(!beside(&saves, ".gm-old").unwrap().exists());
        fs::remove_dir(saves.join("Cloud")).unwrap();
        fs::remove_dir(saves.join(r"New\Linked")).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refuses_unsafe_targets_and_clears_readonly_on_restore() {
        let dir = temp_dir("safety");
        let docs = dir.join("Documents");
        let steam = dir.join("Steam");
        let install = dir.join(r"Games\Witcher");
        let places = Places {
            root: docs.join(r"Game Manager\Save backups"),
            settings: dir.join(SETTINGS_FILE),
            system: game_data::Places {
                documents: Some(docs.clone()),
                steam: Some(steam.clone()),
                ..game_data::Places::default()
            },
            program_files_x86: None,
        };
        let mut g = game("steam:292030", "Witcher");
        g.install_dir = Some(install.clone());
        for unsafe_dir in [
            docs.clone(),
            docs.join("My Games"),
            places.root.clone(),
            steam.join("userdata"),
            steam.join(r"userdata\123456"),
            install.clone(),
        ] {
            fs::create_dir_all(&unsafe_dir).unwrap();
            fs::write(unsafe_dir.join("file.sav"), b"x").unwrap();
            assert!(
                matches!(
                    back_up_in(&places, &g, &unsafe_dir, false, None),
                    Err(Error::UnsafeBackupFolder(_))
                ),
                "expected refusal for {}",
                unsafe_dir.display()
            );
        }
        // Drive root, NTFS stream syntax, and a junction pointing to a drive root are all refused.
        assert!(matches!(
            back_up_in(&places, &g, Path::new(r"C:\"), false, None),
            Err(Error::UnsafeBackupFolder(_))
        ));
        assert!(matches!(
            back_up_in(
                &places,
                &g,
                Path::new(r"C:\Windows::$INDEX_ALLOCATION\Temp"),
                false,
                None
            ),
            Err(Error::UnsafeBackupFolder(_))
        ));
        let link_to_root = dir.join("RootLink");
        crate::security::junction(&link_to_root, Path::new(r"C:\"));
        assert!(matches!(
            back_up_in(&places, &g, &link_to_root, false, None),
            Err(Error::UnsafeBackupFolder(_))
        ));
        fs::remove_dir(&link_to_root).unwrap();

        // A game-specific subfolder under My Games or Steam userdata\<uid>\<appid> is allowed.
        let saves = docs.join(r"My Games\Witcher\Saves");
        fs::create_dir_all(&saves).unwrap();
        let save_file = saves.join("slot1.sav");
        fs::write(&save_file, b"v1").unwrap();
        let backup = back_up_in(&places, &g, &saves, false, None).unwrap();

        // Read-only files in the replaced saves folder must not leave `.gm-old` behind.
        fs::write(&save_file, b"v2").unwrap();
        let mut perms = fs::metadata(&save_file).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&save_file, perms).unwrap();
        restore_in(&places, &g, &saves, &backup.file).unwrap();
        assert!(!beside(&saves, ".gm-old").unwrap().exists());
        // A second restore immediately succeeds.
        restore_in(&places, &g, &saves, &backup.file).unwrap();

        // Collision suffixes parse and sort properly, and prune compares `keep` case-insensitively.
        assert_eq!(
            parse_name("2026-11-19 21-05-03 (2).zip"),
            Some((at(19, 3), false))
        );
        assert_eq!(
            parse_name("2026-11-19 21-05-03 (2) before restore.zip"),
            Some((at(19, 3), true))
        );
        assert_eq!(parse_name("2026-11-19 21-05-03 (1).zip"), None);
        assert_eq!(parse_name("2026-11-19 21-05-03 (abc).zip"), None);

        // A junction inside `saves` is skipped and excluded from the ZIP without failing backups.
        let outside = dir.join("Outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("big.bin"), b"data").unwrap();
        let junction_inside = saves.join("linked");
        let linked = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction_inside)
            .arg(&outside)
            .output()
            .unwrap();
        assert!(linked.status.success(), "{linked:?}");
        let skipped_backup = back_up_in(&places, &g, &saves, false, None).unwrap();
        let unpacked = dir.join("check-skipped");
        seven_zip::extract(&skipped_backup.file, &unpacked).unwrap();
        assert!(unpacked.join(r"Saves\slot1.sav").is_file());
        assert!(!unpacked.join(r"Saves\linked").exists());
        assert!(!unpacked.join(r"Saves\linked\big.bin").exists());
        fs::remove_dir(&junction_inside).unwrap();

        // `saves` itself being a junction is refused on restore so the user's link isn't replaced.
        let junction_saves = docs.join(r"My Games\Witcher\LinkedSaves");
        let linked2 = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction_saves)
            .arg(&outside)
            .output()
            .unwrap();
        assert!(linked2.status.success(), "{linked2:?}");
        assert!(matches!(
            restore_in(&places, &g, &junction_saves, &backup.file),
            Err(Error::SymlinkBackupFolder(_))
        ));
        fs::remove_dir(&junction_saves).unwrap();

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn same_second_collisions_get_numbered_suffixes_and_prune_keeps_case_insensitively() {
        let dir = temp_dir("collision-prune");
        let when = at(19, 3);
        let (n1, p1) = unique_backup_path(&dir, when, false);
        assert_eq!(n1, "2026-11-19 21-05-03.zip");
        fs::write(&p1, b"1").unwrap();

        let (n2, p2) = unique_backup_path(&dir, when, false);
        assert_eq!(n2, "2026-11-19 21-05-03 (2).zip");
        fs::write(&p2, b"2").unwrap();

        let (n3, p3) = unique_backup_path(&dir, when, false);
        assert_eq!(n3, "2026-11-19 21-05-03 (3).zip");
        fs::write(&p3, b"3").unwrap();

        // Fill beyond KEEP (10) with newer timestamps and ask prune to keep the oldest using
        // different letter case — case-insensitive Windows matching must preserve it.
        for sec in 4..=(4 + KEEP as u8 + 1) {
            let path = dir.join(file_name(at(19, sec), false));
            fs::write(&path, b"x").unwrap();
        }
        let upper_keep = PathBuf::from(p1.to_string_lossy().to_uppercase());
        prune(&dir, Some(&upper_keep)).unwrap();
        assert!(
            p1.exists(),
            "case-insensitive keep target must be preserved"
        );
        assert!(
            !p2.exists(),
            "non-kept excess oldest backup should be pruned"
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
