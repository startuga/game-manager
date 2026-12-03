//! The game page's mod tabs: ReShade (`reshade_tab`) and DXVK & LAA (`mods_tab`, with LAA for
//! 32-bit games only).
//!
//! Both mods keep their status, version link, inline Build pills, and primary install/switch
//! actions right on the page — with no settings modals and compact `?` icon buttons for Info
//! dialogs.
//! - **ReShade** pins its Status & Build card above the `[ Shaders | Add-ons ]` sub-views and
//!   `[ This game | Shared defaults ]` scope switch (`reshade_panel.rs`).
//! - **DXVK & LAA** pairs its Status & Build card (including a 1-click DXVK + ReShade Vulkan
//!   migration banner when ReShade occupies a DXVK DLL) with an inline `dxvk.conf` configuration
//!   card (with a collapsible NVIDIA HDR section + 1-click HDR preset, live driver drift
//!   detection, and an explicit Save config / Discard bar) and the LAA card on 32-bit games.
//! - **Confirmations**: uninstalling ReShade or DXVK, and deleting a shader profile, ask first
//!   (`Confirm`, a red `removal_dialog`).

use crate::app_view::{dialog, removal_dialog};
use crate::shell::WindowInfo;
use crate::shell::ctx::Ctx;
use crate::ui::el::{Edges, El, col, dropdown, row, spacer, text};
use crate::ui::theme::{self, glyph as g};
use crate::ui::widgets::{
    TabBadge, accent_button, busy_width, button, callout, card, card_header, card_header_with,
    chip, divider, fold_header, folder_button, hint, icon_button, icon_text_button, link,
    remove_button, segmented, setting_row, switch, text_box, working, working_button,
};
use crate::{DialogResult, GameManager, GameTab, Message, Page, ReshadeView};
use gm_core::graphics::GraphicsApi;
use gm_core::mods::dxvk::{self, Blocked, DxvkConfig, DxvkState, DxvkVariant, Hud};
use gm_core::mods::laa::{LAA_INFO, LaaStatus};
use gm_core::mods::reshade::{self, Mode, ReshadeVariant};
use gm_core::mods::updates::{self, Line};
use gm_core::nvidia::{
    self, NvidiaChoice, PRESENT_FLAG_VALUES, PRESENT_METHODS, ProfileState, SettingState,
};
use gm_core::{Arch, Game};
use std::path::Path;
use windows_canvas::ColorF;

/// NVIDIA driver preset for DXVK HDR: "Prefer layered on DXGI Swapchain" (1) +
/// "Allow promoting DXVK to DXGI/DirectFlip" (`0x0008_0004`).
pub(crate) const NVIDIA_HDR_METHOD: u32 = 1;
pub(crate) const NVIDIA_HDR_FLAGS: u32 = 0x0008_0004;

/// The open mod dialog (Info overlays and destructive removal confirmations).
pub(crate) enum ModDialog {
    /// A removal waiting for a yes.
    Confirm(Confirm),
    Info,
    LaaInfo,
    ReshadeInfo,
    UpscalerInfo,
    OverridesInfo,
}

/// A removal that loses what a click can't bring back (an uninstall that deletes ReShade's
/// preset, a profile), waiting for the user's yes in a `removal_dialog`: what is asked, what goes,
/// the red button's label, and the message it sends. Putting a game's own file back (LAA, an
/// upscaler) loses nothing and doesn't ask.
#[derive(Clone)]
pub(crate) struct Confirm {
    pub title: String,
    pub text: String,
    pub action: &'static str,
    pub then: Box<Message>,
}

/// Which mod a job works on, so only its row shows "Working…".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModKind {
    Dxvk,
    Laa,
    Reshade,
    /// ReShade's shaders and add-ons going to games with ReShade: to every game when the job's
    /// game id is empty.
    Deploy,
    /// An upscaler DLL swapped or restored; `UpscalerState::row` says which.
    Upscaler,
    /// NVIDIA's DLSS overrides saved in the game's driver profile.
    Overrides,
}

/// The highest frame-rate limit the DXVK settings take; a larger one is set to this.
const MAX_FRAME_RATE: u32 = 1000;

/// The DXVK settings being edited inline on the DXVK & LAA tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DxvkSettings {
    pub variant: DxvkVariant,
    pub config: DxvkConfig,
    /// The text shown in the Frame-rate limit box so the user can clear it back to empty (`0`).
    pub max_frame_rate_text: String,
    pub nvidia: NvidiaChoice,
}

impl DxvkSettings {
    pub(crate) fn new(variant: DxvkVariant, config: DxvkConfig, nvidia: NvidiaChoice) -> Self {
        let max_frame_rate_text = if config.max_frame_rate == 0 {
            String::new()
        } else {
            config.max_frame_rate.to_string()
        };
        Self {
            variant,
            config,
            max_frame_rate_text,
            nvidia,
        }
    }

    pub(crate) fn nvidia_matches_hdr_preset(&self) -> bool {
        self.nvidia.present_method == Some(NVIDIA_HDR_METHOD)
            && self.nvidia.present_flags == Some(NVIDIA_HDR_FLAGS)
    }
}

/// Inline per-game DXVK draft held while the DXVK & LAA tab shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DxvkDraft {
    pub game_id: String,
    pub settings: DxvkSettings,
    /// Whether the collapsible "NVIDIA driver for DXVK HDR" section is expanded.
    pub nvidia_open: bool,
}

impl DxvkDraft {
    pub(crate) fn for_game(game_id: &str, state: &DxvkState) -> Self {
        let nvidia_open =
            state.config.hdr || state.variant == DxvkVariant::HdrMod || !state.nvidia.is_original();
        Self {
            game_id: game_id.to_owned(),
            settings: DxvkSettings::new(state.variant, state.config.clone(), state.nvidia),
            nvidia_open,
        }
    }

    /// Whether `dxvk.conf` or NVIDIA HDR driver settings differ from what `mods.json` holds.
    pub(crate) fn is_config_dirty(&self, saved: &DxvkState) -> bool {
        self.settings.config != saved.config || self.settings.nvidia != saved.nvidia
    }

    /// Whether `dxvk.conf` and NVIDIA HDR driver settings are already at their defaults.
    pub(crate) fn is_default_config(&self) -> bool {
        self.settings.config == DxvkConfig::default() && self.settings.nvidia.is_original()
    }

    /// Reverts `dxvk.conf` and NVIDIA HDR edits back to `saved`, keeping the chosen Build pill.
    pub(crate) fn discard_config(&mut self, saved: &DxvkState) {
        let variant = self.settings.variant;
        self.settings = DxvkSettings::new(variant, saved.config.clone(), saved.nvidia);
    }

    /// Applies an edit to the inline draft.
    pub(crate) fn edit(&mut self, edit: DxvkSettingsEdit) {
        match edit {
            DxvkSettingsEdit::ToggleNvidiaSection => {
                self.nvidia_open = !self.nvidia_open;
            }
            DxvkSettingsEdit::ResetDefaults => {
                self.settings.config = DxvkConfig::default();
                self.settings.max_frame_rate_text.clear();
                self.settings.nvidia = NvidiaChoice::default();
            }
            other => {
                if matches!(
                    other,
                    DxvkSettingsEdit::Hdr(true)
                        | DxvkSettingsEdit::Variant(Some(2))
                        | DxvkSettingsEdit::ApplyNvidiaHdrPreset
                ) {
                    self.nvidia_open = true;
                }
                self.settings.edit(other);
            }
        }
    }
}

/// A change in the inline DXVK configuration; `None` (a list losing its selection) changes nothing.
#[derive(Clone)]
pub(crate) enum DxvkSettingsEdit {
    Variant(Option<usize>),
    Hdr(bool),
    MaxFrameRate(String),
    Hud(Option<usize>),
    /// The HDR-mod config picked; `Some(None)` is "None".
    HdrModConfig(Option<Option<String>>),
    /// NVIDIA's Present Method and its flags: item 0 is "Original", then their values.
    PresentMethod(Option<usize>),
    PresentFlags(Option<usize>),
    /// 1-click recommended NVIDIA HDR preset for DXVK.
    ApplyNvidiaHdrPreset,
    /// Both NVIDIA settings back to "Original".
    ResetNvidia,
    /// Expand or collapse the NVIDIA driver section.
    ToggleNvidiaSection,
    /// Reset `dxvk.conf` and NVIDIA settings back to defaults.
    ResetDefaults,
}

