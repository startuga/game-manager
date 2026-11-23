//! Games the user added by hand: a program with a name and optional command-line arguments,
//! chosen with Add game or dropped on the window (the program, or a shortcut to it).
//!
//! They are saved in `%APPDATA%\Game Manager\custom-games.json` and listed with the store games,
//! but never merged with them: the user chose each one, even when a store reports the same folder.

use crate::version_info::VersionInfo;
use crate::{Error, Game, IconRef, Launch, Result, Store, has_extension, json_file, shortcut};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomGame {
    /// Stable id of the form `custom:<number>`.
    pub id: String,
    pub name: String,
    /// The program started by Play, usually an `.exe`.
    pub program: PathBuf,
    /// Command-line arguments, passed as one string.
    #[serde(default)]
    pub args: String,
    /// The icon of the shortcut the game was added from; `None` shows the program's own icon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconRef>,
}

/// A game about to be added: what the Add a game dialog shows and lets the user change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewGame {
    pub name: String,
    pub program: PathBuf,
    pub args: String,
    /// A shortcut's own icon; `None` shows the program's icon.
    pub icon: Option<IconRef>,
}

impl NewGame {
    /// A chosen program, named after its version information, without arguments.
    pub fn from_program(program: PathBuf) -> Self {
        Self {
            name: suggested_name(&program),
            program,
            args: String::new(),
            icon: None,
        }
    }

    /// Files dropped on the window: exactly one program (`.exe`, `.bat`, `.cmd`), or one
    /// shortcut to a program, which brings the name it shows, its arguments and its icon.
    pub fn from_dropped(paths: &[PathBuf]) -> Result<Self> {
        let usable: Vec<&PathBuf> = paths
            .iter()
            .filter(|path| is_program(path) || is_shortcut(path))
            .collect();
        let path = match usable[..] {
            [path] => path,
            [] => return Err(Error::NothingToAdd),
            _ => return Err(Error::SeveralGames),
        };
        if !is_shortcut(path) {
            return Ok(Self::from_program(path.clone()));
        }

        let name = shortcut::shortcut_name(path);
        let shortcut = shortcut::read(path)?
            .ok_or_else(|| Error::ShortcutNotAProgram { name: name.clone() })?;
        let target = &shortcut.target;
        if !target.exists() {
            return Err(Error::ShortcutTargetMissing {
                name,
                target: target.clone(),
            });
        }
        if !target.is_file() || !is_program(target) {
            return Err(Error::ShortcutNotAProgram { name });
        }
        Ok(Self {
            name: Some(name)
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| suggested_name(target)),
            program: shortcut.target,
            args: shortcut.args,
            icon: shortcut.icon,
        })
    }
}

fn is_program(path: &Path) -> bool {
    has_extension(path, &["exe", "bat", "cmd"])
}

fn is_shortcut(path: &Path) -> bool {
    has_extension(path, &["lnk"])
}

impl CustomGame {
    pub fn to_game(&self) -> Game {
        Game {
            id: self.id.clone(),
            name: self.name.clone(),
            store: Store::Custom,
            install_dir: self.program.parent().map(Path::to_path_buf),
            launch: Launch::Exe {
                path: self.program.clone(),
                args: self.args.clone(),
                working_dir: None,
            },
            alt_launches: Vec::new(),
            icon: Some(
                self.icon
                    .clone()
                    .unwrap_or_else(|| IconRef::file(&self.program)),
            ),
            program: Some(self.program.clone()),
            arch: None,
            edits: None,
            pinned: None,
            hidden: false,
            installed: None,
        }
    }
}

/// `custom-games.json`.
#[derive(Default, Serialize, Deserialize)]
struct LibraryFile {
    #[serde(default)]
    games: Vec<CustomGame>,
}

/// The saved custom games, as library games.
pub fn scan() -> Result<Vec<Game>> {
    Ok(load(&library_file()?)?
        .iter()
        .map(CustomGame::to_game)
        .collect())
}

/// Saves a new custom game and returns it.
pub fn add(game: &NewGame) -> Result<CustomGame> {
    add_to(&library_file()?, game, unix_millis())
}

/// Forgets a custom game. The game's files are not touched.
pub fn remove(id: &str) -> Result<()> {
    remove_from(&library_file()?, id)
}

