//! Game Manager's window: a native Win32 window drawn with Direct2D (`ui`, `shell`), Elm style:
//! `Message`s go through `update`, `view` builds the element tree from the state.
//!
//! - **Layout**: the title bar, the library sidebar (`sidebar.rs`) and the page (`game_page.rs`):
//!   the Library grid (`library_page.rs`, where the window opens), the selected game's header,
//!   Play and tabs, or My PC; the game menu (`game_menu.rs`) and dialogs as layers over them
//!   (`app_view.rs`).
//! - **Pages, tabs and views**: `Page` (Library, Game, My PC, Settings), `GameTab` and the ReShade tab's
//!   `ReshadeView`. Per-game probes (graphics APIs, saves/config folders, LAA, ReShade) run only
//!   while `Page::Game` shows, and leaving `Page::Game` drops decoded hero/logo page art. Leaving
//!   the game page, the ReShade tab, its view or the game leaves Shaders or Add-ons
//!   (`leave_reshade_view` drops unsaved drafts on both Shaders and Add-ons); `open_reshade_view`
//!   opens the view's panel again, after a Deploy has finished.
//! - **Logic**: `mods_view.rs` (ReShade, DXVK, LAA), `reshade_panel.rs` (shaders and add-ons),
//!   `upscalers_view.rs` and `dlss_override_view.rs` (upscaler DLLs, NVIDIA overrides), `my_pc.rs`
//!   (hardware, displays, Windows' game switches), `edit.rs` and `library.rs` (UI-free, tested).
//! - **A desktop shortcut's game** (`--play <game id>`, `gm_core::create_desktop_shortcut`): a
//!   first start opens minimized and plays it once the games, the play history and the display
//!   choices are loaded (`pending_play`, `play_when_ready`); a second start hands it to the
//!   running window instead (`shell::instance`, `App::command`). A missing game or a launch failure
//!   (`shortcut_launch`, `Message::LaunchFinished`) is shown in the error bar with the window
//!   brought forward. Game launches, folder opens, URI opens and uninstallers all run off the UI
//!   thread on dedicated STA Shell workers (`Ctx::spawn_shell` → `LaunchFinished` / `ShellDone`).
//! - **Elevated copy**: started with `--file-ops`, `--reshade-ops`, `--nvidia-ops` or
//!   `--gpu-scheduling`, it is the copy that changes a protected game folder, ReShade's Vulkan
//!   layer, NVIDIA driver settings or GPU scheduling as administrator, and shows no window.

#![windows_subsystem = "windows"]

mod app_view;
mod artwork;
mod async_cache;
mod covers;
mod dlss_override_view;
mod edit;
mod filter_menu;
mod game_menu;
mod game_page;
mod icons;
mod installs;
mod library;
mod library_page;
mod mods_view;
mod my_pc;
mod my_pc_page;
mod page_art;
mod play;
mod play_cards;
mod reshade_panel;
mod save_backups;
mod settings_page;
mod shell;
mod sidebar;
mod ui;
mod upscaler_versions;
mod upscalers_view;

use app_view::Modal;
use async_cache::{AsyncMap, AsyncSlot};
use covers::{CoverMessage, CoverState};
use edit::{EditChoice, EditDraft, EditField};
use filter_menu::{FilterMessage, FilterState};
use game_menu::{MenuMessage, MenuState};
use gm_core::appearance::{Appearance, WindowsLook};
use gm_core::custom::NewGame;
use gm_core::game_data::{Folder, FolderKind, GameFolders};
use gm_core::graphics::{GraphicsApi, GraphicsInfo};
use gm_core::mods::laa::{self, Laa};
use gm_core::mods::reshade::{self, DeployTo, ReshadeStatus, ReshadeVariant};
use gm_core::mods::reshade_settings::ReshadeSettings;
use gm_core::mods::{ModsFile, dxvk, updates};
use gm_core::nvidia::ProfileState;
use gm_core::{Game, Launch, Store};
use library::LibraryView;
use mods_view::{DxvkDraft, DxvkSettingsEdit, ModDialog, ModKind};
use my_pc::{MyPcMessage, MyPcState};
use page_art::{PageArtMessage, PageArtState};
use reshade_panel::{AddonLibrary, ReshadePanel, ShaderFilter, ShaderLibrary};
use settings_page::SettingsMessage;
use shell::ctx::{Ctx, FilePicker, WindowCommand};
use shell::{App, WindowInfo};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::ExitCode;
use ui::el::El;
use upscalers_view::{UpscalerMessage, UpscalerState};

/// The tooltip of a bitness or graphics API the user chose.
const CHOSEN: &str = "Chosen in Game settings";

/// How a dialog closed: its main button, or Cancel (the button, Escape).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DialogResult {
    Primary,
    Cancel,
}

/// The page beside the sidebar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Page {
    /// Every game as a tile (`library_page.rs`); the window opens on it.
    #[default]
    Library,
    /// The selected game.
    Game,
    /// The PC's hardware, displays and Windows' game switches.
    MyPc,
    /// Game Manager's own settings: how the window looks (`settings_page.rs`).
    Settings,
}

/// The game page's tabs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum GameTab {
    /// Game settings, graphics and links.
    #[default]
    Overview,
    /// ReShade, and its Shaders and Add-ons (`ReshadeView`).
    Reshade,
    /// DXVK and Large Address Aware.
    Mods,
    /// Upscaler DLLs, and the versions library.
    Upscalers,
    /// NVIDIA's driver-level DLSS overrides; listed only with an NVIDIA driver.
    Nvidia,
}

/// The ReShade tab's sub-views below the pinned ReShade Status & Build card.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ReshadeView {
    #[default]
    Shaders,
    Addons,
}

#[derive(Clone)]
enum Message {
    Scan,
    /// The scanned games, and the message of each part of the scan that failed.
    Scanned(Vec<Game>, Vec<String>),
    /// The games saved by the last scan, shown until the first scan of this start finishes.
    SnapshotLoaded(Vec<Game>),
    /// Game icons read or decoded (`icons.rs`).
    Icon(icons::IconMessage),
    /// The window's display scaling changed: covers and icons are made again.
    ScaleChanged,
    Search(String),
    /// Enter in the search: opens the first game shown.
    SearchSubmit,
    /// The search's ✕: empties it.
    ClearSearch,
    /// The sidebar's Sort and filters button and its flyout (`filter_menu.rs`).
    Filter(FilterMessage),
    /// Live cover size preview while dragging the Library header slider (no disk write).
    LibraryCoverSizePreview(u32),
    /// Committed cover size from the Library header slider or reset button (saved to settings).
    LibraryCoverSize(u32),
    /// A store's group in the sidebar was folded or unfolded.
    ToggleStore(Store),
    /// The game menu and its Rename and Uninstall dialogs (`game_menu.rs`).
    Menu(MenuMessage),
    /// Cover art on the Library's tiles (`covers.rs`).
    Cover(CoverMessage),
    /// The game page's background and logo (`page_art.rs`).
    PageArt(PageArtMessage),
    /// The Artwork dialog and the SteamGridDB key (`artwork.rs`).
    Artwork(Box<artwork::ArtworkMessage>),
    /// The Settings page, and Windows' colours changing (`settings_page.rs`).
    Settings(SettingsMessage),
    /// The title bar's minimize, maximize and close.
    Window(WindowCommand),
    /// A sidebar page.
    Page(Page),
    /// A tab of the game page.
    Tab(GameTab),
    /// A view of the ReShade tab.
    ReshadeView(ReshadeView),
    /// The graphics APIs of a game (by probe generation); `None` when none were found.
    GraphicsDetected(u64, String, Option<GraphicsInfo>),
    /// A game picked in the sidebar. `None` keeps the current game.
    Select(Option<String>),
    /// Launches a game: its default action, or the alternative at `option` in `alt_launches`.
    Launch {
        id: String,
        option: Option<usize>,
    },
    /// Outcome of a background `gm_core::launch` call on a dedicated STA thread.
    LaunchFinished {
        id: String,
        warning: Option<String>,
        result: Result<(), String>,
    },
    /// Outcome of a fire-and-forget Windows Shell action (open folder, URI, or uninstaller).
    ShellDone(Result<(), String>),
    /// A few seconds after a launch: Play shows Play again.
    LaunchSettled(String),
    /// The sidebar's resize grip, dragged to this x (window DIPs).
    SidebarWidth(f32),
    /// Opens the game's install folder in File Explorer.
    OpenFolder(String),
    /// Opens the game's PCGamingWiki page in the browser.
    OpenWiki(String),
    /// Opens the game's Nexus Mods page in the browser, once it is found in the background
    /// (`gm_core::nexus_mods`, which may download Nexus's list of games).
    OpenNexusMods(String),
    /// The address of the Nexus Mods page asked for, to open.
    NexusModsFound(String),
    /// A game's saves and config folders, from its PCGamingWiki page (`gm_core::game_data`),
    /// tagged with its probe generation.
    GameFoldersLoaded(u64, String, Result<GameFolders, String>),
    /// Opens the game's saves or config folder in File Explorer, looked up first when it isn't yet.
    OpenGameFolder(String, FolderKind),
    /// A Game settings field of the selected game changed.
    EditField(EditField, String),
    /// An item of a Game settings drop-down was picked; `None` keeps the choice.
    EditChoice(EditChoice, Option<usize>),
    /// Opens the file dialog for the launch program or the game program field.
    BrowseEdit(EditField),
    /// The program picked for a field; `None` when the dialog was cancelled.
    EditPathPicked(EditField, Result<Option<PathBuf>, String>),
    SaveEdits,
    CancelEdits,
    ResetEdits,
    /// The selected game's edits were saved or reset; a rescan applies them.
    EditsSaved(Result<(), String>),
    DismissError,
    /// An earlier run's crash log, read at start (`gm_core::crash`), shown once.
    CrashFound(gm_core::crash::Crash),
    DismissCrash,
    /// A game to play from a desktop shortcut (`--play <id>`): at start, or handed over by
    /// another start (`App::command`). It starts once the games, the play history and the
    /// display choices are loaded (`play_when_ready`).
    PlayRequested(String),
    /// The game menu's Create desktop shortcut, and where it went.
    CreateShortcut(String),
    ShortcutMade(String, Result<PathBuf, String>),
    DismissNotice,
    /// Opens the file dialog to choose a custom game's program.
    AddGame,
    /// The chosen program; `None` when the dialog was cancelled.
    ProgramPicked(Result<Option<PathBuf>, String>),
    /// Files dropped on the window: a game's program or its shortcut adds it.
    Dropped(Vec<PathBuf>),
    /// The Add a game dialog's starting values, from a chosen program or a dropped file.
    DraftReady(Result<NewGame, String>),
    DraftName(String),
    DraftArgs(String),
    /// The Add game dialog closed: `Primary` is Add.
    DraftClosed(DialogResult),
    /// The custom game that was saved, completed like a scanned game.
    CustomGameAdded(Result<Box<Game>, String>),
    /// Asks to confirm removing the custom game with this id.
    RemoveGame(String),
    /// The remove confirmation closed: `Primary` is Remove.
    RemoveClosed(DialogResult),
    /// The id of the custom game that was removed.
    CustomGameRemoved(Result<String, String>),
    /// `mods.json`, read at start.
    ModsLoaded(Result<ModsFile, String>),
    /// A mod line's latest build (by request generation), for its update notice (`None`: not known).
    ModLatest(u64, updates::Line, Option<updates::Latest>),
    /// Installs or switches DXVK in the selected game using its inline build & config draft.
    InstallDxvk,
    UninstallDxvk(String),
    /// Installs DXVK while moving an existing DLL-mode ReShade to its Vulkan layer safely.
    MigrateDxvkAndReshade,
    /// Opens DXVK's folder (selecting `dxvk.conf` when present).
    OpenDxvkConfig,
    /// A mod was installed, uninstalled or set up: `mods.json` as saved, or what failed.
    ModJobDone(Result<ModsFile, String>),
    /// Opens the web page a mod was downloaded from.
    OpenModPage(String),
    ShowDxvkInfo,
    DxvkSettingsEdited(DxvkSettingsEdit),
    /// Saves the inline DXVK config (`dxvk.conf` & NVIDIA HDR settings).
    SaveDxvkConfig,
    /// Reverts unsaved inline DXVK config edits back to `mods.json`.
    DiscardDxvkConfig,
    /// HDR-mod's own configs in its latest build (by request generation), or what failed.
    HdrModConfigsLoaded(u64, Result<Vec<String>, String>),
    /// A game's NVIDIA driver profile, read for DXVK HDR settings (by request generation; `None`:
    /// no NVIDIA driver).
    NvidiaLoaded(u64, String, Result<Option<ProfileState>, String>),
    /// The window returned to the front (`WM_ACTIVATEAPP`): refresh live NVIDIA profile state.
    WindowActivated,
    /// A 32-bit game's Large Address Aware status (by probe generation).
    LaaLoaded(u64, String, Result<Laa, String>),
    /// Marks the selected game's program Large Address Aware.
    EnableLaa,
    /// Puts the selected game's original program back.
    RestoreLaa,
    ShowLaaInfo,
    /// What a game's ReShade row and graphics line read from the disk (by probe generation):
    /// DXVK in its folder, the Vulkan layer.
    ReshadeLoaded(u64, String, ReshadeStatus),
    /// Installs or switches ReShade in the selected game using its inline Build pill.
    InstallReshade,
    /// 1-click shortcut from Add-ons to switch a `No Addons` game to ReShade Stable.
    SwitchReshadeStable,
    UninstallReshade(String),
    /// Opens the folder where ReShade is installed.
    OpenReshadeFolder,
    ShowReshadeInfo,
    /// The build picked in the inline ReShade Build pills; `None` is ignored.
    ReshadeVariantChosen(Option<usize>),
    /// The shader pack list, the user's choices and the cached packs' effects, or what failed.
    ShaderLibraryLoaded(u64, Result<ShaderLibrary, String>),
    /// A pack's box (or the user's own shaders'); `None` is ignored.
    ShaderPackChecked(String, Option<bool>),
    /// One effect of a pack: pack id, file, on.
    ShaderEffectChecked(String, String, Option<bool>),
    /// Shows or hides a pack's effects (downloading the pack to list them).
    ShaderPackExpanded(String),
    ShaderExpandAll,
    ShaderDeselectAll,
    ShaderSearch(String),
    ShaderFilter(ShaderFilter),
    /// A pack downloaded for its effects, or what failed.
    ShaderPackDownloaded(String, Result<Vec<String>, String>),
    /// Saves the shader selection and deploys it to every game with ReShade.
    DeployShaders,
    /// Shaders' Discard changes: drops the draft (the view opens the saved selection again).
    CloseReshadePanel,
    /// Shaders' profiles, by name: load, start or end renaming (an empty name ends it),
    /// the name typed, delete, and Save and New with the selection.
    ProfileLoad(String),
    ProfileRename(String),
    ProfileRenameText(String),
    ProfileRenamed,
    ProfileDelete(String),
    ProfileSave,
    ProfileNew,
    /// The profiles were saved, or what failed.
    ProfilesSaved(Result<(), String>),
    /// Zips the selected shaders onto the clipboard.
    ExportShaders,
    /// The ZIP on the clipboard, with what could not be downloaded; or what failed.
    ShadersExported(Result<(PathBuf, Vec<String>), String>),
    /// Chooses a ZIP of shaders to add to the user's own.
    ImportShaders,
    ImportPicked(Result<Option<PathBuf>, String>),
    /// How many files the import gave, and the user's own effects now; or what failed.
    ShadersImported(Result<(usize, Vec<String>), String>),
    /// Opens the folder for the user's own shaders.
    OpenCustomFolder,
    /// Every add-on, the user's choices and what is cached, or what failed.
    AddonLibraryLoaded(u64, Result<AddonLibrary, String>),
    /// An add-on's switch in Add-ons: id, on.
    AddonSwitched(String, bool),
    /// Opens the folder for the user's own add-ons.
    OpenAddonFolder,
    /// Add-ons' Apply (and leaving Add-ons): saves and deploys a changed choice.
    CloseAddons,
    /// "Apply to" on Shaders or Add-ons: with a game selected, 0 is that game and 1 all games
    /// (else 0 is all games); `None` is ignored.
    ReshadeTargetChosen(Option<usize>),
    /// Drops the selected game's own choice on the open ReShade page and deploys the shared one
    /// to it.
    UseSharedChoice,
    /// The Info or settings dialog closed: `Primary` is the settings' Save.
    ModDialogClosed(DialogResult),
    /// A removal asks first (`mods_view::Confirm`): its dialog opens.
    AskFirst(mods_view::Confirm),
    /// The Upscalers tab and page (`upscalers_view.rs`).
    Upscalers(Box<UpscalerMessage>),
    /// The My PC page (`my_pc.rs`).
    MyPc(Box<MyPcMessage>),
    Play(play::PlayMessage),
    Installs(installs::InstallsMessage),
    /// The keys of the watched elements near the screen (`App::near_screen`): Library tiles,
    /// whose covers are decoded, and the rows long lists build (`library::rows_to_build`).
    NearScreen(HashSet<String>),
    SaveBackup(save_backups::SaveBackupMessage),
}