/// Warning banner when DXVK NVIDIA HDR settings saved in `mods.json` no longer match the live
/// driver profile (e.g. a driver update reset the profile or an external tool edited/deleted it).
fn dxvk_nvidia_changed_warning(
    profile: &ProfileState,
    changed: &[(u32, Option<u32>)],
) -> Option<El<Message>> {
    if changed.is_empty() {
        return None;
    }
    let message = if profile.profile.is_none() {
        "The NVIDIA driver profile Game Manager set these in is gone: a driver update or another \
         tool deleted it. Save config creates it again with them; Reset to original and Save \
         config forget them."
            .to_owned()
    } else {
        let settings: Vec<String> = changed
            .iter()
            .map(|&(id, _)| {
                let (name, state, label): (_, _, &dyn Fn(u32) -> String) = match id {
                    nvidia::PRESENT_METHOD => (
                        "Vulkan/OpenGL present method",
                        profile.method,
                        &nvidia::method_label,
                    ),
                    _ => ("Present method flags", profile.flags, &nvidia::flags_label),
                };
                let now = match state {
                    SettingState {
                        user_value: Some(value),
                        ..
                    } => label(value),
                    SettingState {
                        value: Some(value), ..
                    } => format!("{} (NVIDIA)", label(value)),
                    _ => "driver default".to_owned(),
                };
                format!("{name} (now {now})")
            })
            .collect();
        format!(
            "These settings no longer match the NVIDIA driver profile (changed by a driver update \
             or another tool): {}. Save config re-applies them; Reset to original and Save config \
             forget them.",
            settings.join(", ")
        )
    };
    Some(callout(g::WARNING, theme::amber(), message, None))
}

/// A driver setting's "Original" item: what was there before Game Manager changed it (`recorded`:
/// the user's value then, `Some(None)` for none), else what is there now.
pub(crate) fn original_label(
    recorded: Option<Option<u32>>,
    now: SettingState,
    label: &dyn Fn(u32) -> String,
) -> String {
    let text = match (recorded, now) {
        (Some(Some(value)), _) => label(value),
        (Some(None), _) => "driver default".to_owned(),
        (
            None,
            SettingState {
                user_value: Some(value),
                ..
            },
        ) => label(value),
        (
            None,
            SettingState {
                value: Some(value), ..
            },
        ) => format!("{} (NVIDIA)", label(value)),
        (None, _) => "driver default".to_owned(),
    };
    format!("Original: {text}")
}

/// The value at a drop-down's `index` among `values`, after "Original" (0, `None`).
fn choice(values: &[(u32, &str)], index: usize) -> Option<u32> {
    index
        .checked_sub(1)
        .and_then(|index| values.get(index))
        .map(|(value, _)| *value)
}

/// The drop-down's index of `value` among `values`, after "Original" (0).
fn choice_index(values: &[(u32, &str)], value: Option<u32>) -> usize {
    value
        .and_then(|value| values.iter().position(|(known, _)| *known == value))
        .map_or(0, |index| index + 1)
}

impl DxvkSettings {
    pub(crate) fn edit(&mut self, edit: DxvkSettingsEdit) {
        match edit {
            DxvkSettingsEdit::Variant(Some(index)) => {
                if let Some(&variant) = DxvkVariant::ALL.get(index) {
                    self.variant = variant;
                }
            }
            DxvkSettingsEdit::Hdr(on) => self.config.hdr = on,
            DxvkSettingsEdit::MaxFrameRate(text) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    self.max_frame_rate_text.clear();
                    self.config.max_frame_rate = 0;
                } else if trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
                    // DXVK takes whole frames a second: digits only, so the box shows what is
                    // saved (a decimal point or an exponent would be rounded away).
                    let value = trimmed.parse::<u32>().unwrap_or(u32::MAX);
                    let clamped = value.min(MAX_FRAME_RATE);
                    self.config.max_frame_rate = clamped;
                    self.max_frame_rate_text = if value > MAX_FRAME_RATE {
                        clamped.to_string()
                    } else {
                        trimmed.to_owned()
                    };
                }
            }
            DxvkSettingsEdit::Hud(Some(index)) => {
                if let Some(&hud) = Hud::ALL.get(index) {
                    self.config.hud = hud;
                }
            }
            DxvkSettingsEdit::HdrModConfig(Some(config)) => self.config.hdr_mod_config = config,
            DxvkSettingsEdit::PresentMethod(Some(index)) => {
                self.nvidia.present_method = choice(&PRESENT_METHODS, index);
            }
            DxvkSettingsEdit::PresentFlags(Some(index)) => {
                self.nvidia.present_flags = choice(&PRESENT_FLAG_VALUES, index);
            }
            DxvkSettingsEdit::ApplyNvidiaHdrPreset => {
                self.nvidia.present_method = Some(NVIDIA_HDR_METHOD);
                self.nvidia.present_flags = Some(NVIDIA_HDR_FLAGS);
            }
            DxvkSettingsEdit::ResetNvidia => self.nvidia = NvidiaChoice::default(),
            DxvkSettingsEdit::ToggleNvidiaSection | DxvkSettingsEdit::ResetDefaults => {}
            _ => {}
        }
    }
}

impl GameManager {
    /// The API mods (DXVK, ReShade) are installed for: the one chosen in Game settings, else the
    /// one detected when exactly one was found.
    pub(crate) fn mod_api(&self, game: &Game) -> Option<GraphicsApi> {
        game.edits
            .as_ref()
            .and_then(|edits| edits.graphics_api)
            .or_else(|| match self.graphics.get(&game.id) {
                Some(Some(info)) if info.apis.len() == 1 => info.apis.first().copied(),
                _ => None,
            })
    }

    /// The DXVK draft for `game`, or a fresh view of what `mods.json` holds.
    pub(crate) fn dxvk_draft_for(&self, game: &Game) -> DxvkDraft {
        if let Some(draft) = self
            .dxvk_draft
            .as_ref()
            .filter(|draft| draft.game_id == game.id)
        {
            draft.clone()
        } else {
            let saved = self.mods.dxvk(&game.id).cloned().unwrap_or_default();
            DxvkDraft::for_game(&game.id, &saved)
        }
    }

    /// The inline ReShade build currently picked for `game`.
    pub(crate) fn effective_reshade_variant(&self, game: &Game) -> ReshadeVariant {
        if let Some((_, variant)) = self
            .reshade_variant
            .as_ref()
            .filter(|(id, _)| *id == game.id)
        {
            *variant
        } else {
            self.mods
                .reshade(&game.id)
                .map_or(ReshadeVariant::default(), |state| state.variant)
        }
    }

    /// Keeps the inline DXVK draft and NVIDIA driver profile read synced whenever the DXVK & LAA
    /// tab shows a game.
    pub(crate) fn sync_dxvk_tab(&mut self, context: &Ctx<Message>) {
        if self.page != Page::Game || self.tab != GameTab::Mods {
            return;
        }
        let Some(game) = self.selected_game().cloned() else {
            return;
        };
        if self
            .dxvk_draft
            .as_ref()
            .is_some_and(|draft| draft.game_id == game.id)
        {
            return;
        }
        let saved = self.mods.dxvk(&game.id).cloned().unwrap_or_default();
        self.dxvk_draft = Some(DxvkDraft::for_game(&game.id, &saved));
        self.reload_dxvk_nvidia_profile(&game, context);
        // A list that failed while offline is retried when returning to the tab.
        if matches!(self.hdr_mod_configs.get(), Some(Err(_))) {
            self.hdr_mod_configs.clear();
        }
    }

