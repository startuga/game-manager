# app (the window)

A native Win32 window drawn with Direct2D and DirectWrite: windows-rs's `windows-window` (the HWND
and message loop), `windows-canvas` (Direct2D, `system` host) and `windows-text` (DirectWrite). No
WinUI, no XAML, no Windows App Runtime, and no GDI: the window has no child windows, and
nothing but Direct2D draws it (`app/tests/no_gdi.rs`'s `the_window_calls_no_gdi` fails on any
file in `app/src` referencing `Gdi` or `gdi32`, and on `Win32_Graphics_Gdi` in `app/Cargo.toml`;
leaving the feature out alone doesn't stop a GDI call from building, as the core turns it on in
the same `windows` crate). These crates are 0.101 previews that change often: when unsure of an API, hover it or go
to its definition with the LSP tool, or read the source of the commit in `Cargo.lock`
(`~/.cargo/git/checkouts/windows-rs-*/<short rev>/crates/libs/{window,canvas,text,threading}`,
samples in `crates/samples/`) instead of guessing.

## Structure
- `main.rs` – `Message`, the `GameManager` state, `update` (`handle`, then the `request_*`
  lookups), `go_to` (the pages), the elevated modes (`--file-ops`, `--reshade-ops`,
  `--nvidia-ops`, `--gpu-scheduling`), and `--play <game id>` from a desktop shortcut (a first
  start opens minimized and plays it once loaded; a second hands it to the first's window through
  `WM_COPYDATA`, `shell::instance`, `App::command`).