struct GameManager {
    games: Vec<Game>,
    /// Pre-lowercased search keys parallel to `games` (`rebuild_search_index`).
    search_index: Vec<library::SearchKey>,
    /// Game icons: their bytes and their pictures at the window's scaling (`icons.rs`).
    icons: icons::IconState,
    query: String,
    /// How the lists are sorted and filtered (Sort and filters), and its flyout.
    view: LibraryView,
    filters: FilterState,
    /// Store groups folded in the sidebar.
    folded: HashSet<Store>,
    selected: Option<String>,
    page: Page,
    tab: GameTab,
    /// The ReShade tab's view, kept across games.
    reshade_view: ReshadeView,
    /// The sidebar's width in DIPs (its resize grip).
    sidebar_width: f32,
    /// The game just launched: its Play button shows "Starting…" for a few seconds.
    launching: Option<String>,
    /// A Nexus Mods page is being found: its button waits, so a second click opens no second tab.
    finding_nexus_mods: bool,
    /// A game's menu while it is open, and its Rename and Uninstall dialogs.
    menu: MenuState,
    /// The covers on the Library's tiles, by game id.
    covers: CoverState,
    /// The selected game's background and logo for its page.
    page_art: PageArtState,
    /// The Artwork dialog, and the SteamGridDB key (`artwork.rs`).
    artwork: artwork::ArtworkState,
    /// How the window looks, as chosen in Settings.
    appearance: Appearance,
    /// Transient HSV/hex UI state for Settings ▸ Appearance's custom accent picker.
    accent_picker: settings_page::AccentPickerState,
    /// What Windows' personalization settings say (light or dark apps, accent, Mica).
    windows_look: WindowsLook,
    /// Graphics APIs by game id, once looked up (`None`: none found).
    graphics: AsyncMap<String, Option<GraphicsInfo>>,
    /// Games' saves and config folders, once looked up (`Err`: the wiki couldn't be reached).
    game_folders: AsyncMap<String, Result<GameFolders, String>>,
    /// A folder the game menu asked to open before it was looked up: opened once it is.
    open_after_lookup: Option<(String, FolderKind)>,
    scanning: bool,
    error: Option<String>,
    /// The crash an earlier run left, until dismissed: its own bar, which a scan doesn't clear.
    crash: Option<gm_core::crash::Crash>,
    /// Something done as asked, said in the notice bar under the title bar.
    notice: Option<(String, String)>,
    /// A game to play once everything it needs is loaded (`PlayRequested`).
    pending_play: Option<String>,
    /// Game currently launching on behalf of a desktop shortcut (`--play <id>`), so an async
    /// launch error still brings the minimized window forward.
    shortcut_launch: Option<String>,
    /// The file dialog for a custom game's program is open, or a chosen or dropped file is read.
    picking: bool,
    /// The open modal dialog (Rename, Uninstall, Add a game, Remove a game, or a mod dialog);
    /// mutually exclusive by construction (`app_view::Modal`).
    modal: Option<Modal>,
    /// The Game settings being edited; see `selected_draft`.
    edit: Option<EditDraft>,
    /// Game settings are being saved or reset.
    saving: bool,
    /// `mods.json`: each game's mods, their settings and what is installed.
    mods: ModsFile,
    /// Each mod line's latest build, once asked for (`mods::updates`).
    mod_latest: AsyncMap<updates::Line, Option<updates::Latest>>,
    /// The game and mod being installed, uninstalled or set up; one job at a time
    /// (`begin_mod_job`).
    mod_job: Option<(String, ModKind)>,
    /// A deploy asked for while another job ran (leaving the Add-ons view), coalesced into one
    /// pending run with the latest settings and merged targets.
    queued_deploy: Option<(ReshadeSettings, DeployTo)>,
    /// 32-bit games' Large Address Aware status by id, once read.
    laa: AsyncMap<String, Result<Laa, String>>,
    /// What each game's ReShade row read from the disk, by id.
    reshade: AsyncMap<String, ReshadeStatus>,
    /// The ReShade tab's Shaders or Add-ons view, while it shows, and its load generation.
    reshade_panel: Option<ReshadePanel>,
    reshade_panel_gen: u64,
    /// The upscaler DLLs found in games, their versions and cache (Versions), and the NVIDIA
    /// overrides tab's driver facts and draft.
    upscalers: UpscalerState,
    /// What the ReShade pages read: read again each time one opens.
    shader_library: Option<Result<ShaderLibrary, String>>,
    addon_library: Option<Result<AddonLibrary, String>>,
    /// Packs being downloaded to list their effects, and those that failed.
    packs_downloading: HashSet<String>,
    pack_errors: HashMap<String, String>,
    /// Inline DXVK build & `dxvk.conf` draft while the DXVK & LAA tab shows.
    dxvk_draft: Option<DxvkDraft>,
    /// Inline ReShade build selection for the active game until installed or switched.
    reshade_variant: Option<(String, ReshadeVariant)>,
    /// HDR-mod's own configs, listed once the DXVK & LAA tab selects HDR-mod (`Err`: what failed,
    /// retried when returning to the tab).
    hdr_mod_configs: AsyncSlot<Result<Vec<String>, String>>,
    /// The selected game's NVIDIA driver profile, read while the DXVK & LAA tab shows, and its
    /// request generation so slower reads from an earlier tab visit are dropped.
    nvidia_profile: Option<Result<Option<ProfileState>, String>>,
    nvidia_profile_gen: u64,
    /// The My PC page: the last snapshot and the changes running.
    my_pc: MyPcState,
    /// Play tracking: running games, last played, play time (`play.rs`).
    play: play::PlayTracking,
    /// Each game's size on disk once measured (`installs.rs`), and the sizes' and the stores'
    /// watcher's state.
    sizes: HashMap<String, u64>,
    /// The keys of the sidebar's and the Library's rows near the screen: long lists build only
    /// those (`library::rows_to_build`).
    near_rows: HashSet<String>,
    /// Last Library row keys and tile game ids reported near the screen, retained across window
    /// resizes (column changes) and page switches to avoid single-frame blank-viewport flashes.
    library_near_rows: HashSet<String>,
    library_near_games: HashSet<String>,
    installs: installs::InstallsState,
    save_backups: save_backups::SaveBackupsState,
}

/// The window's title, by which a second start finds it.
const TITLE: &str = "Game Manager";
/// What a second start hands the first to play a game: `play:<game id>`.
const PLAY_REQUEST: &str = "play:";

fn main() -> ExitCode {
    // A panic ends the process at once (`panic = "abort"`): it writes the crash log first.
    gm_core::crash::install();
    // Started as administrator to change a protected game folder, ReShade's Vulkan layer or
    // NVIDIA driver settings: do that, show no window, and exit with the result (0, or a code
    // saying what failed).
    let mut args = std::env::args().skip(1);
    let first_arg = args.next();
    let elevated: Option<fn(&str) -> u32> = match first_arg.as_deref() {
        Some(gm_core::mods::FILE_OPS_ARG) => Some(gm_core::mods::run_encoded),
        Some(gm_core::mods::reshade::RESHADE_OPS_ARG) => Some(gm_core::mods::reshade::run_encoded),
        Some(gm_core::nvidia::NVIDIA_OPS_ARG) => Some(gm_core::nvidia::run_encoded),
        Some(gm_core::pc::GPU_SCHEDULING_ARG) => Some(gm_core::pc::run_gpu_scheduling),
        _ => None,
    };
    if let Some(run) = elevated {
        // Long work comes in a file, checked against its hash (see the core's `elevate`).
        let code = match gm_core::elevated_work(&args.next().unwrap_or_default()) {
            Ok(work) => run(&work),
            Err(code) => code,
        };
        std::process::exit(code as i32);
    }
    // A desktop shortcut's `--play <game id>`.
    let play = (first_arg.as_deref() == Some(gm_core::PLAY_ARG))
        .then(|| args.next())
        .flatten()
        .filter(|id| !id.trim().is_empty());
    // A second start of this program shows the first one's window instead, or hands it the
    // game to play (see `instance`).
    let request = play.as_ref().map(|id| format!("{PLAY_REQUEST}{id}"));
    let Some(_instance) = shell::instance::first(TITLE, request.as_deref()) else {
        return ExitCode::SUCCESS;
    };
    // The palette and the window's look before the window opens, so its first frame has them.
    let (appearance, windows_look, look) = settings_page::starting_look();
    let options = shell::Options {
        title: TITLE.to_owned(),
        size: (1200.0, 760.0),
        min_size: (860.0, 520.0),
        look,
        // Started to play a game: out of its way.
        minimized: play.is_some(),
    };
    let create = move |ctx: &Ctx<Message>| GameManager::create(ctx, appearance, windows_look, play);
    match shell::run(create, options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            shell::dialogs::show_start_error(&error.message());
            ExitCode::FAILURE
        }
    }
}

impl App for GameManager {
    type Message = Message;