    /// Starts a fresh background read of `game`'s NVIDIA driver profile for the DXVK & LAA tab,
    /// clearing any previous profile first (used when entering a game or after a save job).
    pub(crate) fn reload_dxvk_nvidia_profile(&mut self, game: &Game, context: &Ctx<Message>) {
        self.nvidia_profile = None;
        self.refresh_dxvk_nvidia_profile(game, context);
    }

    /// Re-reads `game`'s NVIDIA driver profile in the background without clearing the current
    /// view, so returning from an external tool or rescanning picks up driver changes cleanly.
    pub(crate) fn refresh_dxvk_nvidia_profile(&mut self, game: &Game, context: &Ctx<Message>) {
        self.nvidia_profile_gen += 1;
        let generation = self.nvidia_profile_gen;
        if let Some(exe) = game.program.as_deref().and_then(Path::file_name) {
            let exe = exe.to_string_lossy().into_owned();
            let id = game.id.clone();
            context.spawn_background(move || {
                let read = gm_core::nvidia::read(&exe).map_err(|e| e.to_string());
                Message::NvidiaLoaded(generation, id, read)
            });
        } else {
            self.nvidia_profile = None;
        }
    }

    /// The live NVIDIA driver profile read for the active DXVK & LAA tab, once loaded.
    fn dxvk_nvidia_profile(&self) -> Option<&ProfileState> {
        match &self.nvidia_profile {
            Some(Ok(Some(profile))) => Some(profile),
            _ => None,
        }
    }

    /// DXVK NVIDIA settings saved in `mods.json` that the live driver profile no longer holds
    /// (cleared or altered by a driver update or an external tool, or profile deleted). Empty
    /// while the profile is not loaded for `game` or when the driver matches `mods.json`.
    pub(crate) fn dxvk_nvidia_changed_elsewhere(&self, game: &Game) -> Vec<(u32, Option<u32>)> {
        if self.page != Page::Game
            || self.tab != GameTab::Mods
            || self.selected.as_deref() != Some(game.id.as_str())
        {
            return Vec::new();
        }
        let Some(profile) = self.dxvk_nvidia_profile() else {
            return Vec::new();
        };
        let Some(saved) = self.mods.dxvk(&game.id) else {
            return Vec::new();
        };
        profile.changed_elsewhere(saved.nvidia)
    }

    /// Lists HDR-mod's configs in the background, once, while the DXVK & LAA tab selects HDR-mod.
    pub(crate) fn request_hdr_mod_configs(&mut self, context: &Ctx<Message>) {
        let shown = self.page == Page::Game
            && self.tab == GameTab::Mods
            && self.selected_game().is_some_and(|game| {
                self.dxvk_draft_for(game).settings.variant == DxvkVariant::HdrMod
            });
        if !shown {
            return;
        }
        let Some(generation) = self.hdr_mod_configs.begin() else {
            return;
        };
        context.spawn_background(move || {
            Message::HdrModConfigsLoaded(
                generation,
                dxvk::hdr_mod_configs().map_err(|e| e.to_string()),
            )
        });
    }

    /// Reads the selected 32-bit game's LAA status in the background, once (it is read again after
    /// a scan, a mod job or `mods.json` loading, which clear it).
    pub(crate) fn request_laa(&mut self, context: &Ctx<Message>) {
        let Some(game) = self.selected_game() else {
            return;
        };
        if game.arch != Some(Arch::X86) || !self.laa.needs_fetch(&game.id) {
            return;
        }
        let game = game.clone();
        let Some(generation) = self.laa.begin(game.id.clone()) else {
            return;
        };
        let mods = self.mods.clone();
        context.spawn_background(move || {
            let status = gm_core::mods::laa::status(&game, &mods).map_err(|e| e.to_string());
            Message::LaaLoaded(generation, game.id, status)
        });
    }

    /// Reads what the selected game's ReShade row and graphics line need from the disk (DXVK in
    /// its folder, the Vulkan layer) in the background, once (it is read again after a scan, a mod
    /// job or `mods.json` loading, which clear it).
    pub(crate) fn request_reshade(&mut self, context: &Ctx<Message>) {
        let Some(id) = self.selected.as_deref() else {
            return;
        };
        if !self.reshade.needs_fetch(id) {
            return;
        }
        let Some(game) = self.selected_game().cloned() else {
            return;
        };
        let Some(generation) = self.reshade.begin(game.id.clone()) else {
            return;
        };
        let mods = self.mods.clone();
        context.spawn_background(move || {
            let status = reshade::status(&game, &mods);
            Message::ReshadeLoaded(generation, game.id, status)
        });
    }

    /// Any dialog is open: one at a time.
    pub(crate) fn dialog_open(&self) -> bool {
        self.my_pc.trial.is_some() || self.modal.is_some() || self.artwork.is_open()
    }

    /// Any work that the mod buttons wait for.
    pub(crate) fn mods_busy(&self) -> bool {
        self.mod_job.is_some() || self.dialog_open() || self.scanning || self.saving || self.picking
    }

    /// Activity indicator for the ReShade tab: amber when an update or DXVK mode mismatch needs
    /// attention, accent dot when installed.
    pub(crate) fn reshade_tab_badge(&self, game: &Game) -> TabBadge {
        let Some(state) = self.mods.reshade(&game.id) else {
            return TabBadge::None;
        };
        let Some(installed) = state.installed.as_ref() else {
            return if state.layer.is_some() {
                TabBadge::Active
            } else {
                TabBadge::None
            };
        };
        let update = self
            .mod_update(Line::of_reshade(state), &installed.version)
            .is_some();
        let on_layer = state.layer.is_some();
        let dxvk_present = self.reshade.get(&game.id).map_or_else(
            || {
                self.mods
                    .dxvk(&game.id)
                    .is_some_and(|dxvk| dxvk.installed.is_some())
            },
            |status| status.dxvk,
        );
        let mismatch = matches!(
            reshade::target(game, self.mod_api(game), dxvk_present),
            Ok(target) if on_layer != (target.mode == Mode::Layer)
        );
        if update || mismatch {
            TabBadge::Attention
        } else {
            TabBadge::Active
        }
    }

    /// Activity indicator for the DXVK & LAA tab: amber when a DXVK update is available or LAA was
    /// overwritten by a game update, accent dot when DXVK is installed or LAA is patched.
    pub(crate) fn mods_tab_badge(&self, game: &Game) -> TabBadge {
        let dxvk_state = self.mods.dxvk(&game.id);
        let dxvk_installed = dxvk_state.and_then(|state| state.installed.as_ref());
        let dxvk_update = dxvk_installed.is_some_and(|installed| {
            self.mod_update(dxvk_state.and_then(Line::of_dxvk), &installed.version)
                .is_some()
        });
        let laa_status = self
            .laa
            .get(&game.id)
            .and_then(|res| res.as_ref().ok())
            .map(|laa| laa.status);
        let nvidia_drifted = !self.dxvk_nvidia_changed_elsewhere(game).is_empty();
        if dxvk_update || laa_status == Some(LaaStatus::Updated) || nvidia_drifted {
            TabBadge::Attention
        } else if dxvk_installed.is_some()
            || laa_status == Some(LaaStatus::Patched)
            || self.mods.laa(&game.id).is_some()
        {
            TabBadge::Active
        } else {
            TabBadge::None
        }
    }
}

/// `path` inside the install folder when it can be shown that way ("bin\x64").
pub(crate) fn shown_path(game: &Game, path: &Path) -> String {
    let shown = game
        .install_dir
        .as_deref()
        .and_then(|dir| path.strip_prefix(dir).ok())
        .filter(|relative| !relative.as_os_str().is_empty());
    match shown {
        Some(relative) => relative.display().to_string(),
        None if game.install_dir.as_deref() == Some(path) => "the install folder".to_owned(),
        None => path.display().to_string(),
    }
}

