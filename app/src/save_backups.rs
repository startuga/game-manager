//! Save backups in the window (`gm_core::save_backups`; the card is `play_cards.rs`): each game's
//! backups, Back up now, Restore, and the backup after each session.
//!
//! - **Listing**: the selected game's backups are read in the background while its Overview
//!   shows (`request_save_backups`), and again after each change and each time it is selected.
//! - **The saves folder** is the one the Saves button opens (`game_folders`, from PCGamingWiki):
//!   without it nothing can be backed up, and the card says why.
//! - **One job at a time** (`working`): Back up now or a restore, in the background; the error
//!   bar says what failed. Restore asks first (`Message::AskFirst`) and waits while the game runs.
//! - **After each session**: when a counted session ends (`play.rs`), the game's saves folder is
//!   looked up and backed up if it changed since the newest backup, unless the game's switch is
//!   off. A game without a saves folder on this PC is left alone, quietly.

use crate::async_cache::AsyncMap;
use crate::mods_view::Confirm;
use crate::shell::ctx::Ctx;
use crate::{GameManager, GameTab, Message, Page};
use gm_core::Game;
use gm_core::game_data::Folder;
use gm_core::save_backups::{self, Backup, Backups};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(crate) struct SaveBackupsState {
    /// Each game's backups once listed, or why they couldn't be, with generation-guarded requests.
    pub by_game: AsyncMap<String, Result<Backups, String>>,
    /// The game whose Back up now or restore runs.
    pub working: Option<String>,
}

impl SaveBackupsState {
    /// Marks `id` as needing a fresh listing, invalidating any cached or in-flight result.
    pub(crate) fn forget(&mut self, id: &str) {
        self.by_game.remove(id);
    }

    /// Prunes cached backup listings for uninstalled games after a full scan.
    pub(crate) fn retain(&mut self, ids: &std::collections::HashSet<&str>) {
        self.by_game.retain(|id| ids.contains(id.as_str()));
    }
}

#[derive(Clone)]
pub(crate) enum SaveBackupMessage {
    Listed(String, u64, Result<Backups, String>),
    BackUpNow(String),
    /// Restore said yes to: the game and the backup.
    Restore(String, PathBuf),
    /// Back up now or a restore ended.
    Done(String, Result<(), String>),
    SetAuto(String, bool),
    AutoSet(String, Result<(), String>),
    OpenFolder(String),
    /// The backup after a session: made, not needed, or what failed.
    AfterSession(String, Result<Option<Backup>, String>),
}

impl From<SaveBackupMessage> for Message {
    fn from(message: SaveBackupMessage) -> Self {
        Message::SaveBackup(message)
    }
}

impl GameManager {
    /// The game's saves folder on this PC, once looked up and found.
    pub(crate) fn saves_folder(&self, id: &str) -> Option<&Path> {
        match self.game_folders.get(id)? {
            Ok(folders) => match &folders.saves {
                Folder::Found(path) => Some(path),
                _ => None,
            },
            Err(_) => None,
        }
    }

    /// The selected game's backups, read in the background while its Overview shows.
    pub(crate) fn request_save_backups(&mut self, context: &Ctx<Message>) {
        if self.page != Page::Game || self.tab != GameTab::Overview {
            return;
        }
        let Some(id) = self.selected.as_deref() else {
            return;
        };
        if !self.save_backups.by_game.needs_fetch(id) {
            return;
        }
        let Some(game) = self.selected_game().cloned() else {
            return;
        };
        let Some(generation) = self.save_backups.by_game.begin(game.id.clone()) else {
            return;
        };
        context.spawn_background(move || {
            let listed = save_backups::list(&game).map_err(|e| e.to_string());
            SaveBackupMessage::Listed(game.id, generation, listed).into()
        });
    }

    /// The game's backups are read again when next shown.
    pub(crate) fn forget_save_backups(&mut self, id: &str) {
        self.save_backups.forget(id);
    }

