//! The game page's mod tabs: ReShade, and DXVK & LAA (LAA for 32-bit games only). Each mod is a
//! card whose header (`card_header_with`) says its installed version (a link to the page it was
//! downloaded from, a view's one inline link; "Update available: <version>" after it when a newer
//! build of its line is out, `with_update`, `mods::updates`), with Install or Reinstall, Settings,
//! the red ✕ and Info last at the right; then a line saying what Install does, what is installed,
//! or why it can't be (`working` while that is looked up). Then the dialogs these open (Info or settings),
//! as modal layers: one at a time, and the mod buttons wait while one is open. DXVK settings is
//! laid out as every form: its choices are `setting_row`s (HDR a `switch`), the frame-rate limit
//! a `field`, and the NVIDIA part under a `section_label`. Uninstalling ReShade or DXVK, and deleting a
//! shader profile, ask first (`Confirm`, a red `removal_dialog`): ReShade's uninstall deletes its
//! preset with the user's changes.
//!
//! The ReShade tab has three views (`ReshadeView`), switched by pills under the tab strip:
//! ReShade (its card), Shaders and Add-ons (`reshade_panel.rs`; `main.rs` opens and leaves them).

use crate::app_view::{dialog, removal_dialog};
use crate::shell::WindowInfo;
use crate::shell::ctx::Ctx;
use crate::ui::el::{El, col, dropdown, row, text};
use crate::ui::theme::{self, glyph as g};
use crate::ui::widgets::{
    accent_button, busy_width, button, card, card_header, card_header_with, chip, field, hint,
    icon_button, icon_text_button, link, radio_group, remove_button, section_label, segmented,
    setting_row, switch, text_box, working, working_button,
};
use crate::{DialogResult, GameManager, GameTab, Message, Page, ReshadeView};
use gm_core::graphics::GraphicsApi;
use gm_core::mods::dxvk::{self, Blocked, DxvkConfig, DxvkVariant, Hud};
use gm_core::mods::laa::{LAA_INFO, LaaStatus};
use gm_core::mods::reshade::{self, Mode, ReshadeVariant};
use gm_core::mods::updates::{self, Line};
use gm_core::nvidia::{self, NvidiaChoice, PRESENT_FLAG_VALUES, PRESENT_METHODS, SettingState};
use gm_core::{Arch, Game};
use std::path::Path;
use windows_canvas::ColorF;

/// The open mod dialog.
pub(crate) enum ModDialog {
    /// A removal waiting for a yes.
    Confirm(Confirm),
    Info,
    Settings {
        game_id: String,
        settings: DxvkSettings,
    },
    LaaInfo,
    ReshadeInfo,
    /// ReShade settings: the game and variant being chosen.
    ReshadeSettings {
        game_id: String,
        variant: ReshadeVariant,
    },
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

/// The DXVK settings being edited in their dialog.
#[derive(Clone)]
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
}