/// What a mod's card shows.
pub(crate) struct ModCard {
    pub icon: &'static str,
    pub tint: ColorF,
    pub title: &'static str,
    /// The installed version (a link) or a status.
    pub status: El<Message>,
    /// Its actions, Info last (`widgets::card_header_with`).
    pub actions: Vec<El<Message>>,
    pub hint: String,
    /// The hint says what is being looked up ("Checking the game's folder…"): shown working.
    pub looking: bool,
}

/// A mod's card: its header (icon, name, status, actions at the right), and the hint below.
pub(crate) fn mod_card(card_spec: ModCard) -> El<Message> {
    let below = if card_spec.looking {
        working(card_spec.hint)
    } else {
        hint(card_spec.hint)
    };
    card([
        card_header_with(
            card_spec.icon,
            card_spec.tint,
            card_spec.title,
            Some(card_spec.status),
            card_spec.actions,
        ),
        below,
    ])
}

/// The installed version as a link to its download page, or a muted status chip.
fn version_link(mod_name: &str, installed: Option<(&str, &str)>) -> El<Message> {
    match installed {
        Some((version, page)) => link(version.to_owned(), Message::OpenModPage(page.to_owned()))
            .name(format!("{mod_name} {version}"))
            .tooltip(format!(
                "Open the page {mod_name} {version} was downloaded from"
            )),
        None => chip("Not installed", theme::slate()),
    }
}

impl GameManager {
    /// The selected game's installed ReShade or DXVK line, while its tab shows.
    fn shown_mod_line(&self) -> Option<Line> {
        if self.page != Page::Game {
            return None;
        }
        let id = self.selected.as_deref()?;
        match self.tab {
            GameTab::Reshade => Line::of_reshade(self.mods.reshade(id)?),
            GameTab::Mods => Line::of_dxvk(self.mods.dxvk(id)?),
            _ => None,
        }
    }

    /// The latest build of the mod tab's installed line, asked for in the background once (the
    /// core keeps it a day), for its update notice.
    pub(crate) fn request_mod_updates(&mut self, context: &Ctx<Message>) {
        let Some(line) = self.shown_mod_line() else {
            return;
        };
        let Some(generation) = self.mod_latest.begin(line) else {
            return;
        };
        context.spawn_background(move || {
            Message::ModLatest(generation, line, updates::latest(line).ok().flatten())
        });
    }

    /// A newer build of an installed mod's line, when one is known: its version.
    pub(crate) fn mod_update(&self, line: Option<Line>, installed: &str) -> Option<&str> {
        let line = line?;
        let latest = self.mod_latest.get(&line)?.as_ref()?;
        updates::newer(line, installed, &latest.version).then_some(latest.version.as_str())
    }

    /// Whether a job on this game's `kind` of mod is running.
    fn working_on(&self, game: &Game, kind: ModKind) -> bool {
        self.mod_job
            .as_ref()
            .is_some_and(|(id, job)| *id == game.id && *job == kind)
    }

    /// The ReShade tab: pinned Status & Build card, `[ Shaders | Add-ons ]` + Scope bar, and the
    /// active sub-view below.
    pub(crate) fn reshade_tab(&self, game: &Game) -> El<Message> {
        let view = self.reshade_view;
        let (shader_count, addon_count) = self.reshade_subview_counts(game);
        let shaders_label = match shader_count {
            Some(count) => format!("Shaders ({count})"),
            None => "Shaders".to_owned(),
        };
        let addons_label = match addon_count {
            Some(count) => format!("Add-ons ({count})"),
            None => "Add-ons".to_owned(),
        };
        let views = segmented(vec![
            (
                shaders_label,
                view == ReshadeView::Shaders,
                Message::ReshadeView(ReshadeView::Shaders),
            ),
            (
                addons_label,
                view == ReshadeView::Addons,
                Message::ReshadeView(ReshadeView::Addons),
            ),
        ]);
        let mut bar_items = vec![views, spacer()];
        if let Some(scope) = self.reshade_scope_toggle() {
            bar_items.push(scope);
        }
        let subview_bar = row(bar_items).gap(theme::space::M);

        let body = self.reshade_page(game).unwrap_or_else(|| {
            working(
                if matches!(self.mod_job, Some((_, ModKind::Deploy)))
                    || self.queued_deploy.is_some()
                {
                    "Deploying…"
                } else {
                    "Opening…"
                },
            )
        });
        col([self.reshade_card(game), subview_bar, body]).gap(theme::space::L)
    }

    /// Pinned ReShade Status & Build card shown at the top of the ReShade tab.
    fn reshade_card(&self, game: &Game) -> El<Message> {
        let state = self.mods.reshade(&game.id);
        let installed = state.and_then(|state| state.installed.as_ref());
        let on_layer = state.is_some_and(|state| state.layer.is_some());
        let selected_variant = self.effective_reshade_variant(game);
        let installed_variant = state
            .and_then(|s| s.built)
            .or_else(|| state.map(|s| s.variant));
        let working_now = self.working_on(game, ModKind::Reshade);
        let busy = self.mods_busy();
        let status = self.reshade.get(&game.id);
        let api = self.mod_api(game);
        let target = status.map(|status| reshade::target(game, api, status.dxvk));
        let update = installed.and_then(|installed| {
            self.mod_update(state.and_then(Line::of_reshade), &installed.version)
        });

        let primary_label = match (installed, installed_variant, update) {
            (Some(_), Some(built), _) if built != selected_variant => {
                format!("Switch to {}", selected_variant.name())
            }
            (Some(_), _, Some(ver)) => format!("Update to {ver}"),
            (Some(_), _, None) => "Reinstall".to_owned(),
            (None, _, _) if selected_variant != ReshadeVariant::Stable => {
                format!("Install {}", selected_variant.name())
            }
            (None, _, _) => "Install".to_owned(),
        };
        let install = if working_now {
            working_button()
        } else {
            busy_width(accent_button(primary_label.clone()))
                .enabled(!busy && matches!(target, Some(Ok(_))))
                .name(format!("{primary_label} ReShade"))
                .on_click(Message::InstallReshade)
        };
        let mut actions = vec![install];
        if installed.is_some() {
            actions.push(
                folder_button("Open folder")
                    .enabled(!busy)
                    .tooltip("Open the folder where ReShade is installed")
                    .on_click(Message::OpenReshadeFolder),
            );
        }
        actions.push(
            remove_button("Uninstall ReShade")
                .enabled(!busy && (installed.is_some() || on_layer))
                .on_click(Message::AskFirst(Confirm {
                    title: format!("Uninstall ReShade from {}?", game.name),
                    text: "ReShade's DLL goes and the game's own comes back, or the game leaves \
                           the Vulkan layer's list. ReShade.ini, ReShadePreset.ini, ReShade.log \
                           and the reshade-shaders folder are deleted too, with any changes made \
                           in ReShade's overlay."
                        .to_owned(),
                    action: "Uninstall",
                    then: Box::new(Message::UninstallReshade(game.id.clone())),
                })),
        );
        actions.push(
            icon_button(g::INFO, "ReShade information")
                .enabled(!self.dialog_open())
                .on_click(Message::ShowReshadeInfo),
        );

        let mut status_parts = vec![version_link(
            "ReShade",
            installed.map(|installed| (installed.version.as_str(), installed.page.as_str())),
        )];
        if installed.is_some() {
            let mode_label = match state.and_then(|s| s.dll()) {
                Some(dll) => format!("Active · {dll}"),
                None if on_layer => {
                    let apps = status.map_or(0, |s| s.layer.programs());
                    if apps > 0 {
                        format!("Vulkan layer · {apps} games")
                    } else {
                        "Vulkan layer".to_owned()
                    }
                }
                None => "Active".to_owned(),
            };
            status_parts.push(chip(mode_label, theme::green()));
        }
        if let Some(ver) = update {
            status_parts.push(chip(format!("Update: {ver}"), theme::green()));
        }

        let build_pills = segmented(
            ReshadeVariant::ALL
                .iter()
                .enumerate()
                .map(|(i, &variant)| {
                    (
                        variant.name(),
                        variant == selected_variant,
                        Message::ReshadeVariantChosen(Some(i)),
                    )
                })
                .collect(),
        );
        let build_row = setting_row("Build", selected_variant.label(), Some(build_pills));

        let mut rows = vec![
            card_header_with(
                g::BRUSH,
                theme::pink(),
                "ReShade",
                Some(row(status_parts).gap(theme::space::S)),
                actions,
            ),
            divider(),
            build_row,
        ];

        // Concise target or progress line.
        if working_now {
            rows.push(working(
                "Working… Windows asks for administrator rights when the game's folder or \
                 ReShade's Vulkan layer needs them.",
            ));
        } else {
            match (installed, &target) {
                (_, None) => rows.push(working("Checking the game's folder…")),
                (Some(installed), Some(_)) => {
                    let how = match state.and_then(|s| s.dll()) {
                        Some(dll) => format!("{dll} in {}", shown_path(game, &installed.folder)),
                        None if on_layer => {
                            let apps = status.map_or(0, |s| s.layer.programs());
                            format!(
                                "Vulkan layer ({apps} shared) · effects in {}",
                                shown_path(game, &installed.folder)
                            )
                        }
                        None => shown_path(game, &installed.folder),
                    };
                    rows.push(hint(format!("Target: {how}")));
                }
                (None, Some(Ok(target))) => {
                    let summary = match target.mode {
                        Mode::Dll(dll) => format!(
                            "{dll} in {} · {}",
                            shown_path(game, &target.folder),
                            if target.is_64_bit { "64-bit" } else { "32-bit" }
                        ),
                        Mode::Layer => {
                            let apps = status.map_or(0, |s| s.layer.programs());
                            let via = if status.is_some_and(|s| s.dxvk) {
                                " (via DXVK)"
                            } else {
                                ""
                            };
                            format!(
                                "Vulkan layer{via} ({apps} programs currently listed) · effects in {}",
                                shown_path(game, &target.folder)
                            )
                        }
                    };
                    rows.push(hint(format!("Target: {summary}")));
                }
                (None, Some(Err(reshade::Blocked::NoApi)))
                    if !self.graphics.contains_key(&game.id) =>
                {
                    rows.push(working("Checking the game's graphics APIs…"));
                }
                (None, Some(Err(blocked))) => {
                    let mut line = vec![hint(blocked.to_string()).fill_width()];
                    if matches!(blocked, reshade::Blocked::NoApi) {
                        line.push(
                            button("Set API in Overview").on_click(Message::Tab(GameTab::Overview)),
                        );
                    }
                    rows.push(row(line).gap(theme::space::M));
                }
            }
        }

        // Mode mismatch callout when DXVK was added or removed after ReShade was installed.
        if !working_now
            && installed.is_some()
            && let Some(Ok(target)) = &target
        {
            if !on_layer && target.mode == Mode::Layer {
                rows.push(callout(
                    g::WARNING,
                    theme::amber(),
                    "DXVK is installed on this game. Migrate ReShade to its Vulkan layer so both \
                     work together without DLL conflicts.",
                    Some(
                        accent_button("Migrate to Vulkan layer")
                            .enabled(!busy)
                            .on_click(Message::InstallReshade),
                    ),
                ));
            } else if on_layer && target.mode != Mode::Layer {
                rows.push(callout(
                    g::WARNING,
                    theme::amber(),
                    "DXVK is no longer installed. Switch ReShade back to DLL mode for this game.",
                    Some(
                        accent_button("Switch to DLL mode")
                            .enabled(!busy)
                            .on_click(Message::InstallReshade),
                    ),
                ));
            }
        }

        card(rows)
    }