    fn update(&mut self, message: Message, ctx: &Ctx<Message>) {
        self.handle(message, ctx);
        // A game a desktop shortcut asked for, once everything it needs is loaded.
        self.play_when_ready(ctx);
        // A game's page probes (graphics APIs, saves/config folders, LAA, ReShade) run only
        // while the game page is open, avoiding unnecessary startup disk/wiki work on Library.
        if self.page == Page::Game {
            self.request_graphics(ctx);
            if let Some(id) = self.selected.clone() {
                self.request_game_folders(&id, ctx);
            }
            self.request_laa(ctx);
            self.request_reshade(ctx);
        }
        // The icons kept whole follow the tiles near the screen, the selected game and the
        // Artwork dialog's (the page's band below may blur the selected one).
        self.want_icons(ctx);
        // The game page's background and logo, whenever another game shows.
        self.request_page_art(ctx);
        // Inline DXVK draft, NVIDIA driver profile read, and HDR-mod config list while on DXVK & LAA.
        self.sync_dxvk_tab(ctx);
        self.request_hdr_mod_configs(ctx);
        // The Upscalers and NVIDIA overrides tabs' DLLs and the overrides' draft, while open.
        self.request_upscalers(ctx);
        self.request_overrides(ctx);
        // The latest ReShade or DXVK build, for the update notice of the mod tab showing.
        self.request_mod_updates(ctx);
        // The displays the Overview's While playing card lists, whenever they are unknown, and
        // the selected game's save backups.
        self.request_displays(ctx);
        self.request_save_backups(ctx);
        // Shaders or Add-ons showing without its panel (just chosen, or after Deploy, Discard
        // changes or Apply) opens it.
        self.open_reshade_view(ctx);
    }

    fn view(&self, window: &WindowInfo) -> El<Message> {
        self.root_view(window)
    }

    /// Escape closes the topmost of a dialog, the game menu, the Sort and filters flyout, then
    /// leaves My PC or Settings.
    fn escape(&self) -> Option<Message> {
        if let Some(message) = self
            .dialog_escape()
            .or_else(|| self.menu.popup_escape())
            .or_else(|| self.filters.escape())
        {
            Some(message)
        } else {
            match self.page {
                Page::MyPc | Page::Settings => Some(Message::Page(Page::Game)),
                Page::Library | Page::Game => None,
            }
        }
    }

    /// Windows' colours or its light or dark mode changed: read them again.
    fn look_changed(&self) -> Option<Message> {
        Some(SettingsMessage::WindowsChanged.into())
    }

    /// The window came back to the front: re-read any open NVIDIA driver profile in the background.
    fn activated(&self) -> Option<Message> {
        Some(Message::WindowActivated)
    }

    /// The gamepad's own buttons: LB and RB the previous and next tab of a game's page, Start
    /// plays the selected game, View goes to Library.
    fn gamepad(&self, button: shell::gamepad::PadButton) -> Option<Message> {
        use shell::gamepad::PadButton;
        match button {
            PadButton::PreviousTab | PadButton::NextTab => {
                if self.page != Page::Game {
                    return None;
                }
                let tabs = self.shown_tabs();
                let at = tabs.iter().position(|tab| *tab == self.tab)?;
                let next = if button == PadButton::NextTab {
                    (at + 1) % tabs.len()
                } else {
                    (at + tabs.len() - 1) % tabs.len()
                };
                Some(Message::Tab(tabs[next]))
            }
            PadButton::Play => {
                let id = self.selected.clone().filter(|_| self.page == Page::Game)?;
                Some(Message::Launch { id, option: None })
            }
            PadButton::Library => Some(Message::Page(Page::Library)),
        }
    }

    /// Another start's `play:<game id>` (a desktop shortcut while the window is open).
    fn command(&self, text: &str) -> Option<Message> {
        let id = text.strip_prefix(PLAY_REQUEST)?.trim();
        (!id.is_empty()).then(|| Message::PlayRequested(id.to_owned()))
    }

    /// A game's program or its shortcut dropped anywhere on the window adds it.
    fn drop_files(&self, paths: Vec<PathBuf>) -> Option<Message> {
        self.can_add_game().then_some(Message::Dropped(paths))
    }

    /// Ctrl+F goes to the sidebar's search.
    fn search_box(&self) -> Option<&'static str> {
        Some(sidebar::SEARCH_KEY)
    }

    /// Covers and icons are decoded at the window's pixel size: made again for the new scaling.
    fn scale_changed(&self, _scale: f32) -> Option<Message> {
        Some(Message::ScaleChanged)
    }

    /// The Library's tiles near the screen: their covers are decoded, the others' dropped.
    fn near_screen(&self, keys: &std::collections::HashSet<String>) -> Option<Message> {
        Some(Message::NearScreen(keys.clone()))
    }
}

impl GameManager {
    /// Pure initial state with no startup I/O or background tasks, shared by [`Self::create`] and
    /// tests ([`Self::for_test`]).
    fn blank(appearance: Appearance, windows_look: WindowsLook, play: Option<String>) -> Self {
        Self {
            games: Vec::new(),
            search_index: Vec::new(),
            icons: icons::IconState::default(),
            query: String::new(),
            view: LibraryView::default(),
            filters: FilterState::default(),
            folded: HashSet::new(),
            selected: None,
            page: Page::Library,
            tab: GameTab::Overview,
            reshade_view: ReshadeView::Shaders,
            sidebar_width: ui::theme::SIDEBAR_WIDTH,
            launching: None,
            finding_nexus_mods: false,
            menu: MenuState::default(),
            covers: CoverState::default(),
            page_art: PageArtState::default(),
            artwork: artwork::ArtworkState::default(),
            accent_picker: settings_page::AccentPickerState::from_appearance(&appearance),
            appearance,
            windows_look,
            graphics: AsyncMap::default(),
            game_folders: AsyncMap::default(),
            open_after_lookup: None,
            scanning: false,
            error: None,
            notice: None,
            pending_play: play,
            shortcut_launch: None,
            crash: None,
            picking: false,
            modal: None,
            edit: None,
            saving: false,
            mods: ModsFile::default(),
            mod_latest: AsyncMap::default(),
            mod_job: None,
            queued_deploy: None,
            laa: AsyncMap::default(),
            reshade: AsyncMap::default(),
            reshade_panel: None,
            reshade_panel_gen: 0,
            upscalers: UpscalerState::default(),
            shader_library: None,
            addon_library: None,
            packs_downloading: HashSet::new(),
            pack_errors: HashMap::new(),
            dxvk_draft: None,
            reshade_variant: None,
            hdr_mod_configs: AsyncSlot::default(),
            nvidia_profile: None,
            nvidia_profile_gen: 0,
            my_pc: MyPcState::default(),
            play: play::PlayTracking::default(),
            sizes: HashMap::new(),
            near_rows: HashSet::new(),
            library_near_rows: HashSet::new(),
            library_near_games: HashSet::new(),
            installs: installs::InstallsState::default(),
            save_backups: save_backups::SaveBackupsState::default(),
        }
    }

    fn create(
        ctx: &Ctx<Message>,
        appearance: Appearance,
        windows_look: WindowsLook,
        play: Option<String>,
    ) -> Self {
        let mut this = Self::blank(appearance, windows_look, play);
        // The last scan's games show at once while the fresh scan runs.
        ctx.spawn_background(|| {
            Message::SnapshotLoaded(gm_core::snapshot::load().unwrap_or_default())
        });
        ctx.spawn_background(|| {
            Message::ModsLoaded(gm_core::mods::load().map_err(|e| format!("Mods: {e}")))
        });
        // A crash the last run left, shown once.
        ctx.spawn_background(|| match gm_core::crash::take() {
            Some(crash) => Message::CrashFound(crash),
            None => Message::DismissCrash,
        });
        Self::load_view(ctx);
        Self::load_play(ctx);
        this.start_installs(ctx);
        Self::read_sgdb_key(ctx);
        // The NVIDIA overrides tab shows only with an NVIDIA driver: read it now.
        this.request_driver(ctx);
        this.start_scan(ctx);
        this
    }
}

impl GameManager {
    fn start_scan(&mut self, context: &Ctx<Message>) {
        self.scanning = true;
        self.installs.last_scan = Some(std::time::Instant::now());
        context.spawn_background(|| {
            let report = gm_core::scan_all();
            // The next start shows these games at once. A cache only: failures are ignored.
            let _ = gm_core::snapshot::save(&report.games);
            let errors = report.errors.iter().map(ToString::to_string).collect();
            Message::Scanned(report.games, errors)
        });
    }

    /// Add game and dropping a game's file. Not while scanning: a scan that started before the
    /// save would drop the new game.
    fn can_add_game(&self) -> bool {
        !self.scanning && !self.picking && !matches!(self.modal, Some(Modal::AddGame(_)))
    }

    fn selected_game(&self) -> Option<&Game> {
        let id = self.selected.as_deref()?;
        self.games.iter().find(|game| game.id == id)
    }

    /// The selected game's settings draft: the one being edited while it still matches the game,
    /// else a fresh one from the game's current values.
    fn selected_draft(&self) -> Option<EditDraft> {
        Some(EditDraft::for_game(
            self.edit.as_ref(),
            self.selected_game()?,
        ))
    }

    /// Opens a URI (`https://`, `ms-settings:`, etc.) on a dedicated STA Shell thread.
    pub(crate) fn spawn_launch_uri(&mut self, uri: String, context: &Ctx<Message>) {
        if let Err(error) = context.spawn_shell(move || {
            Message::ShellDone(gm_core::launch(&Launch::Uri(uri)).map_err(|e| e.to_string()))
        }) {
            self.error = Some(format!("Could not start shell worker: {error}"));
        }
    }

    /// Opens a folder in File Explorer (optionally selecting `select`) on a dedicated STA thread.
    pub(crate) fn spawn_open_folder(
        &mut self,
        dir: PathBuf,
        select: Option<PathBuf>,
        context: &Ctx<Message>,
    ) {
        if let Err(error) = context.spawn_shell(move || {
            Message::ShellDone(
                gm_core::open_folder(&dir, select.as_deref()).map_err(|e| e.to_string()),
            )
        }) {
            self.error = Some(format!("Could not start shell worker: {error}"));
        }
    }

    /// Plays the game a desktop shortcut asked for (`pending_play`) once what Play needs is loaded:
    /// the games (the last scan's will do), the play history (whether it runs, display settings to
    /// put back) and the display choices. A missing game or a launch failure (including an async
    /// `Message::LaunchFinished` error) is shown in the error bar, and the window, opened minimized
    /// for the game, comes forward to show it.
    fn play_when_ready(&mut self, context: &Ctx<Message>) {
        let Some(id) = self.pending_play.clone() else {
            return;
        };
        if !self.play.ready
            || !self.play.choices_ready
            || !self.play.startup_restores.is_empty()
            || !self.play.restoring.is_empty()
            || self.games.is_empty() && self.scanning
        {
            return;
        }
        let known = self.games.iter().any(|game| game.id == id);
        if !known && self.scanning {
            return;
        }
        self.pending_play = None;
        if known {
            self.shortcut_launch = Some(id.clone());
            self.handle(Message::Launch { id, option: None }, context);
        } else {
            self.error = Some(
                "The shortcut's game isn't in Game Manager any more: it was uninstalled, or \
                 removed from the list. Make the shortcut again from its menu if it comes back."
                    .to_owned(),
            );
        }
        if self.error.is_some() {
            self.shortcut_launch = None;
            context.window(WindowCommand::Show);
        }
    }

    /// Starts a game on a dedicated STA Shell thread and shows "Starting…" until the launch
    /// finishes and the watcher sees it run (or a few seconds for a game it can't see). Returns
    /// `false` when the game/option is missing or fails synchronous URI validation.
    pub(crate) fn start_game(
        &mut self,
        id: &str,
        option: Option<usize>,
        warning: Option<String>,
        context: &Ctx<Message>,
    ) -> bool {
        let Some(game) = self.games.iter().find(|game| game.id == id) else {
            self.shortcut_launch.take_if(|want| want == id);
            return false;
        };
        let launch = match option {
            None => Some(game.launch.clone()),
            Some(i) => game.alt_launches.get(i).map(|alt| alt.launch.clone()),
        };
        let Some(launch) = launch else {
            self.shortcut_launch.take_if(|want| want == id);
            return false;
        };
        if let Err(error) = gm_core::validate_launch(&launch) {
            self.error = Some(error.to_string());
            if self.shortcut_launch.take_if(|want| want == id).is_some() {
                context.window(WindowCommand::Show);
            }
            return false;
        }
        self.error = None;
        self.launching = Some(id.to_owned());
        let launch_id = id.to_owned();
        if let Err(error) = context.spawn_shell(move || Message::LaunchFinished {
            id: launch_id,
            warning,
            result: gm_core::launch(&launch).map_err(|e| e.to_string()),
        }) {
            self.launching = None;
            self.error = Some(format!("Could not start game launch worker: {error}"));
            if self.shortcut_launch.take_if(|want| want == id).is_some() {
                context.window(WindowCommand::Show);
            }
            return false;
        }
        true
    }

    /// Rebuilds the pre-lowercased search index parallel to `self.games`.
    fn rebuild_search_index(&mut self) {
        self.search_index = library::search_index(&self.games);
    }

    /// Clears cached Library viewport keys whenever search/filter/sort changes the shown set so
    /// `grid_rows_to_build` immediately builds the top of the new view instead of stale rows.
    pub(crate) fn clear_library_viewport(&mut self) {
        self.library_near_rows.clear();
        self.library_near_games.clear();
    }