    pub(crate) fn handle_save_backups(
        &mut self,
        message: SaveBackupMessage,
        context: &Ctx<Message>,
    ) {
        match message {
            SaveBackupMessage::Listed(id, generation, listed) => {
                if !self.save_backups.by_game.finish(id, generation, listed) {
                    context.quiet();
                }
            }
            SaveBackupMessage::BackUpNow(id) => {
                let Some((game, saves)) = self.backup_target(&id) else {
                    return;
                };
                self.save_backups.working = Some(id.clone());
                context.spawn_background(move || {
                    let done = save_backups::back_up(&game, &saves)
                        .map(|_| ())
                        .map_err(|e| e.to_string());
                    SaveBackupMessage::Done(id, done).into()
                });
            }
            SaveBackupMessage::Restore(id, backup) => {
                if self.play.is_running(&id) {
                    return;
                }
                let Some((game, saves)) = self.backup_target(&id) else {
                    return;
                };
                self.save_backups.working = Some(id.clone());
                context.spawn_background(move || {
                    let done =
                        save_backups::restore(&game, &saves, &backup).map_err(|e| e.to_string());
                    SaveBackupMessage::Done(id, done).into()
                });
            }
            SaveBackupMessage::Done(id, done) => {
                self.save_backups.working = None;
                self.forget_save_backups(&id);
                if let Err(error) = done {
                    self.error = Some(format!("Save backups of {}: {error}", self.game_name(&id)));
                }
            }
            SaveBackupMessage::SetAuto(id, auto) => {
                let Some(game) = self.games.iter().find(|game| game.id == id).cloned() else {
                    return;
                };
                if let Some(Ok(backups)) = self.save_backups.by_game.get_mut(&id) {
                    backups.auto = auto;
                }
                context.spawn_background(move || {
                    let set = save_backups::set_auto(&game, auto).map_err(|e| e.to_string());
                    SaveBackupMessage::AutoSet(id, set).into()
                });
            }
            SaveBackupMessage::AutoSet(_, Ok(())) => context.quiet(),
            SaveBackupMessage::AutoSet(id, Err(error)) => {
                self.forget_save_backups(&id);
                self.error = Some(format!("Save backups of {}: {error}", self.game_name(&id)));
            }
            SaveBackupMessage::OpenFolder(id) => {
                if let Some(Ok(backups)) = self.save_backups.by_game.get(&id) {
                    self.error = gm_core::open_folder(&backups.folder, None)
                        .err()
                        .map(|e| e.to_string());
                }
            }
            SaveBackupMessage::AfterSession(id, Ok(made)) => {
                if made.is_some() {
                    self.forget_save_backups(&id);
                } else {
                    context.quiet();
                }
            }
            SaveBackupMessage::AfterSession(id, Err(error)) => {
                self.forget_save_backups(&id);
                self.error = Some(format!(
                    "{}'s saves weren't backed up after playing: {error}",
                    self.game_name(&id)
                ));
            }
        }
    }

    /// The game and its saves folder, when nothing else is being backed up or restored.
    fn backup_target(&self, id: &str) -> Option<(Game, PathBuf)> {
        if self.save_backups.working.is_some() {
            return None;
        }
        let game = self.games.iter().find(|game| game.id == id)?.clone();
        let saves = self.saves_folder(id)?.to_path_buf();
        Some((game, saves))
    }

    /// After a counted session: the game's saves backed up in the background if they changed,
    /// unless its backups after each session are off or it has no saves folder on this PC.
    pub(crate) fn back_up_after_session(&mut self, id: &str, context: &Ctx<Message>) {
        let Some(game) = self.games.iter().find(|game| game.id == id).cloned() else {
            return;
        };
        context.spawn_background(move || {
            let made = save_backups::after_session(&game).map_err(|e| e.to_string());
            SaveBackupMessage::AfterSession(game.id, made).into()
        });
    }

    /// Whether Back up now and Restore can start for the game.
    pub(crate) fn can_back_up(&self, id: &str) -> bool {
        self.save_backups.working.is_none() && self.saves_folder(id).is_some()
    }

    /// The question Restore asks first.
    pub(crate) fn ask_restore(&self, game: &Game, backup: &Backup, when: &str) -> Message {
        let saves = self
            .saves_folder(&game.id)
            .map_or_default(|path| path.display().to_string());
        Message::AskFirst(Confirm {
            title: format!("Restore {}'s saves from {when}?", game.name),
            text: format!(
                "The saves folder ({saves}) is replaced by this backup. The saves as they are now \
                 are backed up first, as \"before restore\". A store that keeps the game's saves \
                 in the cloud (Steam Cloud and others) may bring its own copy back when the game \
                 next starts."
            ),
            action: "Restore",
            then: Box::new(SaveBackupMessage::Restore(game.id.clone(), backup.file.clone()).into()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_backups() -> Backups {
        Backups {
            folder: PathBuf::from("C:\\backups"),
            folder_exists: false,
            auto: true,
            list: Vec::new(),
        }
    }

    #[test]
    fn stale_listing_after_forget_is_ignored() {
        let mut state = SaveBackupsState::default();
        let first = state.by_game.begin("steam:220".into()).unwrap();
        assert_eq!(
            state.by_game.begin("steam:220".into()),
            None,
            "already pending"
        );

        // A backup finishes and invalidates the game while the first listing is still in flight.
        state.forget("steam:220");
        let second = state.by_game.begin("steam:220".into()).unwrap();
        assert_ne!(first, second);

        // The slow first listing arrives after `forget` and must be dropped.
        assert!(
            !state
                .by_game
                .finish("steam:220".into(), first, Ok(empty_backups()))
        );
        assert!(!state.by_game.contains_key("steam:220"));

        // The fresh listing is accepted.
        assert!(
            state
                .by_game
                .finish("steam:220".into(), second, Ok(empty_backups()))
        );
        assert!(state.by_game.contains_key("steam:220"));
    }
}