/// A name for a newly chosen program: the product name or description from its version
/// information, else the file name without extension.
pub fn suggested_name(program: &Path) -> String {
    let mut version_info = VersionInfo::read(program);
    version_info
        .as_mut()
        .and_then(|info| {
            info.string("ProductName")
                .or_else(|| info.string("FileDescription"))
        })
        .unwrap_or_else(|| {
            program
                .file_stem()
                .map_or_default(|stem| stem.to_string_lossy().into_owned())
        })
}

fn library_file() -> Result<PathBuf> {
    json_file::user_file("custom-games.json")
}

fn load(file: &Path) -> Result<Vec<CustomGame>> {
    json_file::load::<LibraryFile>(file).map(|library| library.games)
}

fn save(file: &Path, games: Vec<CustomGame>) -> Result<()> {
    json_file::save(file, &LibraryFile { games })
}

fn add_to(file: &Path, new: &NewGame, now: u128) -> Result<CustomGame> {
    let name = new.name.trim();
    if name.is_empty() {
        return Err(Error::MissingName);
    }
    let _file_lock = json_file::lock(file)?;
    // Loading first also means a file that cannot be read is never overwritten.
    let mut games = load(file)?;
    let game = CustomGame {
        id: new_id(&games, now),
        name: name.to_owned(),
        program: new.program.clone(),
        args: new.args.trim().to_owned(),
        icon: new.icon.clone(),
    };
    games.push(game.clone());
    save(file, games)?;
    Ok(game)
}

fn remove_from(file: &Path, id: &str) -> Result<()> {
    let _file_lock = json_file::lock(file)?;
    let mut games = load(file)?;
    games.retain(|game| game.id != id);
    save(file, games)
}