    /// Drops cached per-game state for games no longer in `self.games`, and closes any modal or
    /// Artwork dialog targeting a game that vanished.
    fn prune_missing_games(&mut self) {
        let ids: HashSet<&str> = self.games.iter().map(|game| game.id.as_str()).collect();
        self.icons.retain(&ids);
        self.covers.retain(&ids);
        self.page_art.retain(&ids);
        self.graphics.retain(|id| ids.contains(id.as_str()));
        self.game_folders.retain(|id| ids.contains(id.as_str()));
        self.laa.retain(|id| ids.contains(id.as_str()));
        self.reshade.retain(|id| ids.contains(id.as_str()));
        self.upscalers.found.retain(|id| ids.contains(id.as_str()));
        self.sizes.retain(|id, _| ids.contains(id.as_str()));
        self.save_backups.retain(&ids);
        self.library_near_games
            .retain(|id| ids.contains(id.as_str()));
        self.library_near_rows.retain(|key| {
            key.strip_prefix(library_page::ROW_KEY)
                .is_some_and(|id| ids.contains(id))
        });
        let modal_gone = match &self.modal {
            Some(Modal::Rename(rename)) => !ids.contains(rename.id.as_str()),
            Some(Modal::Uninstall(uninstall)) => !ids.contains(uninstall.id.as_str()),
            Some(Modal::RemoveGame(id)) => !ids.contains(id.as_str()),
            _ => false,
        };
        if modal_gone {
            self.modal = None;
        }
        let _ = self
            .dxvk_draft
            .take_if(|draft| !ids.contains(draft.game_id.as_str()));
        let _ = self
            .reshade_variant
            .take_if(|(id, _)| !ids.contains(id.as_str()));
        let _ = self
            .menu
            .open
            .take_if(|open| !ids.contains(open.id.as_str()));
        self.artwork.close_if_game_missing(&ids);
    }

    /// Shows another page. Leaving the game page drops unsaved ReShade/DXVK drafts and decoded
    /// page art textures.
    fn go_to(&mut self, page: Page, context: &Ctx<Message>) {
        if page == self.page {
            return;
        }
        if self.page == Page::Game {
            self.leave_reshade_view();
            self.dxvk_draft = None;
            self.nvidia_profile = None;
            self.page_art.clear_pictures();
        }
        self.page = page;
        if page == Page::MyPc {
            // Read afresh at each visit, as Settings or a driver may have changed things.
            self.handle_my_pc(MyPcMessage::Refresh, context);
        }
        // The While playing card's displays too (My PC may have changed them).
        if page == Page::Game {
            self.play.forget_displays();
        }
    }

    /// Selects a game and shows its page. Another game drops unsaved ReShade/DXVK drafts of the
    /// one before (the active view opens again for the new game).
    fn select(&mut self, id: String, context: &Ctx<Message>) {
        if self.selected.as_deref() != Some(id.as_str()) {
            self.leave_reshade_view();
            self.dxvk_draft = None;
            self.nvidia_profile = None;
            self.reshade_variant = None;
            // Its While playing card's displays (one may have been plugged in).
            self.play.forget_displays();
        }
        // Looked up again as the page shows: a game started since may have made its folders or
        // saves, without cancelling an in-flight lookup for the same game.
        self.game_folders.remove_if_idle(&id);
        self.save_backups.by_game.remove_if_idle(&id);
        self.selected = Some(id);
        self.go_to(Page::Game, context);
    }

    /// Opens the panel of the ReShade tab's Shaders or Add-ons view when it shows without one,
    /// once a Deploy that closed it has finished (so it reads what was saved).
    fn open_reshade_view(&mut self, context: &Ctx<Message>) {
        // A panel opened for another game than the one selected now (added, removed, rescanned)
        // is left like a click on another game leaves it.
        if let Some(panel) = &self.reshade_panel
            && panel.game.as_ref().map(|(id, _)| id.as_str()) != self.selected.as_deref()
        {
            self.leave_reshade_view();
        }
        let deploying =
            matches!(self.mod_job, Some((_, ModKind::Deploy))) || self.queued_deploy.is_some();
        if self.page != Page::Game
            || self.tab != GameTab::Reshade
            || self.reshade_panel.is_some()
            || self.selected_game().is_none()
            || deploying
        {
            return;
        }
        match self.reshade_view {
            ReshadeView::Shaders => self.open_reshade_panel("shaders", context),
            ReshadeView::Addons => self.open_reshade_panel("addons", context),
        }
    }

    /// Looks up the selected game's graphics APIs in the background, once per game.
    fn request_graphics(&mut self, context: &Ctx<Message>) {
        let Some(id) = self.selected.as_deref() else {
            return;
        };
        if !self.graphics.needs_fetch(id) {
            return;
        }
        let Some(game) = self.selected_game().cloned() else {
            return;
        };
        let Some(generation) = self.graphics.begin(game.id.clone()) else {
            return;
        };
        context.spawn_background(move || {
            let info = gm_core::graphics::detect(&game);
            Message::GraphicsDetected(generation, game.id, info)
        });
    }
}

impl GameManager {
    /// Starts a mod job for game `id`: `false`, and nothing starts, while another runs. The views
    /// disable the buttons then too; this holds whatever sends the message.
    fn begin_mod_job(&mut self, id: &str, kind: ModKind) -> bool {
        if self.mod_job.is_some() {
            return false;
        }
        self.mod_job = Some((id.to_owned(), kind));
        true
    }

    /// Looks up a game's saves and config folders in the background, unless they are known or
    /// being looked up. Reads the wiki (cached for a month) and the disk.
    fn request_game_folders(&mut self, id: &str, context: &Ctx<Message>) {
        if !self.game_folders.needs_fetch(id) {
            return;
        }
        let Some(game) = self.games.iter().find(|game| game.id == id).cloned() else {
            return;
        };
        let Some(generation) = self.game_folders.begin(game.id.clone()) else {
            return;
        };
        context.spawn_background(move || {
            let folders = gm_core::game_data::folders(&game).map_err(|e| e.to_string());
            Message::GameFoldersLoaded(generation, game.id, folders)
        });
    }

    /// Opens a game's saves or config folder, or says why it can't.
    fn open_game_folder(&mut self, id: &str, kind: FolderKind, context: &Ctx<Message>) {
        let name = self
            .games
            .iter()
            .find(|game| game.id == id)
            .map_or_else(|| id.to_owned(), |game| game.name.clone());
        match self.game_folders.get(id) {
            Some(Ok(folders)) => match folders.get(kind) {
                Folder::Found(path) => {
                    self.error = None;
                    self.spawn_open_folder(path.clone(), None, context);
                }
                other => {
                    self.error = Some(format!(
                        "{name}: {}",
                        folder_tooltip(kind, Some(&Ok(other.clone())))
                    ));
                }
            },
            Some(Err(error)) => {
                self.error = Some(format!("{name}: PCGamingWiki couldn't be reached: {error}"));
            }
            None => {}
        }
    }
}

/// What a Saves or Config button says about its folder: where it is, or why it can't be opened.
/// `state` is the folder as looked up (`None`: being looked up).
pub(crate) fn folder_tooltip(kind: FolderKind, state: Option<&Result<Folder, String>>) -> String {
    match state {
        None => "Looking it up on PCGamingWiki…".to_owned(),
        Some(Err(error)) => format!("PCGamingWiki couldn't be reached: {error}"),
        Some(Ok(Folder::Found(path))) => path.display().to_string(),
        Some(Ok(Folder::Missing(path))) => {
            format!("Not on this PC yet (start the game once): {path}")
        }
        Some(Ok(Folder::Registry(key))) => format!("Kept in the registry: {key}"),
        Some(Ok(Folder::Unlisted)) => {
            format!("PCGamingWiki lists no {} for this game", kind.noun())
        }
    }
}

/// "DirectX 11, DirectX 12".
fn api_list(apis: &[GraphicsApi]) -> String {
    apis.iter()
        .map(|api| api.label())
        .collect::<Vec<_>>()
        .join(", ")
}

/// True only for an existing directory on a local drive letter (`C:\...` or `\\?\C:\...`),
/// skipping UNC/network paths so probing never stalls the UI thread.
fn is_local_disk_dir(path: &Path) -> bool {
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    ) && path.is_dir()
}