- **Views**:
  - `app_view.rs` (title bar, error bar, the sidebar's resize grip, layers: the game menu and
    dialogs; `Modal` owns the mutually exclusive dialogs alongside `my_pc.trial` and `artwork`,
    with shared priority order in `dialog_layer` and `dialog_escape`).
  - `game_menu.rs` (a game's menu from a right-click or the Menu key, which leaves the page as
    it is; `MenuAction`, `MenuMessage`; Pin to quick access, Hide, Artwork…, Create desktop
    shortcut (the notice bar, `widgets::notice_bar`, says where it went), and the Rename and
    Uninstall dialogs).
  - `artwork.rs` (the Artwork dialog, from Artwork… and the band's button: the game's cover,
    banner, logo and icon in tabs, each from a file of the user's, the store's, or SteamGridDB's
    pictures with the user's key; `ArtworkMessage`; Settings ▸ SteamGridDB, the key).
    Previews and every file and network step run in the background; thumbnails are kept by id
    while the dialog is open, and freed, their jobs stopped, when it closes.
  - `sidebar.rs` (search, the Sort and filters button, the pages, the view's sections, game
    rows, Add a game) and `filter_menu.rs` (that button's flyout: Sort, Smart filters, Smart
    Collections; `FilterMessage`; the view saved when it closes).
  - `library_page.rs` (the Library grid: a cover tile per game, by store; the window opens on it;
    header holds a live `Cover size` slider (`50%`–`140%`, persisted in `LibraryView::cover_size`,
    with a fixed `Reset cover size` icon button disabled at `100%` so the track never shifts
    mid-drag))
    and `covers.rs` (the core's covers kept as their files, the stores' originals decoded at full
    size only while their tiles are near the screen, a stand-in until each original arrives;
    a game with none gets its icon made into one, as Steam makes covers from wide pictures;
    `add_cover` and `forget` for the Artwork dialog).
  - `icons.rs` (game icons, from the core's best image of each, at the window's pixel scaling:
    every game's 24 DIP one; the icon's bytes and its 64 DIP one only for the games that want
    them (tiles near the screen, the selected game, the Artwork dialog's), read again from the
    icon cache when they do (`want_icons`); all read again when the scaling changes; `icon` draws
    one). Measured with 1,900 games: 353 MB of icons before, 22 MB with this.
  - `game_page.rs` (header, launch bar, tabs, Overview; picks the page, each with its own
    scroll position). The header is a band of the game's art from edge to edge on every game
    (`page_art.rs`: the selected game's wide background and logo, the user's own or the
    stores', decoded in the background; else its cover, else its icon, blurred; the store's
    colour until one is ready), with an Artwork button that opens the Artwork dialog on its
    Banner tab. The launch bar's PCGamingWiki link is made on the UI thread; its Nexus Mods
    one in the background (`OpenNexusMods`, then `NexusModsFound` opens it), as finding it reads
    the game's folder and may download Nexus's list. Saves and Config open the folders
    PCGamingWiki names (`gm_core::game_data`, `request_game_folders`, `GameFoldersLoaded`), looked
    up only while the game page shows (and again when the game is re-selected or a scan ends);
    when the folder isn't there they are disabled and their tooltip says why. The game menu has
    all four too (looking up a folder on demand when picked from Library).
  - `settings_page.rs` (Settings: Appearance — Theme including OLED Black, Background including
    Acrylic, Surface tint, Accent colour with Windows or pure Direct2D custom picker
    `ui/color_picker.rs` (2D SV pad, Hue bar, 12 swatches, `#RRGGBB`, live contrast preview),
    Play button colour, Windows 11 window corners & frame border colour, native DPI Interface
    scale (Compact 90% / Standard 100% / Comfortable 112%), Animated covers, and Reset to defaults;
    saved in `game-settings.json`, read before the window opens, following Windows' changes; plus
    SteamGridDB, the user's API key in Credential Manager, `artwork::steamgriddb_card`).
  - `mods_view.rs` (the ReShade and DXVK & LAA tabs with inline status, build pills, `dxvk.conf`
    form, NVIDIA HDR live drift detection & re-apply, 1-click DXVK + ReShade Vulkan migration, LAA
    card, and Info/Confirm mod dialogs),
    `reshade_panel.rs` (the ReShade tab's Shaders and Add-ons sub-views with unified `[ This game |
    Shared defaults ]` scope switch and `[ All | Selected | Cached ]` shader filters),
    `upscalers_view.rs` (the Upscalers tab's `This game` sub-view with batch Update/Restore all and
    2-row DLL cards, plus `UpscalerState`), `upscaler_versions.rs` (its `Downloaded versions`
    sub-view with vendor filter pills and per-game usage tooltips), `dlss_override_view.rs` (the
    NVIDIA overrides tab), `my_pc.rs` and `my_pc_page.rs` (My PC: its state and messages, and its
    view).
  - `installs.rs` (each game's size on disk, measured after every scan when a day old; the
    stores' watcher on a thread of its own, `Ctx::spawn_thread`, whose changes start a scan after
    10 s of quiet, at most once a minute; such a scan listing the same games changes nothing).
  - `play.rs` (play tracking: the history read at start, a watcher every 5 s while the window is
    open, sessions saved as they go; Play reads Running, Details shows Last played and Play time,
    and the lists have the Recently played sort and collection, through `library::Facts::played`;
    display settings while playing: applied before Play starts the game (`apply_display_first`,
    then `start_game`), put back when its session ends or immediately via
    `rollback_display_restore` if launching fails), `save_backups.rs` (each game's save
    backups: listed while its Overview shows, Back up now, Restore after `AskFirst`, a backup
    after each counted session) and `play_cards.rs` (Overview's While playing and Save backups
    cards).
- **Pages, tabs and views**: `Page` (Library, Game, My PC, Settings) is the sidebar's choice; `GameTab` the
  game page's (NVIDIA overrides only with an NVIDIA driver, read at start; each mod tab carries an
  optional `widgets::TabBadge` dot/count for active state or amber attention); `ReshadeView`
  (Shaders, Add-ons) sits below the pinned ReShade Status & Build card as `widgets::segmented`
  pills, and `UpscalerView` (`This game`, `Downloaded versions`) does the same on Upscalers.
  - Change pages through `go_to` and games through `select`. Leaving the game page, the ReShade
    tab, its sub-view or the game runs `leave_reshade_view`, dropping unsaved drafts on both
    Shaders and Add-ons cleanly (never silently deploying on leave). Leaving `DXVK & LAA` drops its
    unsaved `dxvk_draft` the same way.
  - `open_reshade_view` (from `update`) opens the active ReShade sub-view's panel when it shows
    without one, after a Deploy has finished; a list that fails to load keeps the panel open with
    an `error_card` and a Retry button so it does not loop.
  - Escape closes the topmost modal dialog (`dialog_escape`), then the game menu popup, then the
    Sort and filters flyout, then leaves My PC or Settings.
- **UI-free logic**, unit-tested: `edit.rs` (the Game settings draft), `library.rs` (search,
  pre-lowercased `search_index`, the view's filters, collections and sort, the lists' sections,
  selection, virtualized row selection), `async_cache.rs` (generation-guarded `AsyncMap` and
  `AsyncSlot` caches shared across probes). Put logic there, not in views: the sidebar and the
  Library page both list `library::sections`.
- `ui/` – the toolkit:
  - `el.rs` (the element tree views return, including `Kind::Pad`; builders), `layout.rs` (a small
    flexbox including `wrap_row` / `Axis::Wrap`, tested),
    `input.rs` (hit-testing, hover, focus, keys, scroll, drop-downs, 2D pads; `UiState`; tested),
    `render.rs` (drawing; text and bitmap caches), `uia.rs` (UI Automation, lazy until a client
    connects), `theme.rs` (design
    tokens), `widgets.rs` (controls), `color_picker.rs` (pure Direct2D 2D SV square, Hue bar,
    preset swatches, hex input & contrast preview), `image.rs` (icons at the pixels they take and
    covers at full size, decoded in pure Rust through `gm_core::picture`; the PNG capture),
    `animation.rs` (animated WebP pictures playing: a shared bounded 2–4 thread worker pool, one
    frame decoded ahead), `text_edit.rs` (a text box's editing: caret, selection, words, undo;
    tested).
- `shell/` – the window: `mod.rs` (`App`, `run`, messages → toolkit), `window.rs` (title bar,
  frame, DPI), `text_input.rs` (text boxes' keys, characters, clicks, clipboard, caret blink,
  menu and IME), `ctx.rs` (background work, effects), `dialogs.rs` (Open dialog, start error),
  `efficiency.rs`, `instance.rs` (one window per copy of the app: a second start of the same
  `app.exe` brings the first's window forward and ends; the agent's `target\agent` build is
  another copy, so it runs beside the user's).

## Toolkit rules
- **Elm style**: every `Message` rebuilds the view and lays it out; hover and the like only
  redraw. State a view can't know (hover, scroll offsets, focus, the open drop-down) is in
  `UiState`, keyed by element id: give an element a `key` when that state must follow it across
  frames (game rows, scroll views, text boxes, drop-downs).
- **Themes**: `theme.rs` has dark, pure-black OLED and light `Palette`s (`DARK`, `OLED`, `LIGHT`);
  the one in use (with Windows' or custom RGB accent, optional subtle surface tint, and Play button
  colour with WCAG `text_on_play` contrast) is set by `settings_page::resolve`, and views read each
  colour as they are built (`theme::text()`, `theme::accent()`), so a change shows at the next
  frame. A part that must stay dark in either theme (the game page's art band) takes `theme::DARK`'s
  colours directly.
- **Mica**: the renderer's swap chain is a composition one, shown through DirectComposition, and
  the window has no GDI surface (`WS_EX_NOREDIRECTIONBITMAP`): where a frame is clear, Windows'
  backdrop shows (`shell::window::set_look`). With Mica the frame clears to nothing and the page
  has no fill of its own; layers, cards and controls are translucent over it. Text is then
  antialiased in grayscale. Don't extend the frame into the client area: Windows then drew its own
  caption buttons beside the view's.
- **Design system**: every view looks alike because it builds from the same parts.
  - **Tokens** (`theme.rs`): colours from the palette (`theme::text()`, or `theme::DARK`'s over
    art), the spacing scale `theme::space` (XXS 2, XS 4, S 8, M 12, L 16, XL 24), the type ramp
    (caption 11, small 12, body 13, subtitle 15, headline 18, title 22, hero 32), radii
    (`RADIUS_CONTROL`, `RADIUS_CARD`, `RADIUS_CHIP`, …), and colours over pictures and Windows'
    red (`OVER_PICTURE_*`, `DANGER`). A view spells none of its own: `theme::tests` fails on a
    literal gap, padding, text size, radius or colour in `app/src/*.rs` (0 is allowed; a
    measure that isn't spacing, like an indent, gets a named constant).
  - **Components** (`widgets.rs`, whose `//!` doc has them all): `page_header` (caption, title,
    line, actions) on Library, My PC and Settings; `section_label` (+ `count_badge`) for every
    section and group; cards with `card_header`, or `card_header_with` (a status line and
    actions at the right, Info last); `hint` for every secondary line; `working` for every
    lookup still running; `error_card` for what couldn't be read.
    - **A choice** (switch, drop-down, pills) is a `setting_row`: title and hint at the left,
      the control at the right; drop-downs `SETTING_CONTROL_WIDTH` wide, switches `switch`
      (On/Off). A description is a hint, never only a tooltip. **A text value** is a `field`
      (label, box, hint, stacked).
    - **"Open"** is a `link_button` (a web page, Windows Settings) or a `folder_button`; a
      `link` is only text inside a sentence.
    - **A form ends in a button row**: right-aligned, primary first, at least
      `BUTTON_MIN_WIDTH` wide, never stretched; Reset to … has `glyph::RESET`. A busy button
      becomes `working_button`, as wide (`busy_width`).
    - Folding headers are `fold_header`, searches `search_box`, chips sentence case; a page's
      blocks are `space::L` apart.
    - `theme::tests::views_use_the_shared_controls` fails on a hover or pressed fill, a card's
      fill or an inline `link` made in a view, except the few it lists with why (menus, list
      rows, caption buttons, the icon tile, a mod's version).
  - **Behaviour**: the selected item is the accent's wash (with a bar in lists); Info sits at
    the right of its card; a removal that loses what a click can't bring back asks first in a
    `removal_dialog` with a red `danger_button` (`mods_view::Confirm`, `Message::AskFirst`),
    while putting a game's own file back (the ✕ of LAA and upscalers) doesn't ask.
- **Layout**: `Size::Px`, `Auto` or `Fill(weight)` along a row or column; `halign`/`valign`
  across (both among `layers`). `row` centres its children vertically unless they say otherwise,
  so a column that must fill a row's height needs `fill_height()`. A `scroll` clips its content.
- **Text boxes** are drawn (`widgets::text_box`, `Kind::Edit`), like every other control.
  - **The app owns the text**: a box's editing state (`text_edit::TextEdit` in `UiState::edits`:
    caret, selection, undo) sends each change through `on_change`, and `sync_edits` takes the
    view's text after every layout. A text the box didn't send (Escape emptied it, Reset) puts
    the caret at the end and starts its history over.
  - **Input** is the shell's (`text_input.rs`'s `//!` doc lists the keys): `WM_CHAR` types, the
    point of a click becomes an offset through the text's own DirectWrite layout, the clipboard is
    `gm_core::clipboard`'s text, and the IME composes inline (IMM32).
  - **Drawing** (`render.rs`): the text scrolled so the caret shows, the selection, the blinking
    caret, an IME composition underlined, an accent line under the focused box; disabled boxes
    are dimmed like any control.
  - **Keys**: Enter sends a box's `on_enter`; Escape empties a box made with `.clear_on_escape()`,
    else goes on to the window; Tab moves on and selects the next box's text.
  - **Ctrl+F** focuses the box `App::search_box` names (the sidebar's `SEARCH_KEY`), its text
    selected; a dialog whose first control is a text box opens with it focused and selected.
  - **The text box menu** (right-click, or the Menu key at the caret): Cut, Copy, Paste and
    Select all, a toolkit popup (`input::EditMenu`) like the drop-down's list.
- **Search** (`widgets::search_box`, `library::search_index` / `shown_indexed`, tested): the
  matching rules are in `library.rs`'s `//!` doc.
- **Tooltips** (`.tooltip`) show after `TOOLTIP_DELAY_MS` on controls, disabled ones too (the
  tooltip can say why), never through a dialog or menu (`Frame::tooltip_at`).
- **Layers** (menus, dialogs): a `modal` element stops hit-testing and scopes Tab to its layer;
  Enter, Space and the Menu key don't reach a focused element under it. Escape goes to
  `App::escape`. A dialog's body scrolls (`app_view::dialog`), so a tall one fits the window. A
  dialog whose first control is a text box gives it the keyboard as it opens (Rename, Add a
  game).
- **Arrows and the gamepad**: ↑↓ step a list's rows (`Role::ListItem`, picking each, as
  Windows' lists do) and a menu's items; elsewhere, past a list's end and always for ←→ they move
  focus to the nearest focusable that way without picking it (`input::spatial_next`: ←→ keep to
  elements level with the focus). The Library's tiles are `Role::GridItem` for this (a list item
  for UI Automation). With nothing focused the first arrow goes to the view's `El::first_focus`
  (the game page's Play), else a tile, a row, anything on screen. A gamepad
  (`shell::gamepad`, XInput, polled from a timer only while the window is in front) sends the
  same keys (A Enter, B Escape, Y Menu) and `App::gamepad` for LB/RB (tabs), Start (Play) and
  View (Library).
- **Menus**: a `modal` backdrop with an `on_click` is light-dismiss: a left-click closes the
  menu, and a right-click sends the `on_context` of what is under it (a new menu replaces the
  open one, as Windows' menus do), else closes it. The panel is `opaque`, so clicks on its header
  and lines leave it open. Items are `Role::MenuItem` (UI Automation MenuItems with Invoke); ↑↓
  go round the top layer's items. `Key::Menu` (the Menu key and Shift+F10, a keyboard
  `WM_CONTEXTMENU`) sends the focused element's `on_context` at its lower-left; the menu's first
  item then takes focus, and focus goes back once it closes (`UiState::follow_menu`).
- **Flyouts beside a button** (`filter_menu.rs`): the layer sits in a `layers` over just the part
  of the window the button is in (the sidebar and the page), so the panel is placed by padding
  worked out from the sidebar's width (`flyout_origin`), whatever is above it. That `layers` is always there, with or without the flyout, so
  the elements under it keep their ids. Its lines are check boxes and list items (Toggle and
  SelectionItem in UI Automation); Tab moves through them.
- **Pictures**: `el::image` draws a decoded picture, uploaded once per `key` as a Direct2D
  bitmap and kept while frames draw it: one the latest frame didn't draw is dropped
  (`render::retain_drawn`), so a page left behind frees its pictures' GPU memory. Two seconds
  later (`TRIM_TIMER`) `Renderer::trim` has Direct2D release the textures it cached for drawing
  them (layers, pre-downscaled pictures), flushes Direct3D, and trims the driver's buffers
  (`IDXGIDevice3::Trim`): without it the GPU memory stayed held on an idle window.
  - **Fitted** (the default): icons are made at the exact pixel size they take for `Ctx::scale`
    (`image::decode_icons`), and a picture whose pixels match its place on screen is drawn on
    whole pixels, so nothing resamples it again; `App::scale_changed` makes them again. An icon
    image of exactly that size shows untouched.
  - **`.cover()`**: a cover is the store's original at full size (`image::decode_cover`). It
    fills its box, cut around its centre, and Direct2D scales it as it draws, with its
    high-quality cubic filter, inside a layer that rounds its corners (`.radius`). A new display
    scaling needs nothing made again.
  - **Only near the screen**: a keyed element made with `.watch()` (a Library tile) is reported
    to `App::near_screen` while it is on the screen or within one window height of it
    (`input::near_keys`); the shell lays out the app's answer before the frame is drawn.
    `covers.rs` keeps only each cover's file and decodes the covers of those tiles, dropping the
    others' pixels: off the Library none are held.
  - **Long lists** (over `library::VIRTUAL_FROM`, 200 games shown): the sidebar (`rows_to_build`)
    and the Library (`grid_rows_to_build`, retaining viewport keys across column resizes and page
    switches, cleared on search/filter changes) build only the rows near the screen
    (`GameManager::near_rows`), the others placeholders of a row's exact height with the row's key,
    watched too, so one is built as it comes near and the scroll position never moves. UI
    Automation and Tab reach only the built rows there.
  - **Small elements**: an `El` holds its click message (`on_click`) and a text box's Enter
    message behind a `Box`, keeping elements compact (`el::tests::elements_stay_small`); only the
    largest wrappers (`Artwork`, `MyPc`, `Upscalers`, `CustomGameAdded`) are boxed inside `Message`.
  - A tile's `hover_overlay` tints over its children (a picture hides a hover fill).
  - **Animated** (`El::animate`, `ui::animation`): an animated WebP (the user's own cover or page
    art) shows its first frame, and plays as Settings ▸ Appearance ▸ Animated covers says:
    `Play::Limited` (Automatic: the first `animation::automatic_limit` drawn, and the one under
    the pointer), `Play::Always`, `Play::OnHover`, or not at all (Never; the page's band plays
    unless it is Never). Only while the window is in front and Windows shows animations.
    Frames are read from the file (no bytes held) and decoded one ahead on a shared bounded 2–4
    thread worker pool (`Pool`), never all at once, and go into the same bitmap (`CopyFromMemory`)
    without rebuilding the view. The shell draws again when the next is due (`Drawn::next_frame`,
    said on a shared 60 Hz clock; a timer, then `DwmFlush` with timer fallback on error). A capture
    shows the still pictures.
    Measured with an optimized build: a 600 × 900, 32 MB animation took about 12% of one core.
- **Dragging**: `on_drag` sends the pointer's movement while the button is held (the sidebar's
  `resize_grip`, which also shows the resize cursor).
- **Sliders** (`el::slider`): a press or drag moves the thumb in `UiState::sliding` (drawn only,
  or firing `.on_input(...)` live while dragging when a view opts in, such as the Library's cover
  size slider); the app gets the committed value through `on_change` on release, or at once from
  the arrows, Page Up/Down, Home and End, and from UI Automation's RangeValue.
- **Rows measure filling children at their share**: wrapped text beside a fixed label is as tall
  as the lines it needs in the width left to it (`layout::row_sizes`).
- **Motion**: hover fills fade over `input::HOVER_FADE`; spinners turn. A frame that moves reports
  `Drawn::animating` and the loop draws again; an animated picture reports when its next frame is
  due (`Drawn::next_frame`); otherwise nothing draws at idle.
- **Background work** goes through `Ctx::spawn_background` (the thread pool; the message comes
  back through `WM_WAKE`), `Ctx::spawn_stream` for work that sends several messages as it goes
  (covers), `Ctx::spawn_shell` for Windows Shell actions (`launch`, `open_folder`, `uninstall::run`)
  on a short-lived dedicated STA thread so UAC prompts never block or re-enter `WndProc`, or
  `Ctx::spawn_thread` for work that lasts as long as the window (the stores' watcher). A message
  for later goes through `Ctx::after` (a one-shot window timer, so no pool thread sleeps:
  "Starting…", My PC's countdown). Modal dialogs (the Open dialog), window commands, deferred
  `WM_DPICHANGED` bounds (`SetBounds`), frame checks (`EnsureFrame`), and timers are `Effect`s, run
  by the loop with no state borrowed. A message that changes nothing shown calls `Ctx::quiet`, and
  the shell doesn't build the view again (play tracking's 5-second ticks).
- **Re-entrancy**: the shell's state is borrowed with `try_borrow_mut`; a message sent while it
  is busy gets default handling. Never send our own window a message from inside `update` and
  expect it handled. Because `windows-window` diverts re-entrant messages directly to
  `DefWindowProcW` while dispatching, `window::install_frame_hook` wraps `GWLP_WNDPROC` outside
  `windows-window` so `WM_NCCALCSIZE` (both `wparam == 0` and `wparam != 0`), `WM_GETMINMAXINFO`
  and `WM_ERASEBKGND` are always answered; `window::ensure_custom_frame` also checks `rcClient.top`
  on activation, display changes and DWM composition changes.
- **Bindings**: the `windows` crate at this commit uses namespace features (`Win32_*`) and strongly
  typed Win32 wrappers: `HWND` and other handles are typed wrappers (`is_invalid`),
  `WPARAM`/`LPARAM` are newtypes, `WM_*` constants are `u32` (the shell matches messages as `u32`),
  fallible methods return `Result<T>`, and `VARIANT` implements `From<...>` and `Drop`.
- **Title bar**: drawn by the view; elements keyed `shell::CAPTION_*` tell `WM_NCHITTEST` where to
  drag and where minimize, maximize (Snap Layouts) and close are.

## Checking it from an agent session
The `check-app` skill (`.claude/skills/check-app/`) runs and drives the window: UI Automation
(every control by name, with its patterns), posted typing, keys, right-clicks and drags, the
window's own drawing (`GAME_MANAGER_CAPTURE`, `WM_APP + 9`) and its real pixels. Its `SKILL.md`
lists what can't be checked here and the rules (My PC's registry, the clipboard, Uninstall…).

## Game settings and Mods
- **Game settings** (`game_page::game_settings`, `edit.rs`):
  - The draft starts from the game's current values. `EditDraft::for_game` drops it once another
    game is selected or a scan changed the game.
  - Save stores only changed fields (blank = as detected) with `config::save_edits`; Reset calls
    `config::clear_edits`. Each is followed by a Rescan, so `config::apply` produces name, Play,
    program and bitness in one place.
  - In the Bitness and Graphics API drop-downs, item 0 is "As detected: …".
- **Mods**:
  - One job runs at a time: every job starts through `begin_mod_job`, which refuses while one
    runs (the views disable the buttons too). Deploys asked for meanwhile coalesce into one
    pending deploy (`queued_deploy`, latest settings and target) that runs when the job ends.
    `mods.json` is replaced by what each job returns.
    After a failed job it is read again, since a job may have saved part of its work.
  - **Inline DXVK configuration & NVIDIA HDR section** (`dxvk_draft`, `sync_dxvk_tab`): opening
    `DXVK & LAA` initializes the per-game inline `DxvkDraft` and reads the game's driver profile in
    the background (`NvidiaLoaded`, guarded by `nvidia_profile_gen` and the active `GameTab::Mods`
    tab; hidden when there is no NVIDIA driver). The collapsible NVIDIA section auto-expands when
    HDR or HDR-mod is active and offers a 1-click `Apply HDR preset` plus manual Present Method /
    flags dropdowns ("Original: …") and Reset to original. `Save config` and `Discard` enable only
    when dirty; `Install` / `Switch to <Build>` runs `dxvk::install_with` in one click.
  - **Update notices**: while the ReShade or DXVK & LAA tab shows, the latest build of the
    selected game's installed line is asked for once (`request_mod_updates`, `mod_latest`; the
    core keeps it a day); the status bar shows a green `Update: <ver>` chip and updates the primary
    action to `Update to <ver>`, while the tab strip shows an amber `TabBadge::Attention` dot. A
    mod job clears `mod_latest`, read again from the core's cache. A swapped upscaler DLL checks
    `upscalers::update_for` for its card chip, batch `Update all`, and tab badge.
  - ReShade's install mode (DLL or Vulkan layer) depends on DXVK in the game's folder, which
    `request_reshade` reads in the background with the layer's list. When ReShade occupies one of
    DXVK's DLLs (`dxvk::reshade_dll`), DXVK's card shows an amber callout with 1-click
    `Install DXVK & move ReShade to Vulkan layer` (`reshade::migrate_to_layer_with_dxvk`, which
    preserves `ReShade.ini`, `ReShadePreset.ini`, shaders and add-ons).
  - Mods use `mod_api`: the API chosen in Game settings, else the only one detected.
  - **LAA**: only for 32-bit games (`game.arch == X86`, the chosen bitness counts). Its status
    comes from `request_laa` (cleared after a scan, a mod job or `ModsLoaded`). `mod_job` carries
    a `ModKind`, so only the working row shows "Working…".
  - **NVIDIA overrides** (`dlss_override_view.rs`): the tab's draft is made for the game it
    shows, and the game's profile read then (`request_overrides`, `OverridesLoaded`); a save makes
    it again from the profile. When the profile no longer holds what Game Manager set
    (`OverrideState::changed_elsewhere`, the NVIDIA app writes the same settings), a warning names
    them and Save sets them again. To change a profile from outside in a check, run
    `app.exe --nvidia-ops` with a plan (`[uri]::EscapeDataString` of its JSON).