    /// The DXVK & LAA tab: DXVK Status & Build card, inline DXVK configuration card, and LAA card
    /// for 32-bit games.
    pub(crate) fn mods_tab(&self, game: &Game) -> El<Message> {
        let mut cards = vec![self.dxvk_card(game)];
        cards.extend(self.dxvk_config_card(game));
        cards.extend(self.laa_card(game));
        col(cards).gap(theme::space::L)
    }

    /// LAA's card for a 32-bit game: status chip, Enable/Restore actions, compact `?` Info, and
    /// an inline Steam DRM caution callout when relevant.
    fn laa_card(&self, game: &Game) -> Option<El<Message>> {
        if game.arch != Some(Arch::X86) {
            return None;
        }
        let working_now = self.working_on(game, ModKind::Laa);
        let busy = self.mods_busy();
        let laa = self.laa.get(&game.id);
        let status = match laa {
            Some(Ok(laa)) => Some(laa.status),
            _ => None,
        };
        let (status_el, hint_text) = match laa {
            None => (
                text("Checking…").color(theme::text_secondary()),
                "Reading the game's program…".to_owned(),
            ),
            Some(Err(error)) => (chip("Unknown", theme::slate()), error.clone()),
            Some(Ok(laa)) => {
                let exe = &laa.exe;
                match laa.status {
                    LaaStatus::Off => (
                        chip("Off · 2 GB", theme::slate()),
                        format!(
                            "Patches {exe} so the game can address up to 4 GB of memory instead of \
                             2 GB; the original is kept as {exe}.gm-backup."
                        ),
                    ),
                    LaaStatus::Patched => (
                        chip("Patched · 4 GB", theme::green()),
                        format!("{exe} is patched for 4 GB memory addressing."),
                    ),
                    LaaStatus::OnByDeveloper => (
                        chip("Native · 4 GB", theme::blue()),
                        format!("{exe} is already Large Address Aware by its developer."),
                    ),
                    LaaStatus::Updated => (
                        chip("Overwritten by update", theme::amber()),
                        format!(
                            "{exe} changed since it was patched (likely a game update): enable \
                             LAA again or restore to clean up the old backup."
                        ),
                    ),
                }
            }
        };
        let can_enable = matches!(status, Some(LaaStatus::Off | LaaStatus::Updated));
        let can_restore = matches!(status, Some(LaaStatus::Patched | LaaStatus::Updated));
        let enable = if working_now {
            working_button()
        } else {
            let button_label = if can_enable || status.is_none() {
                "Enable LAA"
            } else {
                "LAA enabled"
            };
            busy_width(accent_button(button_label))
                .enabled(!busy && can_enable)
                .on_click(Message::EnableLaa)
        };
        let mut actions = vec![enable];
        if can_restore {
            actions.push(
                button("Restore original")
                    .enabled(!busy)
                    .name("Put the original program back")
                    .on_click(Message::RestoreLaa),
            );
        }
        actions.push(
            icon_button(g::INFO, "LAA information")
                .enabled(!self.dialog_open())
                .on_click(Message::ShowLaaInfo),
        );

        let below = if working_now {
            working(
                "Working… Windows asks for administrator rights when the game's folder needs them.",
            )
        } else if laa.is_none() {
            working(hint_text)
        } else {
            hint(hint_text)
        };
        let mut rows = vec![
            card_header_with(
                g::CHIP,
                theme::cyan(),
                "Large Address Aware",
                Some(status_el),
                actions,
            ),
            below,
        ];
        if let Some(Ok(laa)) = laa
            && laa.steam_drm
            && laa.status != LaaStatus::OnByDeveloper
        {
            rows.push(callout(
                g::WARNING,
                theme::amber(),
                format!(
                    "{} uses Steam's DRM wrapper: a patched executable may fail to launch. \
                     Restore original puts the game's original file back.",
                    laa.exe
                ),
                None,
            ));
        }
        Some(card(rows))
    }