impl GameManager {
    fn handle(&mut self, message: Message, context: &Ctx<Message>) {
        match message {
            Message::GraphicsDetected(generation, id, info) => {
                if !self.graphics.finish(id, generation, info) {
                    context.quiet();
                }
            }
            Message::GameFoldersLoaded(generation, id, folders) => {
                if !self.game_folders.finish(id.clone(), generation, folders) {
                    context.quiet();
                    return;
                }
                if let Some((_, kind)) = self.open_after_lookup.take_if(|(wanted, _)| *wanted == id)
                {
                    self.open_game_folder(&id, kind, context);
                }
            }
            Message::OpenGameFolder(id, kind) => {
                if self.game_folders.contains_key(&id) {
                    self.open_game_folder(&id, kind, context);
                } else {
                    self.open_after_lookup = Some((id.clone(), kind));
                    self.request_game_folders(&id, context);
                }
            }
            Message::Scan => self.start_scan(context),
            Message::Scanned(games, errors) => {
                self.scanning = false;
                // A scan the stores' changes started: when it lists the same games, nothing is
                // loaded again, and an error already shown stays.
                let auto = std::mem::take(&mut self.installs.auto_scan);
                if auto && errors.is_empty() && games == self.games {
                    return;
                }
                self.games = games;
                self.rebuild_search_index();
                // A program may have changed (an update, or another one chosen), and a game may
                // have made its saves folder since.
                self.laa.clear();
                self.reshade.clear();
                self.upscalers.clear_found();
                self.game_folders.clear();
                if !auto || !errors.is_empty() {
                    self.error = (!errors.is_empty()).then(|| errors.join("\n"));
                }
                self.selected = library::keep_selection(&self.games, self.selected.as_deref());
                self.tidy_view();
                self.prune_missing_games();
                if !auto && self.page == Page::Game && self.mod_job.is_none() {
                    if self.tab == GameTab::Mods
                        && matches!(self.nvidia_profile, Some(Ok(Some(_)) | Err(_)))
                        && let Some(game) = self.selected_game().cloned()
                    {
                        self.refresh_dxvk_nvidia_profile(&game, context);
                    } else if self.tab == GameTab::Nvidia {
                        self.refresh_overrides(context);
                    }
                }
                self.load_icons(self.games.clone(), true, context);
                self.load_covers(true, true, context);
                self.rewatch(context);
                self.measure_sizes(context);
            }
            Message::SnapshotLoaded(games) => {
                // Only before the first scan has listed anything; the scan then replaces it.
                if self.scanning && self.games.is_empty() && !games.is_empty() {
                    self.games = games;
                    self.rebuild_search_index();
                    self.selected = library::keep_selection(&self.games, self.selected.as_deref());
                    self.load_icons(self.games.clone(), false, context);
                    // What is on this PC already; the scan asks the network for the rest.
                    self.load_covers(false, false, context);
                    self.rewatch(context);
                }
            }
            Message::Icon(message) => self.handle_icon(message, context),
            Message::ScaleChanged => self.rescale_icons(context),
            Message::Search(query) => {
                self.query = query;
                self.clear_library_viewport();
            }
            Message::ClearSearch => {
                self.query.clear();
                self.clear_library_viewport();
            }
            Message::SearchSubmit => {
                let first = library::first_shown_indexed(
                    &self.games,
                    &self.search_index,
                    &self.query,
                    &self.view,
                    self.facts(),
                );
                if let Some(index) = first {
                    let id = self.games[index].id.clone();
                    self.select(id, context);
                }
            }
            Message::Filter(message) => self.handle_filter(message, context),
            Message::LibraryCoverSizePreview(size) => {
                self.view.cover_size = size.clamp(library::MIN_COVER_SIZE, library::MAX_COVER_SIZE);
            }
            Message::LibraryCoverSize(size) => {
                self.view.cover_size = size.clamp(library::MIN_COVER_SIZE, library::MAX_COVER_SIZE);
                self.save_library_view(context);
            }
            Message::ToggleStore(store) => {
                if !self.folded.remove(&store) {
                    self.folded.insert(store);
                }
            }
            Message::Menu(message) => self.handle_menu(message, context),
            Message::Cover(message) => self.handle_cover(message, context),
            Message::PageArt(message) => self.handle_page_art(message, context),
            Message::Artwork(message) => self.handle_artwork(*message, context),
            Message::Settings(message) => self.handle_settings(message, context),
            Message::Window(command) => context.window(command),
            Message::Page(page) => self.go_to(page, context),
            Message::Tab(tab) => {
                if tab != GameTab::Reshade {
                    self.leave_reshade_view();
                }
                if tab != GameTab::Mods {
                    self.dxvk_draft = None;
                    self.nvidia_profile = None;
                }
                self.tab = tab;
                // The game's upscaler DLLs are looked for only while these tabs show
                // (`request_upscalers`); the NVIDIA tab's hint needs them too.
                self.upscalers.open = matches!(tab, GameTab::Upscalers | GameTab::Nvidia);
            }
            Message::ReshadeView(view) => {
                if view != self.reshade_view {
                    self.leave_reshade_view();
                    self.reshade_view = view;
                }
            }
            Message::Select(Some(id)) => self.select(id, context),
            Message::Select(None) => {}
            Message::Launch { id, option } => {
                // Running already, launching already (e.g. UAC prompt open), or its display
                // settings going on: a second start isn't sent.
                if self.play.is_running(&id)
                    || self.play.is_applying(&id)
                    || self.launching.as_deref() == Some(id.as_str())
                {
                    self.shortcut_launch.take_if(|want| *want == id);
                    return;
                }
                // Display settings while playing go on first, then the game starts.
                match self.apply_display_first(&id, option, context) {
                    Ok(true) => {}
                    Ok(false) => {
                        self.start_game(&id, option, None, context);
                    }
                    Err(why) => {
                        self.start_game(&id, option, Some(why), context);
                    }
                }
            }
            Message::LaunchFinished {
                id,
                warning,
                result,
            } => {
                let from_shortcut = self.shortcut_launch.take_if(|want| *want == id).is_some();
                match result {
                    Ok(()) => {
                        if warning.is_some() {
                            self.error = warning;
                        }
                        if self.play.is_running(&id) {
                            if self.launching.as_deref() == Some(id.as_str()) {
                                self.launching = None;
                            }
                        } else {
                            let wait = if self.play.watches(&id) {
                                play::LAUNCH_WAIT
                            } else {
                                std::time::Duration::from_secs(4)
                            };
                            context.after(wait, Message::LaunchSettled(id));
                        }
                    }
                    Err(error) => {
                        self.error = Some(error);
                        if self.launching.as_deref() == Some(id.as_str()) {
                            self.launching = None;
                        }
                        self.rollback_display_restore(&id, context);
                        if from_shortcut {
                            context.window(WindowCommand::Show);
                        }
                    }
                }
            }
            Message::ShellDone(Ok(())) => context.quiet(),
            Message::ShellDone(Err(error)) => self.error = Some(error),
            Message::LaunchSettled(id) => {
                if self.launching.as_deref() == Some(id.as_str()) {
                    self.launching = None;
                }
            }
            Message::SidebarWidth(x) => {
                self.sidebar_width =
                    x.clamp(ui::theme::SIDEBAR_MIN_WIDTH, ui::theme::SIDEBAR_MAX_WIDTH);
            }
            Message::OpenFolder(id) => {
                let Some(game) = self.games.iter().find(|game| game.id == id) else {
                    return;
                };
                if let Some(dir) = &game.install_dir {
                    self.spawn_open_folder(dir.clone(), game.program.clone(), context);
                }
            }
            Message::OpenWiki(id) => {
                let Some(game) = self.games.iter().find(|game| game.id == id) else {
                    return;
                };
                self.spawn_launch_uri(gm_core::pcgamingwiki::page_url(game), context);
            }
            Message::OpenNexusMods(id) => {
                let Some(game) = self.games.iter().find(|game| game.id == id) else {
                    return;
                };
                if self.finding_nexus_mods {
                    return;
                }
                self.finding_nexus_mods = true;
                let game = game.clone();
                // Reads games.json and the game's folder, and may download Nexus's list.
                context.spawn_background(move || {
                    Message::NexusModsFound(gm_core::nexus_mods::page_url(&game))
                });
            }
            Message::NexusModsFound(url) => {
                self.finding_nexus_mods = false;
                self.spawn_launch_uri(url, context);
            }
            Message::ModsLoaded(Ok(mods)) => {
                self.mods = mods;
                self.filters.mods_ready = true;
                self.dxvk_draft = None;
                self.reshade_variant = None;
                // The LAA status depends on what mods.json says was patched, ReShade's on
                // whether it lists DXVK, the upscalers' on what was swapped.
                self.laa.clear();
                self.reshade.clear();
                self.upscalers.clear_found();
            }
            Message::ModLatest(generation, line, latest) => {
                if !self.mod_latest.finish(line, generation, latest) {
                    context.quiet();
                }
            }
            Message::ModsLoaded(Err(e)) => {
                self.filters.mods_ready = true;
                self.error = Some(e);
            }
            Message::InstallDxvk => {
                let Some(game) = self.selected_game().cloned() else {
                    return;
                };
                let Some(api) = self.mod_api(&game) else {
                    return;
                };
                let draft = self.dxvk_draft_for(&game);
                if !self.begin_mod_job(&game.id, ModKind::Dxvk) {
                    return;
                }
                context.spawn_background(move || {
                    let done = dxvk::install_with(
                        &game,
                        api,
                        draft.settings.variant,
                        draft.settings.config,
                        draft.settings.nvidia,
                    );
                    Message::ModJobDone(done.map_err(|e| e.to_string()))
                });
            }
            Message::MigrateDxvkAndReshade => {
                let Some(game) = self.selected_game().cloned() else {
                    return;
                };
                let Some(api) = self.mod_api(&game) else {
                    return;
                };
                let draft = self.dxvk_draft_for(&game);
                if !self.begin_mod_job(&game.id, ModKind::Dxvk) {
                    return;
                }
                context.spawn_background(move || {
                    let done = reshade::migrate_to_layer_with_dxvk(
                        &game,
                        api,
                        draft.settings.variant,
                        draft.settings.config,
                        draft.settings.nvidia,
                    );
                    Message::ModJobDone(done.map_err(|e| e.to_string()))
                });
            }
            Message::OpenDxvkConfig => {
                let Some(folder) = self
                    .selected_game()
                    .and_then(|game| self.mods.dxvk(&game.id))
                    .and_then(|state| state.installed.as_ref())
                    .map(|installed| installed.folder.clone())
                else {
                    return;
                };
                if let Err(error) = context.spawn_shell(move || {
                    let conf = folder.join("dxvk.conf");
                    let select = conf.is_file().then_some(conf.as_path());
                    Message::ShellDone(
                        gm_core::open_folder(&folder, select).map_err(|e| e.to_string()),
                    )
                }) {
                    self.error = Some(format!("Could not start shell worker: {error}"));
                }
            }
            Message::UninstallDxvk(id) => {
                let Some(game) = self.games.iter().find(|game| game.id == id).cloned() else {
                    return;
                };
                if !self.begin_mod_job(&game.id, ModKind::Dxvk) {
                    return;
                }
                context.spawn_background(move || {
                    Message::ModJobDone(dxvk::uninstall(&game).map_err(|e| e.to_string()))
                });
            }
            Message::ModJobDone(done) => {
                let finished = self.mod_job.take();
                if let Some((job_game, job_kind)) = finished {
                    if job_kind == ModKind::Dxvk
                        && self
                            .dxvk_draft
                            .as_ref()
                            .is_some_and(|draft| draft.game_id == job_game)
                    {
                        self.dxvk_draft = None;
                    }
                    if matches!(job_kind, ModKind::Dxvk | ModKind::Overrides)
                        && self.selected.as_deref() == Some(job_game.as_str())
                    {
                        if self.page == Page::Game
                            && self.tab == GameTab::Mods
                            && self
                                .dxvk_draft
                                .as_ref()
                                .is_some_and(|draft| draft.game_id == job_game)
                            && let Some(game) = self.selected_game().cloned()
                        {
                            self.reload_dxvk_nvidia_profile(&game, context);
                        } else {
                            self.nvidia_profile = None;
                            self.nvidia_profile_gen += 1;
                        }
                    }
                    if matches!(job_kind, ModKind::Reshade | ModKind::Dxvk)
                        && self
                            .reshade_variant
                            .as_ref()
                            .is_some_and(|(id, _)| *id == job_game)
                    {
                        self.reshade_variant = None;
                    }
                }
                if let Some((settings, to)) = self.queued_deploy.take() {
                    self.save_and_deploy(settings, to, context);
                }
                self.laa.clear();
                self.reshade.clear();
                self.upscaler_job_done(context);
                // An install remembered the build it got: read the notices again (from the cache).
                self.mod_latest.clear();
                match done {
                    Ok(mods) => self.mods = mods,
                    Err(e) => {
                        self.error = Some(e);
                        // A job may have saved part of its work before it failed.
                        context.spawn_background(|| {
                            Message::ModsLoaded(
                                gm_core::mods::load().map_err(|e| format!("Mods: {e}")),
                            )
                        });
                    }
                }
            }
            Message::OpenModPage(page) => {
                self.spawn_launch_uri(page, context);
            }
            Message::ShowDxvkInfo => self.modal = Some(Modal::Mod(ModDialog::Info)),
            Message::ShowLaaInfo => self.modal = Some(Modal::Mod(ModDialog::LaaInfo)),
            Message::LaaLoaded(generation, id, status) => {
                if !self.laa.finish(id, generation, status) {
                    context.quiet();
                }
            }
            Message::EnableLaa | Message::RestoreLaa => {
                let Some(game) = self.selected_game().cloned() else {
                    return;
                };
                let enable = matches!(message, Message::EnableLaa);
                if !self.begin_mod_job(&game.id, ModKind::Laa) {
                    return;
                }
                context.spawn_background(move || {
                    let done = if enable {
                        laa::enable(&game)
                    } else {
                        laa::restore(&game)
                    };
                    Message::ModJobDone(done.map_err(|e| e.to_string()))
                });
            }
            Message::NvidiaLoaded(generation, id, read) => {
                let matches_tab = self.page == Page::Game
                    && self.tab == GameTab::Mods
                    && self.selected.as_deref() == Some(id.as_str());
                if generation == self.nvidia_profile_gen && matches_tab {
                    if self.nvidia_profile.as_ref() == Some(&read) {
                        context.quiet();
                    }
                    self.nvidia_profile = Some(read);
                } else {
                    context.quiet();
                }
            }
            Message::WindowActivated => {
                context.quiet();
                if self.page == Page::Game && self.mod_job.is_none() {
                    if self.tab == GameTab::Mods
                        && matches!(self.nvidia_profile, Some(Ok(Some(_)) | Err(_)))
                        && let Some(game) = self.selected_game().cloned()
                    {
                        self.refresh_dxvk_nvidia_profile(&game, context);
                    } else if self.tab == GameTab::Nvidia {
                        self.refresh_overrides(context);
                    }
                }
            }
            Message::DxvkSettingsEdited(edit) => {
                let Some(game) = self.selected_game().cloned() else {
                    return;
                };
                let saved = self.mods.dxvk(&game.id).cloned().unwrap_or_default();
                let draft = self
                    .dxvk_draft
                    .get_or_insert_with(|| DxvkDraft::for_game(&game.id, &saved));
                if draft.game_id != game.id {
                    *draft = DxvkDraft::for_game(&game.id, &saved);
                }
                draft.edit(edit);
            }
            Message::SaveDxvkConfig => {
                let Some(game) = self.selected_game().cloned() else {
                    return;
                };
                let draft = self.dxvk_draft_for(&game);
                let api = self.mod_api(&game);
                if !self.begin_mod_job(&game.id, ModKind::Dxvk) {
                    return;
                }
                context.spawn_background(move || {
                    let saved = dxvk::save_settings(
                        &game,
                        api,
                        draft.settings.variant,
                        draft.settings.config,
                        draft.settings.nvidia,
                    );
                    Message::ModJobDone(saved.map_err(|e| e.to_string()))
                });
            }
            Message::DiscardDxvkConfig => {
                let Some(game) = self.selected_game().cloned() else {
                    return;
                };
                let saved = self.mods.dxvk(&game.id).cloned().unwrap_or_default();
                if let Some(draft) = self
                    .dxvk_draft
                    .as_mut()
                    .filter(|draft| draft.game_id == game.id)
                {
                    draft.discard_config(&saved);
                }
            }
            Message::HdrModConfigsLoaded(generation, configs) => {
                if !self.hdr_mod_configs.finish(generation, configs) {
                    context.quiet();
                }
            }
            message @ (Message::ShaderLibraryLoaded(..)
            | Message::ShaderPackChecked(..)
            | Message::ShaderEffectChecked(..)
            | Message::ShaderPackExpanded(_)
            | Message::ShaderExpandAll
            | Message::ShaderDeselectAll
            | Message::ShaderSearch(_)
            | Message::ShaderFilter(_)
            | Message::ShaderPackDownloaded(..)
            | Message::DeployShaders
            | Message::CloseReshadePanel
            | Message::ProfileLoad(_)
            | Message::ProfileRename(_)
            | Message::ProfileRenameText(_)
            | Message::ProfileRenamed
            | Message::ProfileDelete(_)
            | Message::ProfileSave
            | Message::ProfileNew
            | Message::ProfilesSaved(_)
            | Message::ExportShaders
            | Message::ShadersExported(_)
            | Message::ImportShaders
            | Message::ImportPicked(_)
            | Message::ShadersImported(_)
            | Message::OpenCustomFolder) => self.handle_shaders(message, context),
            message @ (Message::AddonLibraryLoaded(..)
            | Message::AddonSwitched(..)
            | Message::OpenAddonFolder
            | Message::CloseAddons) => self.handle_addons(message, context),
            message @ (Message::ReshadeTargetChosen(_) | Message::UseSharedChoice) => {
                self.handle_target(message, context);
            }
            Message::Upscalers(message) => self.handle_upscalers(*message, context),
            Message::MyPc(message) => self.handle_my_pc(*message, context),
            Message::Play(message) => self.handle_play(message, context),
            Message::Installs(message) => self.handle_installs(message, context),
            Message::NearScreen(keys) => {
                let near_tiles = covers::near_tiles(&keys);
                let lib_rows: HashSet<String> = keys
                    .iter()
                    .filter(|key| key.starts_with(library_page::ROW_KEY))
                    .cloned()
                    .collect();
                if self.page == Page::Library {
                    if !lib_rows.is_empty() {
                        self.library_near_rows = lib_rows;
                    }
                    if !near_tiles.is_empty() {
                        self.library_near_games = near_tiles.clone();
                    }
                }
                self.handle_cover(covers::CoverMessage::Near(near_tiles), context);
                let rows: HashSet<String> = keys
                    .into_iter()
                    .filter(|key| {
                        key.starts_with(sidebar::ROW_KEY) || key.starts_with(library_page::ROW_KEY)
                    })
                    .collect();
                // Only a long list builds by them: else nothing shown changes.
                let long = self.shown_games().len() > library::VIRTUAL_FROM;
                if rows == self.near_rows || !long {
                    context.quiet();
                }
                self.near_rows = rows;
            }
            Message::SaveBackup(message) => self.handle_save_backups(message, context),
            Message::ReshadeLoaded(generation, id, status) => {
                if !self.reshade.finish(id, generation, status) {
                    context.quiet();
                }
            }
            Message::InstallReshade => {
                let Some(game) = self.selected_game().cloned() else {
                    return;
                };
                let Some(api) = self.mod_api(&game) else {
                    return;
                };
                let variant = self.effective_reshade_variant(&game);
                if !self.begin_mod_job(&game.id, ModKind::Reshade) {
                    return;
                }
                context.spawn_background(move || {
                    Message::ModJobDone(
                        reshade::install_variant(&game, api, variant).map_err(|e| e.to_string()),
                    )
                });
            }
            Message::SwitchReshadeStable => {
                let Some(game) = self.selected_game().cloned() else {
                    return;
                };
                let Some(api) = self.mod_api(&game) else {
                    return;
                };
                self.reshade_variant = Some((game.id.clone(), ReshadeVariant::Stable));
                if !self.begin_mod_job(&game.id, ModKind::Reshade) {
                    return;
                }
                context.spawn_background(move || {
                    Message::ModJobDone(
                        reshade::install_variant(&game, api, ReshadeVariant::Stable)
                            .map_err(|e| e.to_string()),
                    )
                });
            }
            Message::UninstallReshade(id) => {
                let Some(game) = self.games.iter().find(|game| game.id == id).cloned() else {
                    return;
                };
                if !self.begin_mod_job(&game.id, ModKind::Reshade) {
                    return;
                }
                context.spawn_background(move || {
                    Message::ModJobDone(reshade::uninstall(&game).map_err(|e| e.to_string()))
                });
            }
            Message::OpenReshadeFolder => {
                let Some(folder) = self
                    .selected_game()
                    .and_then(|game| self.mods.reshade(&game.id))
                    .and_then(|state| state.installed.as_ref())
                    .map(|installed| installed.folder.clone())
                else {
                    return;
                };
                self.spawn_open_folder(folder, None, context);
            }
            Message::ShowReshadeInfo => self.modal = Some(Modal::Mod(ModDialog::ReshadeInfo)),
            Message::ReshadeVariantChosen(index) => {
                if let (Some(game), Some(&chosen)) = (
                    self.selected_game(),
                    index.and_then(|index| ReshadeVariant::ALL.get(index)),
                ) {
                    self.reshade_variant = Some((game.id.clone(), chosen));
                }
            }
            Message::AskFirst(confirm) => {
                self.modal = Some(Modal::Mod(ModDialog::Confirm(confirm)));
            }
            Message::ModDialogClosed(result) => {
                let Some(Modal::Mod(dialog)) =
                    self.modal.take_if(|modal| matches!(modal, Modal::Mod(_)))
                else {
                    return;
                };
                if result != DialogResult::Primary {
                    return;
                }
                if let ModDialog::Confirm(confirm) = dialog {
                    // A removal said yes to: what it asked about now runs.
                    self.handle(*confirm.then, context);
                }
            }
            Message::EditField(field, value) => {
                if let Some(mut draft) = self.selected_draft() {
                    draft.fields.set(field, value);
                    self.edit = Some(draft);
                }
            }
            Message::EditChoice(choice, Some(index)) => {
                if let Some(mut draft) = self.selected_draft() {
                    draft.fields.choose(choice, index);
                    self.edit = Some(draft);
                }
            }
            Message::EditChoice(_, None) => {}
            Message::BrowseEdit(field) => {
                let (Some(game), Some(draft)) = (self.selected_game(), self.selected_draft())
                else {
                    return;
                };
                // Opens where the field's program is (probing only local disk folders so an
                // unreachable UNC path never stalls the UI thread), else in the install folder.
                let current = PathBuf::from(draft.fields.get(field).trim());
                let folder = current
                    .parent()
                    .filter(|dir| is_local_disk_dir(dir))
                    .map(Path::to_path_buf)
                    .or_else(|| game.install_dir.clone());
                let mut picker = match field {
                    EditField::Launch => FilePicker::new()
                        .title(format!("Choose the program Play starts for {}", game.name))
                        .filter_extensions("Programs", ["exe", "bat", "cmd"]),
                    _ => FilePicker::new()
                        .title(format!("Choose the .exe of {}", game.name))
                        .filter_extensions("Programs", ["exe"]),
                };
                if let Some(folder) = folder {
                    picker = picker.folder(folder);
                }
                picker.request(context, move |picked| {
                    let picked = picked.map_err(|e| format!("could not choose a program: {e}"));
                    Message::EditPathPicked(field, picked)
                });
                self.picking = true;
            }
            Message::EditPathPicked(field, Ok(Some(path))) => {
                self.picking = false;
                if let Some(mut draft) = self.selected_draft() {
                    draft.fields.set(field, path.display().to_string());
                    self.edit = Some(draft);
                }
            }
            Message::EditPathPicked(_, Ok(None)) => self.picking = false,
            Message::EditPathPicked(_, Err(e)) => {
                self.picking = false;
                self.error = Some(e);
            }
            Message::SaveEdits => {
                let (Some(game), Some(draft)) = (self.selected_game(), self.selected_draft())
                else {
                    return;
                };
                let id = game.id.clone();
                let edits = draft.edits(game.edits.clone().unwrap_or_default());
                self.saving = true;
                // Checking the paths and writing the file are disk work.
                context.spawn_background(move || {
                    let saved = gm_core::config::check_edit_paths(&edits)
                        .and_then(|()| gm_core::config::save_edits(&id, &edits))
                        .map_err(|e| e.to_string());
                    Message::EditsSaved(saved)
                });
            }
            Message::CancelEdits => self.edit = None,
            Message::ResetEdits => {
                let Some(id) = self.selected.clone() else {
                    return;
                };
                self.saving = true;
                context.spawn_background(move || {
                    Message::EditsSaved(
                        gm_core::config::clear_edits(&id).map_err(|e| e.to_string()),
                    )
                });
            }
            Message::EditsSaved(result) => {
                self.saving = false;
                match result {
                    // The scan applies the edits everywhere: name and order, Play, bitness.
                    Ok(()) => {
                        self.edit = None;
                        self.start_scan(context);
                    }
                    Err(e) => self.error = Some(e),
                }
            }
            Message::DismissError => self.error = None,
            Message::CrashFound(crash) => self.crash = Some(crash),
            Message::DismissCrash => self.crash = None,
            Message::DismissNotice => self.notice = None,
            Message::PlayRequested(id) => self.pending_play = Some(id),
            Message::CreateShortcut(id) => {
                let Some(game) = self.games.iter().find(|game| game.id == id).cloned() else {
                    return;
                };
                context.spawn_background(move || {
                    let made = std::env::current_exe()
                        .map_err(|e| e.to_string())
                        .and_then(|app| {
                            gm_core::create_desktop_shortcut(&game, &app).map_err(|e| e.to_string())
                        });
                    Message::ShortcutMade(game.name, made)
                });
            }
            Message::ShortcutMade(name, Ok(link)) => {
                self.notice = Some((
                    format!("Shortcut to {name} made"),
                    format!(
                        "{} starts it through Game Manager, with its display settings while playing.",
                        link.display()
                    ),
                ));
            }
            Message::ShortcutMade(name, Err(error)) => {
                self.error = Some(format!("The shortcut to {name} wasn't made: {error}"));
            }
            Message::AddGame => {
                // Owned by the app's window, which is disabled while the dialog is open.
                FilePicker::new()
                    .title("Choose the game's program")
                    .filter_extensions("Programs", ["exe", "bat", "cmd"])
                    .filter_all()
                    .request(context, |picked| {
                        Message::ProgramPicked(
                            picked.map_err(|e| format!("could not choose a program: {e}")),
                        )
                    });
                self.picking = true;
            }
            Message::ProgramPicked(Ok(Some(program))) => {
                // The suggested name comes from the program's version information on disk.
                context.spawn_background(move || {
                    Message::DraftReady(Ok(NewGame::from_program(program)))
                });
            }
            Message::ProgramPicked(Ok(None)) => self.picking = false,
            Message::ProgramPicked(Err(e)) => {
                self.picking = false;
                self.error = Some(e);
            }
            Message::Dropped(paths) => {
                // Drops are taken only while a game can be added.
                if !self.can_add_game() {
                    return;
                }
                self.picking = true;
                // Reading a shortcut uses COM and the disk.
                context.spawn_background(move || {
                    Message::DraftReady(NewGame::from_dropped(&paths).map_err(|e| e.to_string()))
                });
            }
            Message::DraftReady(ready) => {
                self.picking = false;
                match ready {
                    Ok(game) => {
                        if self.modal.is_none() {
                            self.modal = Some(Modal::AddGame(game));
                        }
                    }
                    Err(e) => self.error = Some(e),
                }
            }
            Message::DraftName(name) => {
                if let Some(Modal::AddGame(draft)) = &mut self.modal {
                    draft.name = name;
                }
            }
            Message::DraftArgs(args) => {
                if let Some(Modal::AddGame(draft)) = &mut self.modal {
                    draft.args = args;
                }
            }
            Message::DraftClosed(result) => {
                if let Some(Modal::AddGame(draft)) = self
                    .modal
                    .take_if(|modal| matches!(modal, Modal::AddGame(_)))
                    && result == DialogResult::Primary
                {
                    context.spawn_background(move || {
                        let added = gm_core::custom::add(&draft).map_err(|e| e.to_string());
                        let added = added.map(|custom| {
                            // As a scan would: program, icon and architecture.
                            let mut game = custom.to_game();
                            gm_core::complete_game(&mut game);
                            Box::new(game)
                        });
                        Message::CustomGameAdded(added)
                    });
                }
            }
            Message::CustomGameAdded(Ok(game)) => {
                let game = *game;
                // Show the new game even when the current search or filters would hide it.
                let one = std::slice::from_ref(&game);
                if library::shown(one, &self.query, &self.view, self.facts()).is_empty() {
                    self.query.clear();
                    library::clear(&mut self.view);
                    self.clear_library_viewport();
                }
                self.selected = Some(game.id.clone());
                self.load_icons(vec![game.clone()], false, context);
                self.games.push(game);
                gm_core::sort_games(&mut self.games);
                self.rebuild_search_index();
                self.load_covers(true, false, context);
                self.rewatch(context);
            }
            Message::RemoveGame(id) => self.modal = Some(Modal::RemoveGame(id)),
            Message::RemoveClosed(result) => {
                if let Some(Modal::RemoveGame(id)) = self
                    .modal
                    .take_if(|modal| matches!(modal, Modal::RemoveGame(_)))
                    && result == DialogResult::Primary
                {
                    // A pinned one leaves quick access too, and its cover and page art go.
                    let game = self.games.iter().find(|game| game.id == id).cloned();
                    let pinned = game.as_ref().is_some_and(|game| game.pinned.is_some());
                    context.spawn_background(move || {
                        let removed = gm_core::custom::remove(&id).and_then(|()| {
                            if let Some(game) = &game {
                                gm_core::covers::clear_own(game)?;
                                for part in gm_core::page_art::Part::ALL {
                                    gm_core::page_art::clear_own(&game.id, part)?;
                                }
                            }
                            if pinned {
                                gm_core::config::set_pinned(&id, false)
                            } else {
                                Ok(())
                            }
                        });
                        Message::CustomGameRemoved(removed.map(|()| id).map_err(|e| e.to_string()))
                    });
                }
            }
            Message::CustomGameRemoved(Ok(id)) => {
                self.games.retain(|game| game.id != id);
                self.rebuild_search_index();
                self.prune_missing_games();
                self.selected = library::keep_selection(&self.games, self.selected.as_deref());
                self.tidy_view();
                self.rewatch(context);
            }
            Message::CustomGameAdded(Err(e)) | Message::CustomGameRemoved(Err(e)) => {
                self.error = Some(e);
            }
        }
    }
}