/// `custom:<creation time in ms>`, made unique among the saved games.
fn new_id(games: &[CustomGame], now: u128) -> String {
    let mut n = now;
    loop {
        let id = format!("custom:{n}");
        if !games.iter().any(|game| game.id == id) {
            return id;
        }
        n += 1;
    }
}

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_library(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("GM-Custom-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("custom-games.json")
    }

    #[test]
    fn missing_library_is_empty() {
        let file = temp_library("missing");
        assert_eq!(load(&file).unwrap(), Vec::new());
    }

    fn new_game(name: &str, program: &str, args: &str) -> NewGame {
        NewGame {
            name: name.into(),
            program: PathBuf::from(program),
            args: args.into(),
            icon: None,
        }
    }

    #[test]
    fn adds_and_removes_games() {
        let file = temp_library("add-remove");
        let program = r"C:\Games\Doom\gzdoom.exe";
        let doom = add_to(
            &file,
            &new_game(" Doom ", program, " -iwad doom2.wad "),
            1000,
        )
        .unwrap();
        assert_eq!(
            doom,
            CustomGame {
                id: "custom:1000".into(),
                name: "Doom".into(),
                program: PathBuf::from(program),
                args: "-iwad doom2.wad".into(),
                icon: None,
            }
        );
        // Same millisecond: the id still has to be unique.
        let heretic = add_to(&file, &new_game("Heretic", program, ""), 1000).unwrap();
        assert_eq!(heretic.id, "custom:1001");
        assert_eq!(load(&file).unwrap(), [doom.clone(), heretic.clone()]);
        // No icon of its own: the file does not mention one.
        assert!(!fs::read_to_string(&file).unwrap().contains("icon"));

        remove_from(&file, &doom.id).unwrap();
        assert_eq!(load(&file).unwrap(), [heretic]);
        fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn keeps_a_shortcut_icon() {
        let file = temp_library("icon");
        let icon = IconRef {
            path: PathBuf::from(r"C:\Games\Doom\doom.ico"),
            index: 2,
        };
        let new = NewGame {
            icon: Some(icon.clone()),
            ..new_game("Doom", r"C:\Games\Doom\gzdoom.exe", "")
        };
        let doom = add_to(&file, &new, 1).unwrap();
        assert_eq!(load(&file).unwrap(), std::slice::from_ref(&doom));
        assert_eq!(doom.to_game().icon, Some(icon));
        fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn rejects_empty_names() {
        let file = temp_library("empty-name");
        assert!(add_to(&file, &new_game("  ", r"C:\x.exe", ""), 1).is_err());
        assert!(!file.exists());
    }

    #[test]
    fn unreadable_library_is_not_overwritten() {
        let file = temp_library("corrupt");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "not json").unwrap();
        assert!(load(&file).is_err());
        assert!(add_to(&file, &new_game("Doom", r"C:\x.exe", ""), 1).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "not json");
        fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn becomes_a_library_game() {
        let custom = CustomGame {
            id: "custom:1".into(),
            name: "Doom".into(),
            program: PathBuf::from(r"C:\Games\Doom\gzdoom.exe"),
            args: "-iwad doom2.wad".into(),
            icon: None,
        };
        let game = custom.to_game();
        assert_eq!(game.store, Store::Custom);
        assert_eq!(game.install_dir, Some(PathBuf::from(r"C:\Games\Doom")));
        assert_eq!(
            game.launch,
            Launch::Exe {
                path: custom.program.clone(),
                args: custom.args.clone(),
                working_dir: None,
            }
        );
        assert_eq!(game.icon, Some(IconRef::file(&custom.program)));
    }

    #[test]
    fn dropped_programs_and_shortcuts_become_new_games() {
        let dir = crate::shortcut::tests::temp_dir("dropped");
        let program = dir.join("Some Game.exe");
        fs::write(&program, b"MZ").unwrap();
        let notes = dir.join("notes.txt");
        fs::write(&notes, "").unwrap();

        // A program, next to a file that is not one.
        assert_eq!(
            NewGame::from_dropped(&[notes.clone(), program.clone()]).unwrap(),
            NewGame::from_program(program.clone())
        );

        // A shortcut: its name, arguments and icon.
        let lnk = dir.join("My Game.lnk");
        let icon_file = dir.join("game.ico").to_string_lossy().into_owned();
        crate::shortcut::tests::write(&lnk, &program, "-windowed", Some((&icon_file, 1)));
        assert_eq!(
            NewGame::from_dropped(std::slice::from_ref(&lnk)).unwrap(),
            NewGame {
                name: "My Game".into(),
                program: program.clone(),
                args: "-windowed".into(),
                icon: Some(IconRef {
                    path: PathBuf::from(&icon_file),
                    index: 1,
                }),
            }
        );

        let error = |paths: &[PathBuf]| NewGame::from_dropped(paths).unwrap_err();
        assert!(matches!(
            error(&[program.clone(), lnk.clone()]),
            Error::SeveralGames
        ));
        assert!(matches!(
            error(&[notes, dir.join("Store Game.url")]),
            Error::NothingToAdd
        ));
        let folder = dir.join("Folder.lnk");
        crate::shortcut::tests::write(&folder, &dir, "", None);
        assert!(matches!(
            error(&[folder]),
            Error::ShortcutNotAProgram { name } if name == "Folder"
        ));
        let moved = dir.join("Moved.lnk");
        crate::shortcut::tests::write(&moved, &program, "", None);
        fs::remove_file(&program).unwrap();
        assert!(matches!(
            error(&[moved]),
            Error::ShortcutTargetMissing { name, target } if name == "Moved" && target == program
        ));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn suggests_names_from_version_info_or_file_name() {
        let notepad =
            PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\notepad.exe");
        // Windows' own programs carry version information.
        assert!(!suggested_name(&notepad).is_empty());
        assert_ne!(suggested_name(&notepad), "notepad");

        assert_eq!(
            suggested_name(Path::new(r"C:\does\not\exist\Some Game.exe")),
            "Some Game"
        );
    }

    #[test]
    fn concurrent_adds_and_removes_do_not_lose_entries() {
        let file = temp_library("race");
        let workers: Vec<_> = (0..8u128)
            .map(|i| {
                let file = file.clone();
                std::thread::spawn(move || {
                    let kept = add_to(
                        &file,
                        &NewGame {
                            name: format!("Kept {i}"),
                            program: PathBuf::from(format!(r"C:\Games\K{i}\game.exe")),
                            args: String::new(),
                            icon: None,
                        },
                        1_000 + i,
                    )
                    .unwrap();
                    let temp = add_to(
                        &file,
                        &NewGame {
                            name: format!("Temp {i}"),
                            program: PathBuf::from(format!(r"C:\Games\T{i}\game.exe")),
                            args: String::new(),
                            icon: None,
                        },
                        2_000 + i,
                    )
                    .unwrap();
                    remove_from(&file, &temp.id).unwrap();
                    kept.id
                })
            })
            .collect();
        let kept_ids: Vec<String> = workers.into_iter().map(|w| w.join().unwrap()).collect();
        let saved = load(&file).unwrap();
        assert_eq!(saved.len(), 8);
        for id in kept_ids {
            assert!(
                saved.iter().any(|game| game.id == id),
                "missing concurrently added game {id}"
            );
        }
        fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }
}