    /// DXVK Card 1 — Status, Build pills, quick `dxvk.conf` folder access, and ReShade conflict
    /// 1-click Vulkan migration banner.
    fn dxvk_card(&self, game: &Game) -> El<Message> {
        let state = self.mods.dxvk(&game.id);
        let installed = state.and_then(|state| state.installed.as_ref());
        let saved_variant = state.map_or(DxvkVariant::default(), |state| state.variant);
        let draft = self.dxvk_draft_for(game);
        let selected_variant = draft.settings.variant;
        let working_now = self.working_on(game, ModKind::Dxvk);
        let busy = self.mods_busy();
        let api = self.mod_api(game);
        let target = dxvk::target(game, api);
        // ReShade installed as one of DXVK's DLLs is in the way.
        let reshade_dll = target
            .as_ref()
            .ok()
            .and_then(|target| dxvk::reshade_dll(&self.mods, &game.id, target));
        let update = installed.and_then(|installed| {
            self.mod_update(state.and_then(Line::of_dxvk), &installed.version)
        });

        let primary_label = match (installed, update) {
            (Some(_), _) if selected_variant != saved_variant => {
                format!("Switch to {}", selected_variant.name())
            }
            (Some(_), Some(ver)) => format!("Update to {ver}"),
            (Some(_), None) => "Reinstall".to_owned(),
            (None, _) if selected_variant != DxvkVariant::Stable => {
                format!("Install {}", selected_variant.name())
            }
            (None, _) => "Install".to_owned(),
        };
        let install = if working_now {
            working_button()
        } else {
            busy_width(accent_button(primary_label.clone()))
                .enabled(!busy && target.is_ok() && reshade_dll.is_none())
                .name(format!("{primary_label} DXVK"))
                .on_click(Message::InstallDxvk)
        };
        let mut actions = vec![install];
        if let Some(installed) = installed {
            let has_conf = installed
                .files
                .iter()
                .any(|f| f.name.eq_ignore_ascii_case("dxvk.conf"));
            let open_label = if has_conf {
                "Open dxvk.conf"
            } else {
                "Open folder"
            };
            actions.push(
                icon_text_button(if has_conf { g::DOCUMENT } else { g::FOLDER }, open_label)
                    .enabled(!busy)
                    .tooltip("Open the folder containing DXVK and dxvk.conf")
                    .on_click(Message::OpenDxvkConfig),
            );
        }
        actions.push(
            remove_button("Uninstall DXVK")
                .enabled(!busy && installed.is_some())
                .on_click(Message::AskFirst(Confirm {
                    title: format!("Uninstall DXVK from {}?", game.name),
                    text: "DXVK's DLLs and its dxvk.conf go, and the game's own files come back."
                        .to_owned(),
                    action: "Uninstall",
                    then: Box::new(Message::UninstallDxvk(game.id.clone())),
                })),
        );
        actions.push(
            icon_button(g::INFO, "DXVK information")
                .enabled(!self.dialog_open())
                .on_click(Message::ShowDxvkInfo),
        );

        let mut status_parts = vec![version_link(
            "DXVK",
            installed.map(|installed| (installed.version.as_str(), installed.page.as_str())),
        )];
        if let Some(installed) = installed {
            let dlls: Vec<&str> = installed
                .files
                .iter()
                .map(|file| file.name.as_str())
                .filter(|name| !name.eq_ignore_ascii_case("dxvk.conf"))
                .collect();
            let active_label = if dlls.is_empty() {
                "Active".to_owned()
            } else {
                format!("Active · {}", dlls.join(", "))
            };
            status_parts.push(chip(active_label, theme::green()));
        }
        if let Some(ver) = update {
            status_parts.push(chip(format!("Update: {ver}"), theme::green()));
        }

        let build_pills = segmented(
            DxvkVariant::ALL
                .iter()
                .enumerate()
                .map(|(i, &variant)| {
                    (
                        variant.name(),
                        variant == selected_variant,
                        Message::DxvkSettingsEdited(DxvkSettingsEdit::Variant(Some(i))),
                    )
                })
                .collect(),
        );
        let build_row = setting_row("Build", selected_variant.label(), Some(build_pills));

        let mut rows = vec![
            card_header_with(
                g::WRENCH,
                theme::orange(),
                "DXVK",
                Some(row(status_parts).gap(theme::space::S)),
                actions,
            ),
            divider(),
            build_row,
        ];

        let with_config = draft
            .settings
            .config
            .hdr_mod_config
            .as_deref()
            .filter(|_| selected_variant == DxvkVariant::HdrMod)
            .map_or_default(|name| format!(" · preset {}", dxvk::config_label(name)));
        if working_now {
            rows.push(working(
                "Working… Windows asks for administrator rights when the game's folder needs them.",
            ));
        } else {
            match (installed, &target) {
                (Some(installed), _) => {
                    rows.push(hint(format!(
                        "Target: {} in {}{with_config}",
                        installed
                            .files
                            .iter()
                            .map(|file| file.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                        shown_path(game, &installed.folder),
                    )));
                }
                (None, Ok(target)) => {
                    rows.push(hint(format!(
                        "Target: {} in {}{with_config}",
                        target.summary(),
                        shown_path(game, &target.folder),
                    )));
                }
                (None, Err(Blocked::NoApi)) if !self.graphics.contains_key(&game.id) => {
                    rows.push(working("Checking the game's graphics APIs…"));
                }
                (None, Err(blocked)) => {
                    let mut line = vec![hint(blocked.to_string()).fill_width()];
                    if matches!(blocked, Blocked::NoApi | Blocked::Unsupported(_)) {
                        line.push(
                            button("Set API in Overview").on_click(Message::Tab(GameTab::Overview)),
                        );
                    }
                    rows.push(row(line).gap(theme::space::M));
                }
            }
        }

        if !working_now
            && installed.is_none()
            && let Some(dll) = &reshade_dll
        {
            let can_migrate = reshade::target(game, api, true).is_ok();
            let action = can_migrate.then(|| {
                accent_button("Install DXVK & move ReShade to Vulkan layer")
                    .enabled(!busy)
                    .on_click(Message::MigrateDxvkAndReshade)
            });
            rows.push(callout(
                g::WARNING,
                theme::amber(),
                format!(
                    "ReShade is currently installed as {dll}. DXVK can install alongside it by \
                     moving ReShade to its Vulkan layer while keeping your presets and shaders."
                ),
                action,
            ));
        }

        card(rows)
    }

    /// DXVK Card 2 — Inline `dxvk.conf` configuration + collapsible NVIDIA HDR section +
    /// unified Save config / Discard bar. Omitted on DX12/Vulkan/OpenGL games when DXVK is not
    /// installed so unsupported games stay uncluttered.
    fn dxvk_config_card(&self, game: &Game) -> Option<El<Message>> {
        let saved = self.mods.dxvk(&game.id).cloned().unwrap_or_default();
        let installed = saved.installed.is_some();
        let target_ok = dxvk::target(game, self.mod_api(game)).is_ok();
        if !installed && !target_ok {
            return None;
        }
        let draft = self.dxvk_draft_for(game);
        let settings = &draft.settings;
        let dirty = draft.is_config_dirty(&saved);
        let nvidia_drifted = !self.dxvk_nvidia_changed_elsewhere(game).is_empty();
        let is_default = draft.is_default_config();
        let working_now = self.working_on(game, ModKind::Dxvk);
        let busy = self.mods_busy();
        let edited = Message::DxvkSettingsEdited;

        let mut rows = vec![card_header(
            g::SETTINGS,
            theme::orange(),
            "DXVK configuration",
            "Written to dxvk.conf next to the game's program when DXVK is installed.",
        )];
        if settings.variant == DxvkVariant::HdrMod {
            rows.push(self.hdr_mod_config_picker(&game.id, settings));
        }
        rows.push(setting_row(
            "HDR output",
            "Enable dxgi.enableHDR for games that support HDR.",
            Some(switch(
                "HDR output",
                settings.config.hdr,
                edited(DxvkSettingsEdit::Hdr(!settings.config.hdr)),
            )),
        ));
        let hud = Hud::ALL.iter().position(|&hud| hud == settings.config.hud);
        let huds = Hud::ALL.map(|hud| hud.label().to_owned()).to_vec();
        rows.push(setting_row(
            "HUD overlay",
            "What DXVK draws over the game.",
            Some(
                dropdown("dxvk:hud", huds, hud, move |i| {
                    edited(DxvkSettingsEdit::Hud(Some(i)))
                })
                .name("HUD overlay")
                .width(theme::SETTING_CONTROL_WIDTH),
            ),
        ));
        rows.push(setting_row(
            "Frame-rate limit",
            "Whole frames per second (0 or empty = unlimited).",
            Some(
                text_box(
                    "dxvk:fps",
                    settings.max_frame_rate_text.clone(),
                    "Unlimited",
                    "Frame-rate limit",
                    move |value| edited(DxvkSettingsEdit::MaxFrameRate(value)),
                )
                .width(theme::SETTING_CONTROL_WIDTH),
            ),
        ));
        if let Some(nvidia) = self.nvidia_section(game, &draft) {
            rows.push(divider());
            rows.push(nvidia);
        }
        rows.push(divider());

        let save = if working_now {
            working_button()
        } else {
            busy_width(accent_button("Save config"))
                .enabled(!busy && (dirty || nvidia_drifted))
                .name("Save DXVK configuration")
                .tooltip(if !dirty && nvidia_drifted {
                    "Re-apply these NVIDIA driver settings to the game's driver profile"
                } else {
                    "Save DXVK configuration and update dxvk.conf and NVIDIA driver settings"
                })
                .on_click(Message::SaveDxvkConfig)
        };
        let status_note = if dirty {
            chip("Unsaved changes", theme::amber())
        } else if nvidia_drifted {
            chip("Driver out of sync", theme::amber())
        } else {
            hint("Saved")
        };
        rows.push(
            row([
                icon_text_button(g::RESET, "Reset defaults")
                    .enabled(!busy && !is_default)
                    .name("Reset DXVK configuration to defaults")
                    .on_click(edited(DxvkSettingsEdit::ResetDefaults)),
                status_note,
                spacer(),
                save,
                busy_width(button("Discard"))
                    .enabled(!busy && dirty)
                    .name("Discard DXVK configuration changes")
                    .on_click(Message::DiscardDxvkConfig),
            ])
            .gap(theme::space::S),
        );
        Some(card(rows))
    }

    /// Collapsible NVIDIA driver settings for DXVK HDR (`fold_header` + 1-click HDR preset).
    /// Omitted when no NVIDIA driver is present.
    fn nvidia_section(&self, game: &Game, draft: &DxvkDraft) -> Option<El<Message>> {
        let exe = game
            .program
            .as_deref()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned());
        if matches!(&self.nvidia_profile, Some(Ok(None))) {
            return None;
        }
        let saved = self.mods.dxvk(&game.id).cloned().unwrap_or_default();
        let original = saved.nvidia_original.as_ref();
        let settings = &draft.settings;
        let loaded_profile = self.dxvk_nvidia_profile();
        let changed =
            loaded_profile.map_or_default(|profile| profile.changed_elsewhere(saved.nvidia));
        let detail = match loaded_profile {
            Some(_) if !changed.is_empty() && settings.nvidia == saved.nvidia => {
                let label = if changed.iter().all(|(_, now)| now.is_none()) {
                    "Not active in driver"
                } else {
                    "Changed in driver"
                };
                Some(chip(label, theme::amber()))
            }
            Some(_) if settings.nvidia_matches_hdr_preset() => {
                if settings.nvidia == saved.nvidia && changed.is_empty() {
                    Some(chip("HDR preset", theme::green()))
                } else {
                    Some(chip("HDR preset (unsaved)", theme::amber()))
                }
            }
            Some(_) if !settings.nvidia.is_original() => {
                if settings.nvidia == saved.nvidia && changed.is_empty() {
                    Some(chip("Custom", theme::accent()))
                } else {
                    Some(chip("Custom (unsaved)", theme::amber()))
                }
            }
            _ => None,
        };
        let header = fold_header(
            draft.nvidia_open,
            col([
                text("NVIDIA driver for DXVK HDR").bold(),
                hint("Present Method & flags in this game's NVIDIA driver profile."),
            ])
            .gap(theme::space::XXS)
            .fill_width(),
            detail,
            Message::DxvkSettingsEdited(DxvkSettingsEdit::ToggleNvidiaSection),
        )
        .name("NVIDIA driver for DXVK HDR");
        if !draft.nvidia_open {
            return Some(header);
        }

        let (profile, note) = match (&exe, &self.nvidia_profile) {
            (None, _) => (None, Blocked::NoProgram.to_string()),
            (Some(_), None) => (None, "Reading the NVIDIA driver settings…".to_owned()),
            (Some(_), Some(Ok(None))) => return None,
            (Some(_), Some(Err(error))) => (None, error.clone()),
            (Some(exe), Some(Ok(Some(profile)))) => {
                let name = profile
                    .profile
                    .clone()
                    .or_else(|| original.map(|original| original.profile.clone()))
                    .unwrap_or_else(|| format!("a new profile, {} (Game Manager)", game.name));
                (
                    Some(profile),
                    format!(
                        "Saved in the NVIDIA driver profile of {exe} ({name}). Windows asks for \
                         administrator rights when changing flags."
                    ),
                )
            }
        };
        let now = profile.cloned().unwrap_or_default();
        let enabled = profile.is_some();
        let picker = |key: &str,
                      values: &'static [(u32, &'static str)],
                      first: String,
                      chosen: Option<u32>,
                      name: &str,
                      edit: fn(Option<usize>) -> DxvkSettingsEdit| {
            let items: Vec<String> = std::iter::once(first)
                .chain(values.iter().map(|(_, label)| (*label).to_owned()))
                .collect();
            dropdown(
                key,
                items,
                Some(choice_index(values, chosen)),
                move |index| Message::DxvkSettingsEdited(edit(Some(index))),
            )
            .enabled(enabled)
            .name(name)
            .width(theme::SETTING_CONTROL_WIDTH)
        };
        let note_el = if profile.is_none() && exe.is_some() && self.nvidia_profile.is_none() {
            working(note)
        } else {
            hint(note)
        };
        let preset_bar = row([
            accent_button("Apply HDR preset")
                .enabled(enabled && !settings.nvidia_matches_hdr_preset())
                .tooltip(
                    "Set Prefer layered on DXGI Swapchain + Allow promoting DXVK to DXGI/DirectFlip",
                )
                .on_click(Message::DxvkSettingsEdited(
                    DxvkSettingsEdit::ApplyNvidiaHdrPreset,
                )),
            icon_text_button(g::RESET, "Reset to original")
                .enabled(enabled && !settings.nvidia.is_original())
                .name("Reset NVIDIA settings to original")
                .on_click(Message::DxvkSettingsEdited(DxvkSettingsEdit::ResetNvidia)),
        ])
        .gap(theme::space::S);
        let mut children = vec![header];
        if let Some(profile) = profile
            && let Some(warning) = dxvk_nvidia_changed_warning(profile, &changed)
        {
            children.push(warning);
        }
        children.extend([
            preset_bar,
            setting_row(
                "Vulkan/OpenGL present method",
                "Layered on DXGI Swapchain enables HDR presentation over DXVK.",
                Some(picker(
                    "nvidia:method",
                    &PRESENT_METHODS,
                    original_label(
                        original.map(|o| o.method),
                        now.method,
                        &nvidia::method_label,
                    ),
                    settings.nvidia.present_method,
                    "Vulkan/OpenGL present method",
                    DxvkSettingsEdit::PresentMethod,
                )),
            ),
            setting_row(
                "Present method flags",
                "Allows promoting DXVK swapchains to DXGI/DirectFlip.",
                Some(picker(
                    "nvidia:flags",
                    &PRESENT_FLAG_VALUES,
                    original_label(original.map(|o| o.flags), now.flags, &nvidia::flags_label),
                    settings.nvidia.present_flags,
                    "Present method flags",
                    DxvkSettingsEdit::PresentFlags,
                )),
            ),
            note_el,
        ]);
        Some(col(children).gap(theme::space::S).padding(Edges::new(
            0.0,
            theme::space::XS,
            0.0,
            0.0,
        )))
    }

    /// HDR-mod's own configs for the game's API: "None", then each in the latest HDR-mod build.
    fn hdr_mod_config_picker(&self, game_id: &str, settings: &DxvkSettings) -> El<Message> {
        let api = self
            .games
            .iter()
            .find(|game| game.id == game_id)
            .and_then(|game| self.mod_api(game));
        let names: Vec<String> = match self.hdr_mod_configs.get() {
            Some(Ok(names)) => dxvk::configs_for(names, api)
                .into_iter()
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        };
        let (first, note) = match (self.hdr_mod_configs.get(), api) {
            (_, None) => ("None", Blocked::NoApi.to_string()),
            (None, _) => ("Loading the HDR-mod configs…", String::new()),
            (Some(Err(error)), _) => ("None", error.clone()),
            (Some(Ok(_)), Some(api)) if names.is_empty() => (
                "None",
                format!("HDR-mod has no configs for {}.", api.label()),
            ),
            (Some(Ok(_)), Some(_)) => (
                "None",
                "0 is the safest; higher numbers upgrade more render targets for HDR and may \
                 cause visual issues or crashes."
                    .to_owned(),
            ),
        };
        let selected = settings
            .config
            .hdr_mod_config
            .as_ref()
            .and_then(|chosen| names.iter().position(|name| name == chosen))
            .map_or(0, |index| index + 1);
        let items: Vec<String> = std::iter::once(first.to_owned())
            .chain(names.iter().map(|name| dxvk::config_label(name)))
            .collect();
        let enabled = !names.is_empty();
        let picker = dropdown("dxvk:hdr-config", items, Some(selected), move |index| {
            let choice = index
                .checked_sub(1)
                .and_then(|index| names.get(index).cloned());
            Message::DxvkSettingsEdited(DxvkSettingsEdit::HdrModConfig(Some(choice)))
        })
        .enabled(enabled)
        .name("HDR-mod preset")
        .width(theme::SETTING_CONTROL_WIDTH);
        setting_row("HDR-mod preset", &note, Some(picker))
    }

    /// The open mod dialog: an Info overlay or a removal confirmation.
    pub(crate) fn mod_dialog_view(&self, window: &WindowInfo, open: &ModDialog) -> El<Message> {
        let close = Message::ModDialogClosed(DialogResult::Cancel);
        let info = |title: &str, text_body: &str, this_game: Option<String>| {
            let mut body = vec![text(text_body).wrap()];
            if let Some(line) = this_game {
                body.push(hint(line));
            }
            dialog(window, title, body, None, close.clone())
        };
        match open {
            ModDialog::Confirm(confirm) => removal_dialog(
                window,
                &confirm.title,
                vec![text(confirm.text.clone()).wrap()],
                (
                    confirm.action,
                    Message::ModDialogClosed(DialogResult::Primary),
                ),
                close,
            ),
            ModDialog::OverridesInfo => {
                info("NVIDIA overrides", gm_core::mods::dlss_override::INFO, None)
            }
            ModDialog::UpscalerInfo => info("Upscalers", gm_core::mods::upscalers::INFO, None),
            ModDialog::LaaInfo => {
                let this_game = self
                    .selected_game()
                    .and_then(|game| self.laa.get(&game.id))
                    .map(|laa| match laa {
                        Ok(laa) => format!(
                            "For this game: {} {}.",
                            laa.exe,
                            match laa.status {
                                LaaStatus::Off => "is not Large Address Aware",
                                LaaStatus::Patched => "is patched by Game Manager",
                                LaaStatus::OnByDeveloper =>
                                    "is Large Address Aware by its developer",
                                LaaStatus::Updated =>
                                    "was replaced by an update since it was patched",
                            }
                        ),
                        Err(error) => format!("For this game: {error}"),
                    });
                info("Large Address Aware (LAA)", LAA_INFO, this_game)
            }
            ModDialog::ReshadeInfo => {
                let this_game = self.selected_game().map(|game| {
                    let dxvk = self.reshade.get(&game.id).is_some_and(|status| status.dxvk);
                    match reshade::target(game, self.mod_api(game), dxvk) {
                        Ok(target) => format!("For this game: {}.", target.summary()),
                        Err(blocked) => format!("For this game: {blocked}"),
                    }
                });
                info("ReShade", reshade::INFO, this_game)
            }
            ModDialog::Info => {
                let this_game =
                    self.selected_game()
                        .map(|game| match dxvk::target(game, self.mod_api(game)) {
                            Ok(target) => format!("For this game: {}.", target.summary()),
                            Err(blocked) => format!("For this game: {blocked}"),
                        });
                info("DXVK", dxvk::INFO, this_game)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dxvk_max_frame_rate_can_be_cleared_and_clamped() {
        let mut settings = DxvkSettings::new(
            DxvkVariant::default(),
            DxvkConfig {
                max_frame_rate: 60,
                ..DxvkConfig::default()
            },
            NvidiaChoice::default(),
        );
        assert_eq!(settings.max_frame_rate_text, "60");

        settings.edit(DxvkSettingsEdit::MaxFrameRate(String::new()));
        assert_eq!(settings.config.max_frame_rate, 0);
        assert_eq!(settings.max_frame_rate_text, "");

        settings.edit(DxvkSettingsEdit::MaxFrameRate("120".to_owned()));
        assert_eq!(settings.config.max_frame_rate, 120);
        assert_eq!(settings.max_frame_rate_text, "120");

        // Anything but whole numbers leaves the valid value and its text untouched: the box never
        // shows a number other than the one saved.
        for invalid in ["abc", "59.94", "0.5", "1e2", "-5", "+60"] {
            settings.edit(DxvkSettingsEdit::MaxFrameRate(invalid.to_owned()));
            assert_eq!(settings.config.max_frame_rate, 120, "{invalid}");
            assert_eq!(settings.max_frame_rate_text, "120", "{invalid}");
        }

        // Out-of-range values clamp to 1000, even past `u32`.
        for large in ["5000", "99999999999999999999"] {
            settings.edit(DxvkSettingsEdit::MaxFrameRate(large.to_owned()));
            assert_eq!(settings.config.max_frame_rate, 1000, "{large}");
            assert_eq!(settings.max_frame_rate_text, "1000", "{large}");
        }
    }

    #[test]
    fn dxvk_draft_tracks_dirty_hdr_preset_and_discard_cleanly() {
        let saved = DxvkState::default();
        let mut draft = DxvkDraft::for_game("steam:220", &saved);
        assert!(!draft.is_config_dirty(&saved));
        assert!(draft.is_default_config());
        assert!(!draft.nvidia_open);

        // Switching build alone does not dirty dxvk.conf, and HDR-mod auto-expands NVIDIA HDR.
        draft.edit(DxvkSettingsEdit::Variant(Some(2)));
        assert_eq!(draft.settings.variant, DxvkVariant::HdrMod);
        assert!(!draft.is_config_dirty(&saved));
        assert!(draft.nvidia_open);

        // Applying 1-click HDR preset sets Present Method + Flags and marks config dirty.
        draft.edit(DxvkSettingsEdit::ApplyNvidiaHdrPreset);
        assert!(draft.settings.nvidia_matches_hdr_preset());
        assert!(draft.is_config_dirty(&saved));
        assert!(!draft.is_default_config());

        // Discard restores dxvk.conf and NVIDIA choice while keeping the selected Build pill.
        draft.discard_config(&saved);
        assert_eq!(draft.settings.variant, DxvkVariant::HdrMod);
        assert!(!draft.is_config_dirty(&saved));
        assert!(draft.is_default_config());

        // ResetDefaults clears non-default saved config back to defaults.
        draft.edit(DxvkSettingsEdit::Hdr(true));
        draft.edit(DxvkSettingsEdit::MaxFrameRate("144".into()));
        assert!(draft.is_config_dirty(&saved));
        draft.edit(DxvkSettingsEdit::ResetDefaults);
        assert!(draft.is_default_config());
        assert_eq!(draft.settings.max_frame_rate_text, "");
    }
}