#[cfg(test)]
impl GameManager {
    /// Constructs a blank `GameManager` without running startup background scans or disk I/O,
    /// for deterministic state-machine tests driven with `Ctx::headless()`.
    pub(crate) fn for_test() -> Self {
        Self::blank(Appearance::default(), WindowsLook::default(), None)
    }
}

#[cfg(test)]
pub(crate) fn test_game(id: &str, name: &str, store: Store) -> Game {
    Game {
        id: id.into(),
        name: name.into(),
        store,
        install_dir: Some(PathBuf::from(format!(r"C:\Games\{name}"))),
        launch: Launch::Uri(format!("steam://run/{id}")),
        alt_launches: Vec::new(),
        icon: None,
        program: Some(PathBuf::from(format!(r"C:\Games\{name}\game.exe"))),
        arch: Some(gm_core::Arch::X64),
        pinned: None,
        hidden: false,
        installed: None,
        edits: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_mod_drafts_prune_when_game_vanishes_and_confirm_targets_its_own_game() {
        let ctx = Ctx::headless();
        let mut app = GameManager::for_test();
        let alpha = test_game("steam:10", "Alpha", Store::Steam);
        let beta = test_game("steam:20", "Beta", Store::Steam);
        app.update(
            Message::Scanned(vec![alpha.clone(), beta.clone()], Vec::new()),
            &ctx,
        );
        app.update(Message::Select(Some(beta.id.clone())), &ctx);
        app.update(Message::Tab(GameTab::Mods), &ctx);
        assert_eq!(app.selected.as_deref(), Some("steam:20"));
        assert!(matches!(
            app.dxvk_draft.as_ref(),
            Some(draft) if draft.game_id == "steam:20"
        ));

        // Rescan removes Beta -> selection moves to Alpha and Beta's inline DXVK draft is pruned.
        app.update(Message::Scanned(vec![alpha.clone()], Vec::new()), &ctx);
        assert_eq!(app.selected.as_deref(), Some("steam:10"));
        assert!(matches!(
            app.dxvk_draft.as_ref(),
            Some(draft) if draft.game_id == "steam:10"
        ));

        // When Beta is present and a Confirm uninstall dialog targets Beta, confirming still
        // targets Beta even if selection moves to Alpha.
        app.update(
            Message::Scanned(vec![alpha.clone(), beta.clone()], Vec::new()),
            &ctx,
        );
        app.update(Message::Select(Some(beta.id.clone())), &ctx);
        app.update(
            Message::AskFirst(mods_view::Confirm {
                title: "Uninstall ReShade?".into(),
                text: String::new(),
                action: "Uninstall",
                then: Box::new(Message::UninstallReshade("steam:20".into())),
            }),
            &ctx,
        );
        app.selected = Some(alpha.id.clone());
        app.update(Message::ModDialogClosed(DialogResult::Primary), &ctx);
        assert_eq!(app.mod_job, Some(("steam:20".to_owned(), ModKind::Reshade)));
    }

    #[test]
    fn page_game_probes_defer_on_library_and_leaving_evicts_page_art() {
        let ctx = Ctx::headless();
        let mut app = GameManager::for_test();
        let mut retro = test_game("steam:220", "Half-Life 2", Store::Steam);
        retro.arch = Some(gm_core::Arch::X86);

        // Staying on Page::Library after a scan must NOT fire per-game Page::Game probes.
        assert_eq!(app.page, Page::Library);
        app.update(Message::Scanned(vec![retro.clone()], Vec::new()), &ctx);
        assert_eq!(app.selected.as_deref(), Some("steam:220"));
        assert!(!app.graphics.has_pending());
        assert!(!app.game_folders.has_pending());
        assert!(!app.laa.has_pending());
        assert!(!app.reshade.has_pending());

        // Navigating to Page::Game immediately triggers all 4 probes for the 32-bit game.
        app.update(Message::Page(Page::Game), &ctx);
        assert!(app.graphics.is_pending("steam:220"));
        assert!(app.game_folders.is_pending("steam:220"));
        assert!(app.laa.is_pending("steam:220"));
        assert!(app.reshade.is_pending("steam:220"));

        // Load a decoded hero texture into page_art, then leave Page::Game -> evicted.
        let pic = std::sync::Arc::new(ui::image::Picture {
            width: 4,
            height: 4,
            pixels: vec![0xFF; 64],
        });
        app.page_art.seed_background_for_test("steam:220", pic);
        assert!(app.page_art.shown("steam:220").background.is_some());
        app.update(Message::Page(Page::Library), &ctx);
        assert!(app.page_art.shown("steam:220").background.is_none());
    }

    #[test]
    fn scanned_prunes_uninstalled_games_and_updates_search_index() {
        let ctx = Ctx::headless();
        let mut app = GameManager::for_test();
        let gone = test_game("steam:10", "Counter-Strike", Store::Steam);
        let kept = test_game("steam:400", "Portal", Store::Steam);

        app.update(
            Message::Scanned(vec![gone.clone(), kept.clone()], Vec::new()),
            &ctx,
        );
        app.graphics.insert_ready("steam:10".into(), None);
        app.graphics.insert_ready("steam:400".into(), None);
        app.sizes.insert("steam:10".into(), 500);
        app.sizes.insert("steam:400".into(), 900);

        // Next scan drops steam:10 -> cached maps are pruned and search_index stays in sync.
        app.update(Message::Scanned(vec![kept], Vec::new()), &ctx);
        assert!(!app.graphics.contains_key("steam:10"));
        assert!(app.graphics.contains_key("steam:400"));
        assert!(!app.sizes.contains_key("steam:10"));
        assert_eq!(app.sizes.get("steam:400"), Some(&900));
        assert_eq!(app.search_index.len(), 1);

        // SearchSubmit uses the rebuilt index to select Portal and switch to Page::Game.
        app.update(Message::Search("portal".into()), &ctx);
        app.update(Message::SearchSubmit, &ctx);
        assert_eq!(app.selected.as_deref(), Some("steam:400"));
        assert_eq!(app.page, Page::Game);
    }

    #[test]
    fn all_pages_and_tabs_build_and_lay_out_cleanly() {
        struct FixedMeasure;
        impl ui::layout::Measure for FixedMeasure {
            fn text(&self, spec: &ui::el::TextSpec, max_width: f32) -> (f32, f32) {
                let width = spec.text.chars().count() as f32 * 7.0;
                if !spec.wrap || width <= max_width {
                    (width, 16.0)
                } else {
                    let lines = (width / max_width.max(7.0)).ceil();
                    (max_width, lines * 16.0)
                }
            }
        }

        let ctx = Ctx::headless();
        let mut app = GameManager::for_test();
        let g1 = test_game("steam:220", "Half-Life 2", Store::Steam);
        let g2 = test_game("epic:aw2", "Alan Wake II", Store::Epic);
        app.update(Message::Scanned(vec![g1, g2], Vec::new()), &ctx);
        app.selected = Some("steam:220".into());

        let window = WindowInfo {
            size: (1180.0, 760.0),
            maximized: false,
        };
        let scrolls = HashMap::new();
        let layout_page = |app: &GameManager| {
            let root = app.view(&window);
            let placed = ui::layout::Layout::new(&FixedMeasure, &scrolls)
                .place(&root, ui::el::Rect::new(0.0, 0.0, 1180.0, 760.0));
            assert_eq!(placed.rect.w, 1180.0);
            assert_eq!(placed.rect.h, 760.0);
            assert!(!placed.children.is_empty());
        };

        for page in [Page::Library, Page::MyPc, Page::Settings] {
            app.page = page;
            layout_page(&app);
        }
        app.page = Page::Game;
        for tab in [
            GameTab::Overview,
            GameTab::Reshade,
            GameTab::Mods,
            GameTab::Upscalers,
            GameTab::Nvidia,
        ] {
            app.tab = tab;
            layout_page(&app);
        }
    }

    #[test]
    fn cover_size_slider_stays_stationary_while_dragging_across_default() {
        struct FixedMeasure;
        impl ui::layout::Measure for FixedMeasure {
            fn text(&self, spec: &ui::el::TextSpec, max_width: f32) -> (f32, f32) {
                let width = spec.text.chars().count() as f32 * 7.0;
                if !spec.wrap || width <= max_width {
                    (width, 16.0)
                } else {
                    let lines = (width / max_width.max(7.0)).ceil();
                    (max_width, lines * 16.0)
                }
            }
        }

        fn find_placed(placed: &ui::layout::Placed, id: u64) -> Option<ui::el::Rect> {
            if placed.id == id {
                return Some(placed.rect);
            }
            placed.children.iter().find_map(|c| find_placed(c, id))
        }

        fn find_by_name<'a>(
            el: &'a ui::el::El<Message>,
            name: &str,
        ) -> Option<&'a ui::el::El<Message>> {
            if el.name.as_deref() == Some(name) {
                return Some(el);
            }
            el.children.iter().find_map(|c| find_by_name(c, name))
        }

        let ctx = Ctx::headless();
        let mut app = GameManager::for_test();
        let g1 = test_game("steam:220", "Half-Life 2", Store::Steam);
        let g2 = test_game("epic:aw2", "Alan Wake II", Store::Epic);
        app.update(Message::Scanned(vec![g1, g2], Vec::new()), &ctx);
        app.page = Page::Library;

        let window = WindowInfo {
            size: (1180.0, 760.0),
            maximized: false,
        };
        let scrolls = HashMap::new();
        let slider_id = ui::layout::key_id("library:cover-size");
        let measure_at = |app: &mut GameManager, size: u32| {
            app.update(Message::LibraryCoverSizePreview(size), &ctx);
            let root = app.view(&window);
            let reset = find_by_name(&root, "Reset cover size").expect("reset button present");
            let reset_enabled = reset.enabled;
            let placed = ui::layout::Layout::new(&FixedMeasure, &scrolls)
                .place(&root, ui::el::Rect::new(0.0, 0.0, 1180.0, 760.0));
            let rect = find_placed(&placed, slider_id).expect("cover size slider placed");
            (rect, reset_enabled)
        };

        let (rect_100, reset_100) = measure_at(&mut app, library::DEFAULT_COVER_SIZE);
        assert!(!reset_100, "Reset button should be disabled at 100%");
        for size in [99, 50, 101, 140] {
            let (rect, reset_enabled) = measure_at(&mut app, size);
            assert!(reset_enabled, "Reset button should be enabled at {size}%");
            assert_eq!(
                rect, rect_100,
                "cover size slider rect must stay fixed at {size}% so live dragging never shifts"
            );
        }
    }

    #[test]
    fn modal_priority_escape_and_dialog_open_stay_aligned() {
        use game_menu::MenuAction;

        let ctx = Ctx::headless();
        let mut app = GameManager::for_test();
        let g1 = test_game("custom:1", "Demo", Store::Custom);
        app.update(Message::Scanned(vec![g1], Vec::new()), &ctx);
        assert!(app.dialog_escape().is_none());
        assert!(!app.dialog_open());

        // Each mutually exclusive `Modal` variant sets `dialog_open()`, has a matching Escape
        // action, and closes cleanly on Escape.
        type Opener = fn(&mut GameManager, &Ctx<Message>);
        let openers: [(&str, Opener); 5] = [
            ("Rename", |app, ctx| {
                app.update(
                    MenuMessage::Open("custom:1".into(), (10.0, 10.0)).into(),
                    ctx,
                );
                app.update(MenuMessage::Pick(MenuAction::Rename).into(), ctx);
            }),
            ("Uninstall", |app, ctx| {
                app.update(
                    MenuMessage::UninstallRoute(
                        "custom:1".into(),
                        Some(gm_core::uninstall::Route::Steam("220".into())),
                    )
                    .into(),
                    ctx,
                );
            }),
            ("AddGame", |app, _| {
                app.modal = Some(Modal::AddGame(NewGame {
                    name: "New".into(),
                    program: PathBuf::from(r"C:\Games\New\new.exe"),
                    args: String::new(),
                    icon: None,
                }));
            }),
            ("RemoveGame", |app, ctx| {
                app.update(Message::RemoveGame("custom:1".into()), ctx);
            }),
            ("Mod", |app, ctx| {
                app.update(Message::ShowDxvkInfo, ctx);
            }),
        ];

        for (label, open) in openers {
            open(&mut app, &ctx);
            assert!(app.modal.is_some(), "{label} must populate self.modal");
            assert!(app.dialog_open(), "{label} must report dialog_open()");
            let esc = app.escape().expect("Escape dismisses active modal");
            app.update(esc, &ctx);
            assert!(app.modal.is_none(), "{label} must close on Escape");
            assert!(!app.dialog_open());
        }

        // Priority stack: Modal beats Artwork, and both beat light-dismiss popups (menu, filters).
        app.filters.open = true;
        app.update(
            MenuMessage::Open("custom:1".into(), (20.0, 20.0)).into(),
            &ctx,
        );
        app.update(
            artwork::ArtworkMessage::Open("custom:1".into(), gm_core::steamgriddb::Kind::Cover)
                .into(),
            &ctx,
        );
        app.update(Message::ShowDxvkInfo, &ctx);

        assert!(matches!(app.modal, Some(Modal::Mod(_))));
        let esc = app.escape().expect("Escape closes Modal first");
        app.update(esc, &ctx);
        assert!(app.modal.is_none());

        assert!(app.artwork.is_open());
        let esc = app.escape().expect("Escape closes Artwork next");
        app.update(esc, &ctx);
        assert!(!app.artwork.is_open());

        assert!(!app.dialog_open());
        assert!(app.menu.open.is_some());
        let esc = app.escape().expect("Escape closes context menu");
        app.update(esc, &ctx);
        assert!(app.menu.open.is_none());
        assert!(app.filters.open);
        let esc = app.escape().expect("Escape closes filters flyout");
        app.update(esc, &ctx);
        assert!(!app.filters.open);
        assert!(app.escape().is_none());
    }

    #[test]
    fn library_near_viewport_is_preserved_across_page_switches_and_pruned_on_rescan() {
        let ctx = Ctx::headless();
        let mut app = GameManager::for_test();
        let g1 = test_game("steam:1", "One", Store::Steam);
        let g2 = test_game("steam:2", "Two", Store::Steam);
        app.update(Message::Scanned(vec![g1.clone(), g2], Vec::new()), &ctx);
        assert_eq!(app.page, Page::Library);

        // Library reports visible rows and tiles.
        let lib_keys: HashSet<String> = [
            "tiles:steam:1",
            "tile:steam:1",
            "tile:steam:2",
            "game:steam:1",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        app.update(Message::NearScreen(lib_keys), &ctx);
        assert!(app.library_near_rows.contains("tiles:steam:1"));
        assert!(app.library_near_games.contains("steam:1"));
        assert!(app.library_near_games.contains("steam:2"));

        // Switching to Page::Game causes NearScreen to report only sidebar keys; Library cache stays.
        app.update(Message::Page(Page::Game), &ctx);
        let game_keys: HashSet<String> = ["game:steam:1"].into_iter().map(str::to_owned).collect();
        app.update(Message::NearScreen(game_keys), &ctx);
        assert!(app.library_near_rows.contains("tiles:steam:1"));
        assert!(app.library_near_games.contains("steam:2"));

        // Rescanning after steam:2 is uninstalled prunes steam:2 from the cached viewport set.
        app.update(Message::Scanned(vec![g1], Vec::new()), &ctx);
        assert!(app.library_near_games.contains("steam:1"));
        assert!(!app.library_near_games.contains("steam:2"));

        // Changing search or filter clears cached Library viewport keys so the new top builds.
        app.update(Message::Search("one".into()), &ctx);
        assert!(app.library_near_rows.is_empty());
        assert!(app.library_near_games.is_empty());
    }

    #[test]
    fn message_size_stays_compact() {
        let bytes = std::mem::size_of::<Message>();
        assert!(
            bytes <= 320,
            "Message grew unexpectedly to {bytes} bytes (check large unboxed variants)"
        );
    }

    #[test]
    fn nvidia_profile_replies_are_guarded_by_generation_and_active_tab() {
        let ctx = Ctx::headless();
        let mut app = GameManager::for_test();
        let hl2 = test_game("steam:220", "Half-Life 2", Store::Steam);
        app.update(Message::Scanned(vec![hl2], Vec::new()), &ctx);
        app.update(Message::Select(Some("steam:220".into())), &ctx);

        // Open DXVK & LAA once (gen 1), leave the tab, then reopen (gen 2).
        app.update(Message::Tab(GameTab::Mods), &ctx);
        let gen1 = app.nvidia_profile_gen;
        app.update(Message::Tab(GameTab::Overview), &ctx);
        app.update(Message::Tab(GameTab::Mods), &ctx);
        let gen2 = app.nvidia_profile_gen;
        assert!(gen2 > gen1);

        // Stale gen 1 reply is dropped quietly.
        let _ = ctx.take_quiet();
        app.update(
            Message::NvidiaLoaded(gen1, "steam:220".into(), Err("stale".into())),
            &ctx,
        );
        assert!(app.nvidia_profile.is_none());
        assert!(ctx.take_quiet());

        // Matching gen 2 reply is accepted.
        app.update(
            Message::NvidiaLoaded(gen2, "steam:220".into(), Ok(None)),
            &ctx,
        );
        assert!(matches!(app.nvidia_profile, Some(Ok(None))));

        // Leaving DXVK & LAA drops late replies even for the latest generation.
        app.nvidia_profile = None;
        app.update(Message::Tab(GameTab::Overview), &ctx);
        let _ = ctx.take_quiet();
        app.update(
            Message::NvidiaLoaded(gen2, "steam:220".into(), Ok(None)),
            &ctx,
        );
        assert!(app.nvidia_profile.is_none());
        assert!(ctx.take_quiet());
    }

    #[test]
    fn async_modals_never_clobber_active_modal_and_close_when_game_vanishes() {
        let ctx = Ctx::headless();
        let mut app = GameManager::for_test();
        let g1 = test_game("custom:1", "Demo", Store::Custom);
        app.update(Message::Scanned(vec![g1], Vec::new()), &ctx);

        // Open Rename modal, then late UninstallRoute and DraftReady arrive -> must NOT overwrite!
        app.update(
            MenuMessage::Open("custom:1".into(), (10.0, 10.0)).into(),
            &ctx,
        );
        app.update(
            MenuMessage::Pick(game_menu::MenuAction::Rename).into(),
            &ctx,
        );
        assert!(matches!(app.modal, Some(Modal::Rename(_))));

        app.update(
            MenuMessage::UninstallRoute(
                "custom:1".into(),
                Some(gm_core::uninstall::Route::Steam("220".into())),
            )
            .into(),
            &ctx,
        );
        assert!(matches!(app.modal, Some(Modal::Rename(_))));

        app.update(
            Message::DraftReady(Ok(NewGame {
                name: "Late".into(),
                program: PathBuf::from(r"C:\Games\Late\late.exe"),
                args: String::new(),
                icon: None,
            })),
            &ctx,
        );
        assert!(matches!(app.modal, Some(Modal::Rename(_))));

        // Artwork dialog opened for custom:1 also closes when custom:1 disappears on rescan.
        app.update(
            artwork::ArtworkMessage::Open("custom:1".into(), gm_core::steamgriddb::Kind::Cover)
                .into(),
            &ctx,
        );
        assert!(app.artwork.is_open());
        app.update(Message::Scanned(Vec::new(), Vec::new()), &ctx);
        assert!(app.modal.is_none());
        assert!(!app.artwork.is_open());
    }

    #[test]
    fn mod_job_done_clears_only_the_finished_games_matching_drafts() {
        let ctx = Ctx::headless();
        let mut app = GameManager::for_test();
        let g1 = test_game("steam:220", "Half-Life 2", Store::Steam);
        let g2 = test_game("epic:aw2", "Alan Wake II", Store::Epic);
        app.update(Message::Scanned(vec![g1.clone(), g2], Vec::new()), &ctx);
        app.selected = Some("steam:220".into());
        app.page = Page::Game;
        app.tab = GameTab::Mods;

        let mut dirty_draft =
            mods_view::DxvkDraft::for_game("steam:220", &dxvk::DxvkState::default());
        dirty_draft.settings.config.hdr = true;
        app.dxvk_draft = Some(dirty_draft);
        app.nvidia_profile = Some(Ok(None));
        app.reshade_variant = Some(("steam:220".into(), ReshadeVariant::NoAddons));

        // Unrelated LAA job on the same game preserves unsaved DXVK edits, NVIDIA profile, and
        // ReShade variant.
        app.mod_job = Some(("steam:220".into(), ModKind::Laa));
        app.update(Message::ModJobDone(Ok(ModsFile::default())), &ctx);
        assert!(
            app.dxvk_draft
                .as_ref()
                .is_some_and(|d| d.settings.config.hdr)
        );
        assert!(app.nvidia_profile.is_some());
        assert!(app.reshade_variant.is_some());

        // DXVK job on a different game preserves steam:220's unsaved drafts.
        app.mod_job = Some(("epic:aw2".into(), ModKind::Dxvk));
        app.update(Message::ModJobDone(Ok(ModsFile::default())), &ctx);
        assert!(
            app.dxvk_draft
                .as_ref()
                .is_some_and(|d| d.settings.config.hdr)
        );
        assert!(app.nvidia_profile.is_some());
        assert!(app.reshade_variant.is_some());

        // ReShade job on steam:220 clears only reshade_variant, preserving unsaved DXVK edits.
        app.mod_job = Some(("steam:220".into(), ModKind::Reshade));
        app.update(Message::ModJobDone(Ok(ModsFile::default())), &ctx);
        assert!(
            app.dxvk_draft
                .as_ref()
                .is_some_and(|d| d.settings.config.hdr)
        );
        assert!(app.nvidia_profile.is_some());
        assert!(app.reshade_variant.is_none());

        // Overrides job finishing while already on DXVK & LAA preserves the existing DXVK draft
        // and immediately re-requests the NVIDIA profile read instead of leaving it stuck at None.
        let gen_before = app.nvidia_profile_gen;
        app.mod_job = Some(("steam:220".into(), ModKind::Overrides));
        app.update(Message::ModJobDone(Ok(ModsFile::default())), &ctx);
        assert!(
            app.dxvk_draft
                .as_ref()
                .is_some_and(|d| d.settings.config.hdr)
        );
        assert!(app.nvidia_profile.is_none());
        assert!(app.nvidia_profile_gen > gen_before);

        // DXVK job on steam:220 resets dxvk_draft (freshly reloaded clean on the active Mods tab)
        // and clears nvidia_profile so it reloads cleanly.
        app.mod_job = Some(("steam:220".into(), ModKind::Dxvk));
        app.update(Message::ModJobDone(Ok(ModsFile::default())), &ctx);
        assert!(
            app.dxvk_draft
                .as_ref()
                .is_none_or(|d| !d.settings.config.hdr)
        );
        assert!(app.nvidia_profile.is_none());
    }

    #[test]
    fn dxvk_nvidia_drift_sets_attention_badge_and_refreshes_on_window_activation() {
        use gm_core::mods::GameMods;
        use gm_core::nvidia::{
            NvidiaChoice, NvidiaOriginal, PRESENT_FLAGS, PRESENT_METHOD, SettingState,
        };
        use ui::widgets::TabBadge;

        let ctx = Ctx::headless();
        let mut app = GameManager::for_test();
        let trl = test_game("steam:7000", "Tomb Raider: Legend", Store::Steam);
        let hdr_choice = NvidiaChoice {
            present_method: Some(mods_view::NVIDIA_HDR_METHOD),
            present_flags: Some(mods_view::NVIDIA_HDR_FLAGS),
        };
        let mut trl_mods = GameMods::default();
        trl_mods.dxvk = Some(dxvk::DxvkState {
            variant: dxvk::DxvkVariant::HdrMod,
            nvidia: hdr_choice,
            nvidia_original: Some(NvidiaOriginal {
                profile: "Tomb Raider: Legend".into(),
                created_profile: false,
                method: None,
                flags: None,
            }),
            ..dxvk::DxvkState::default()
        });
        app.mods.games.insert("steam:7000".into(), trl_mods);
        app.update(Message::Scanned(vec![trl.clone()], Vec::new()), &ctx);
        app.update(Message::Select(Some("steam:7000".into())), &ctx);
        app.update(Message::Tab(GameTab::Mods), &ctx);
        let gen1 = app.nvidia_profile_gen;

        // While the live driver matches what mods.json saved, there is no drift.
        let active = ProfileState {
            profile: Some("Tomb Raider: Legend".into()),
            method: SettingState {
                value: Some(mods_view::NVIDIA_HDR_METHOD),
                user_value: Some(mods_view::NVIDIA_HDR_METHOD),
            },
            flags: SettingState {
                value: Some(mods_view::NVIDIA_HDR_FLAGS),
                user_value: Some(mods_view::NVIDIA_HDR_FLAGS),
            },
        };
        app.update(
            Message::NvidiaLoaded(gen1, "steam:7000".into(), Ok(Some(active.clone()))),
            &ctx,
        );
        assert!(app.dxvk_nvidia_changed_elsewhere(&trl).is_empty());
        assert_eq!(app.mods_tab_badge(&trl), TabBadge::None);

        // Returning to Game Manager refreshes the live profile quietly without clearing the draft
        // or flashing the current profile back to None.
        let _ = ctx.take_quiet();
        app.update(Message::WindowActivated, &ctx);
        assert!(ctx.take_quiet());
        let gen2 = app.nvidia_profile_gen;
        assert!(gen2 > gen1);
        assert!(app.nvidia_profile.is_some());

        // An unchanged reply stays quiet.
        let _ = ctx.take_quiet();
        app.update(
            Message::NvidiaLoaded(gen2, "steam:7000".into(), Ok(Some(active))),
            &ctx,
        );
        assert!(ctx.take_quiet());

        // Driver update or external tool wipes the profile back to NVIDIA Auto + global flags.
        app.update(Message::WindowActivated, &ctx);
        let gen3 = app.nvidia_profile_gen;
        let wiped = ProfileState {
            profile: Some("Tomb Raider: Legend".into()),
            method: SettingState {
                value: Some(2),
                user_value: None,
            },
            flags: SettingState::default(),
        };
        let _ = ctx.take_quiet();
        app.update(
            Message::NvidiaLoaded(gen3, "steam:7000".into(), Ok(Some(wiped))),
            &ctx,
        );
        assert!(!ctx.take_quiet());
        assert_eq!(
            app.dxvk_nvidia_changed_elsewhere(&trl),
            [(PRESENT_METHOD, None), (PRESENT_FLAGS, None)]
        );
        assert_eq!(app.mods_tab_badge(&trl), TabBadge::Attention);
    }
}