/// A change in the DXVK settings dialog; `None` (a list losing its selection) changes nothing.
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
    /// Both NVIDIA settings back to "Original".
    ResetNvidia,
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
            DxvkSettingsEdit::ResetNvidia => self.nvidia = NvidiaChoice::default(),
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

    /// Lists HDR-mod's configs in the background, once, while DXVK settings show HDR-mod.
    pub(crate) fn request_hdr_mod_configs(&mut self, context: &Ctx<Message>) {
        let shown = matches!(
            self.mod_dialog(),
            Some(ModDialog::Settings { settings, .. }) if settings.variant == DxvkVariant::HdrMod
        );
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

/// A card's status with "Update available: <version>" after it when one is out.
pub(crate) fn with_update(status: El<Message>, update: Option<&str>) -> El<Message> {
    match update {
        Some(version) => row([
            status,
            chip(format!("Update available: {version}"), theme::green()),
        ])
        .gap(theme::space::S),
        None => status,
    }
}

/// The installed version as a link to its download page, or "Not installed".
fn version_link(mod_name: &str, installed: Option<(&str, &str)>) -> El<Message> {
    match installed {
        Some((version, page)) => link(version.to_owned(), Message::OpenModPage(page.to_owned()))
            .name(format!("{mod_name} {version}"))
            .tooltip(format!(
                "Open the page {mod_name} {version} was downloaded from"
            )),
        None => text("Not installed").color(theme::text_tertiary()),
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
            GameTab::Reshade if self.reshade_view == ReshadeView::Install => {
                Line::of_reshade(self.mods.reshade(id)?)
            }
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
    fn mod_update(&self, line: Option<Line>, installed: &str) -> Option<&str> {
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

    /// The ReShade tab: its views (ReShade, Shaders, Add-ons), then the one chosen.
    pub(crate) fn reshade_tab(&self, game: &Game) -> El<Message> {
        let view = self.reshade_view;
        let views = segmented(vec![
            (
                "ReShade",
                view == ReshadeView::Install,
                Message::ReshadeView(ReshadeView::Install),
            ),
            (
                "Shaders",
                view == ReshadeView::Shaders,
                Message::ReshadeView(ReshadeView::Shaders),
            ),
            (
                "Add-ons",
                view == ReshadeView::Addons,
                Message::ReshadeView(ReshadeView::Addons),
            ),
        ]);
        let body = match view {
            ReshadeView::Install => {
                let choose = card([
                    card_header(
                        g::PUZZLE,
                        theme::violet(),
                        "Shaders and add-ons",
                        "Chosen for every game with ReShade, or for this game alone, in Shaders \
                         and Add-ons; Install and Reinstall bring them.",
                    ),
                    row([
                        icon_text_button(g::BRUSH, "Choose shaders")
                            .on_click(Message::ReshadeView(ReshadeView::Shaders)),
                        icon_text_button(g::PUZZLE, "Choose add-ons")
                            .on_click(Message::ReshadeView(ReshadeView::Addons)),
                    ])
                    .gap(theme::space::S),
                ]);
                col([self.reshade_card(game), choose]).gap(theme::space::L)
            }
            // The panel opens in `update` (`open_reshade_view`); a Deploy closes it until done.
            ReshadeView::Shaders | ReshadeView::Addons => {
                self.reshade_page().unwrap_or_else(|| {
                    working(
                        if matches!(self.mod_job, Some((_, ModKind::Deploy)))
                            || self.queued_deploy.is_some()
                        {
                            "Deploying…"
                        } else {
                            "Opening…"
                        },
                    )
                })
            }
        };
        col([views, body]).gap(theme::space::L)
    }

    /// ReShade's card, and below it what Install does, what is installed, or why it can't be.
    fn reshade_card(&self, game: &Game) -> El<Message> {
        let state = self.mods.reshade(&game.id);
        let installed = state.and_then(|state| state.installed.as_ref());
        let on_layer = state.is_some_and(|state| state.layer.is_some());
        let variant = state.map_or(ReshadeVariant::default(), |state| state.variant);
        let working = self.working_on(game, ModKind::Reshade);
        let busy = self.mods_busy();
        let status = self.reshade.get(&game.id);
        let api = self.mod_api(game);
        let target = status.map(|status| reshade::target(game, api, status.dxvk));

        let label = if installed.is_some() {
            "Reinstall"
        } else {
            "Install"
        };
        let install = if working {
            working_button()
        } else {
            busy_width(accent_button(label))
                .enabled(!busy && matches!(target, Some(Ok(_))))
                .name(format!("{label} ReShade"))
                .on_click(Message::InstallReshade)
        };
        let actions = vec![
            install,
            icon_button(g::SETTINGS, "ReShade settings")
                .enabled(self.mod_job.is_none() && !self.dialog_open())
                .on_click(Message::ShowReshadeSettings),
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
            button("Info")
                .enabled(!self.dialog_open())
                .name("ReShade information")
                .on_click(Message::ShowReshadeInfo),
        ];

        let layer_note = |apps: usize| {
            format!(
                " The layer is shared by every program on its list ({apps} now): installing \
                 updates it for all of them."
            )
        };
        let hint = if working {
            "Working… Windows asks for administrator rights when the game's folder or ReShade's \
             Vulkan layer needs them."
                .to_owned()
        } else {
            match (installed, &target) {
                (_, None) => "Checking the game's folder…".to_owned(),
                (Some(installed), Some(target)) => {
                    let how = match state.and_then(|state| state.dll()) {
                        Some(dll) => format!("ReShade as {dll}"),
                        None if on_layer => "ReShade's Vulkan layer".to_owned(),
                        None => "ReShade".to_owned(),
                    };
                    let mut hint = format!(
                        "{how} with its effects in reshade-shaders, in {}. Reinstall gets the \
                         latest {} build.",
                        shown_path(game, &installed.folder),
                        variant.name()
                    );
                    // The game changed since: DXVK added or removed.
                    match target {
                        Ok(target) if on_layer && target.mode != Mode::Layer => hint.push_str(
                            " DXVK is no longer installed: Reinstall ReShade to use it without \
                             the Vulkan layer.",
                        ),
                        Ok(target) if !on_layer && target.mode == Mode::Layer => hint.push_str(
                            " DXVK is installed now: Reinstall ReShade to use its Vulkan layer.",
                        ),
                        _ => {}
                    }
                    hint
                }
                (None, Some(Ok(target))) => match target.mode {
                    Mode::Dll(_) => format!(
                        "Installs the latest {} build: {}, with the shaders chosen on the Shaders \
                         page, into {}.",
                        variant.name(),
                        target.summary(),
                        shown_path(game, &target.folder)
                    ),
                    Mode::Layer => {
                        let apps = status.map_or(0, |status| status.layer.programs());
                        let why = if status.is_some_and(|status| status.dxvk) {
                            ", as DXVK is installed"
                        } else {
                            ""
                        };
                        format!(
                            "Installs the latest {} build through ReShade's Vulkan layer{why}, with \
                             the shaders chosen in Shaders.{}",
                            variant.name(),
                            layer_note(apps)
                        )
                    }
                },
                (None, Some(Err(reshade::Blocked::NoApi)))
                    if !self.graphics.contains_key(&game.id) =>
                {
                    "Checking the game's graphics APIs…".to_owned()
                }
                (None, Some(Err(blocked))) => blocked.to_string(),
            }
        };
        let looking = !working
            && (target.is_none()
                || (installed.is_none()
                    && matches!(target, Some(Err(reshade::Blocked::NoApi)))
                    && !self.graphics.contains_key(&game.id)));
        let update = installed.and_then(|installed| {
            self.mod_update(state.and_then(Line::of_reshade), &installed.version)
        });
        let mut hint = hint;
        if let Some(version) = update
            && !working
        {
            hint.push_str(&format!(
                " ReShade {version} is out: Reinstall installs it."
            ));
        }
        mod_card(ModCard {
            looking,
            icon: g::BRUSH,
            tint: theme::pink(),
            title: "ReShade",
            status: with_update(
                version_link(
                    "ReShade",
                    installed
                        .map(|installed| (installed.version.as_str(), installed.page.as_str())),
                ),
                update,
            ),
            actions,
            hint,
        })
    }

    /// The DXVK & LAA tab: DXVK's card, and LAA's for a 32-bit game.
    pub(crate) fn mods_tab(&self, game: &Game) -> El<Message> {
        let mut cards = vec![self.dxvk_card(game)];
        cards.extend(self.laa_card(game));
        col(cards).gap(theme::space::L)
    }

    /// LAA's card for a 32-bit game: its status, Info, Enable and ✕, then what Enable does or
    /// what is done, and a warning for Steam's DRM wrapper.
    fn laa_card(&self, game: &Game) -> Option<El<Message>> {
        if game.arch != Some(Arch::X86) {
            return None;
        }
        let working = self.working_on(game, ModKind::Laa);
        let busy = self.mods_busy();
        let laa = self.laa.get(&game.id);
        let status = match laa {
            Some(Ok(laa)) => Some(laa.status),
            _ => None,
        };
        let (label, mut hint) = match laa {
            None => ("Checking…", "Reading the game's program…".to_owned()),
            Some(Err(error)) => ("Unknown", error.clone()),
            Some(Ok(laa)) => {
                let exe = &laa.exe;
                match laa.status {
                    LaaStatus::Off => (
                        "Off",
                        format!(
                            "Patches {exe} so the game can use 4 GB of memory instead of 2 GB; \
                             the original is kept as {exe}.gm-backup."
                        ),
                    ),
                    LaaStatus::Patched => (
                        "On (patched)",
                        format!("{exe} is patched; ✕ puts the original back."),
                    ),
                    LaaStatus::OnByDeveloper => (
                        "On (by its developer)",
                        format!("{exe} is already Large Address Aware."),
                    ),
                    LaaStatus::Updated => (
                        "Off (game updated)",
                        "The game's program changed since it was patched (an update): enable \
                         LAA again."
                            .to_owned(),
                    ),
                }
            }
        };
        if let Some(Ok(laa)) = laa
            && laa.steam_drm
            && laa.status != LaaStatus::OnByDeveloper
        {
            hint.push_str(&format!(
                " ⚠ {} has Steam's DRM wrapper: a patched copy may not start; ✕ puts the original \
                 back.",
                laa.exe
            ));
        }
        if working {
            hint = "Working… Windows asks for administrator rights when the game's folder needs \
                    them."
                .to_owned();
        }
        let can_enable = matches!(status, Some(LaaStatus::Off | LaaStatus::Updated));
        let can_restore = matches!(status, Some(LaaStatus::Patched | LaaStatus::Updated));
        let enable = if working {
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
        let actions = vec![
            enable,
            remove_button("Put the original program back")
                .enabled(!busy && can_restore)
                .on_click(Message::RestoreLaa),
            button("Info")
                .enabled(!self.dialog_open())
                .name("LAA information")
                .on_click(Message::ShowLaaInfo),
        ];
        Some(mod_card(ModCard {
            looking: laa.is_none() && !working,
            icon: g::CHIP,
            tint: theme::cyan(),
            title: "Large Address Aware",
            status: text(label).color(theme::text_secondary()),
            actions,
            hint,
        }))
    }

    /// DXVK's card, and below it what Install does, what is installed, or why it can't be.
    fn dxvk_card(&self, game: &Game) -> El<Message> {
        let state = self.mods.dxvk(&game.id);
        let installed = state.and_then(|state| state.installed.as_ref());
        let variant = state.map_or(DxvkVariant::default(), |state| state.variant);
        let working = self.working_on(game, ModKind::Dxvk);
        let idle = self.mod_job.is_none() && !self.dialog_open();
        let busy = self.mods_busy();
        let api = self.mod_api(game);
        let target = dxvk::target(game, api);
        // ReShade installed as one of DXVK's DLLs is in the way.
        let reshade_dll = target
            .as_ref()
            .ok()
            .and_then(|target| dxvk::reshade_dll(&self.mods, &game.id, target));

        let label = if installed.is_some() {
            "Reinstall"
        } else {
            "Install"
        };
        let install = if working {
            working_button()
        } else {
            busy_width(accent_button(label))
                .enabled(!busy && target.is_ok() && reshade_dll.is_none())
                .name(format!("{label} DXVK"))
                .on_click(Message::InstallDxvk)
        };
        let actions = vec![
            install,
            icon_button(g::SETTINGS, "DXVK settings")
                .enabled(idle)
                .on_click(Message::ShowDxvkSettings),
            remove_button("Uninstall DXVK")
                .enabled(!busy && installed.is_some())
                .on_click(Message::AskFirst(Confirm {
                    title: format!("Uninstall DXVK from {}?", game.name),
                    text: "DXVK's DLLs and its dxvk.conf go, and the game's own files come back."
                        .to_owned(),
                    action: "Uninstall",
                    then: Box::new(Message::UninstallDxvk(game.id.clone())),
                })),
            button("Info")
                .enabled(!self.dialog_open())
                .name("DXVK information")
                .on_click(Message::ShowDxvkInfo),
        ];

        // The HDR-mod config an HDR-mod install brings.
        let with_config = state
            .and_then(|state| state.config.hdr_mod_config.as_deref())
            .filter(|_| variant == DxvkVariant::HdrMod)
            .map_or_default(|name| format!(" with config {}", dxvk::config_label(name)));
        let hint = if working {
            "Working… Windows asks for administrator rights when the game's folder needs them."
                .to_owned()
        } else {
            match (installed, &target) {
                (None, Ok(_)) if let Some(dll) = &reshade_dll => reshade::blocks_dxvk(dll),
                (Some(installed), _) => format!(
                    "{} in {}. Reinstall gets the latest {} build{with_config}.",
                    installed
                        .files
                        .iter()
                        .map(|file| file.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    shown_path(game, &installed.folder),
                    variant.name()
                ),
                (None, Ok(target)) => format!(
                    "Installs the latest {} build{with_config}: {}, into {}.",
                    variant.name(),
                    target.summary(),
                    shown_path(game, &target.folder)
                ),
                (None, Err(Blocked::NoApi)) if !self.graphics.contains_key(&game.id) => {
                    "Checking the game's graphics APIs…".to_owned()
                }
                (None, Err(blocked)) => blocked.to_string(),
            }
        };
        let looking = !working
            && installed.is_none()
            && matches!(target, Err(Blocked::NoApi))
            && !self.graphics.contains_key(&game.id);
        let update = installed.and_then(|installed| {
            self.mod_update(state.and_then(Line::of_dxvk), &installed.version)
        });
        let mut hint = hint;
        if let Some(version) = update
            && !working
        {
            hint.push_str(&format!(" DXVK {version} is out: Reinstall installs it."));
        }
        mod_card(ModCard {
            looking,
            icon: g::WRENCH,
            tint: theme::orange(),
            title: "DXVK",
            status: with_update(
                version_link(
                    "DXVK",
                    installed
                        .map(|installed| (installed.version.as_str(), installed.page.as_str())),
                ),
                update,
            ),
            actions,
            hint,
        })
    }

    /// The open mod dialog: an Info, or ReShade's or DXVK's settings.
    pub(crate) fn mod_dialog_view(&self, window: &WindowInfo, open: &ModDialog) -> El<Message> {
        let close = Message::ModDialogClosed(DialogResult::Cancel);
        let save = Some((
            "Save",
            true,
            Message::ModDialogClosed(DialogResult::Primary),
        ));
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
            ModDialog::Settings { game_id, settings } => dialog(
                window,
                "DXVK settings",
                self.dxvk_settings_form(game_id, settings),
                save,
                close,
            ),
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
            ModDialog::ReshadeSettings { variant, .. } => {
                let index = ReshadeVariant::ALL
                    .iter()
                    .position(|known| known == variant);
                let items = ReshadeVariant::ALL
                    .map(|variant| variant.label().to_owned())
                    .to_vec();
                let body = vec![
                    radio_group("Version", items, index, |i| {
                        Message::ReshadeVariantChosen(Some(i))
                    }),
                    hint("The version is used by the next Install or Reinstall."),
                ];
                dialog(window, "ReShade settings", body, save, close)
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

    fn dxvk_settings_form(&self, game_id: &str, settings: &DxvkSettings) -> Vec<El<Message>> {
        let edited = Message::DxvkSettingsEdited;
        let variant = DxvkVariant::ALL
            .iter()
            .position(|&variant| variant == settings.variant);
        let hud = Hud::ALL.iter().position(|&hud| hud == settings.config.hud);
        let variants = DxvkVariant::ALL
            .map(|variant| variant.label().to_owned())
            .to_vec();
        let mut rows = vec![radio_group("Version", variants, variant, |i| {
            edited(DxvkSettingsEdit::Variant(Some(i)))
        })];
        if settings.variant == DxvkVariant::HdrMod {
            rows.push(self.hdr_mod_config_picker(game_id, settings));
        }
        // Choices as setting rows, the frame-rate limit as a field.
        rows.push(setting_row(
            "HDR",
            "HDR output, for games that have it.",
            Some(switch(
                "HDR",
                settings.config.hdr,
                edited(DxvkSettingsEdit::Hdr(!settings.config.hdr)),
            )),
        ));
        let huds = Hud::ALL.map(|hud| hud.label().to_owned()).to_vec();
        rows.push(setting_row(
            "HUD",
            "What DXVK draws over the game.",
            Some(
                dropdown("dxvk:hud", huds, hud, move |i| {
                    edited(DxvkSettingsEdit::Hud(Some(i)))
                })
                .name("HUD")
                .width(theme::SETTING_CONTROL_WIDTH),
            ),
        ));
        rows.push(field(
            "Frame-rate limit",
            text_box(
                "dxvk:fps",
                settings.max_frame_rate_text.clone(),
                "0",
                "Frame-rate limit",
                move |value| edited(DxvkSettingsEdit::MaxFrameRate(value)),
            ),
            "0 or empty is none.",
        ));
        rows.push(hint(
            "The version is used by the next Install or Reinstall. The other settings are \
             written to dxvk.conf next to the game's program.",
        ));
        rows.extend(self.nvidia_section(game_id, settings));
        rows
    }

    /// NVIDIA's Present Method and its flags for the game's driver profile, which HDR with DXVK
    /// needs on NVIDIA GPUs; nothing without an NVIDIA driver.
    fn nvidia_section(&self, game_id: &str, settings: &DxvkSettings) -> Option<El<Message>> {
        let game = self.games.iter().find(|game| game.id == game_id)?;
        let exe = game
            .program
            .as_deref()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned());
        let original = self
            .mods
            .dxvk(&game.id)
            .and_then(|state| state.nvidia_original.as_ref());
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
                        "For HDR with DXVK on NVIDIA: Prefer layered on DXGI Swapchain, and Allow \
                         promoting DXVK or Treat DXVK as Native. Saved in the driver profile of \
                         {exe} ({name})."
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
        let note = if profile.is_none() && exe.is_some() && self.nvidia_profile.is_none() {
            working(note)
        } else {
            hint(note)
        };
        Some(
            col([
                section_label("NVIDIA (HDR with DXVK)"),
                setting_row(
                    "Vulkan/OpenGL present method",
                    "",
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
                    "",
                    Some(picker(
                        "nvidia:flags",
                        &PRESENT_FLAG_VALUES,
                        original_label(original.map(|o| o.flags), now.flags, &nvidia::flags_label),
                        settings.nvidia.present_flags,
                        "Present method flags",
                        DxvkSettingsEdit::PresentFlags,
                    )),
                ),
                row([icon_text_button(g::RESET, "Reset to original")
                    .enabled(enabled && !settings.nvidia.is_original())
                    .name("Reset NVIDIA settings to original")
                    .on_click(Message::DxvkSettingsEdited(DxvkSettingsEdit::ResetNvidia))]),
                note,
            ])
            .gap(theme::space::S)
            .padding(crate::ui::el::Edges::new(0.0, theme::space::S, 0.0, 0.0)),
        )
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
        .name("HDR-mod config")
        .width(theme::SETTING_CONTROL_WIDTH);
        setting_row("HDR-mod config", &note, Some(picker))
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
}
