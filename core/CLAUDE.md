# core (crate `gm-core`)

Game discovery, launching, configuration, graphics detection and mods. **No UI code**, so the UI
can be swapped. Each module's `//!` doc says how it works and why; this file maps the modules and
holds the rules and facts that span them.

## Modules
- **Stores**: `steam.rs` (+ `vdf.rs`, Valve KeyValues text and binary), `epic.rs`, `gog.rs`,
  `ea.rs`, `ubisoft.rs` (Ubisoft Connect; its own small protobuf and YAML readers), `xbox.rs`;
  `custom.rs` (games added by hand, `NewGame` from a picked or dropped file), `shortcut.rs`
  (`.lnk` via `ShellLink`: read, and a game's desktop shortcut made, `app.exe --play "<id>"`,
  never over a file already there).
- **Game data**:
  - `lib.rs` (`Game`, `Launch`, `Arch`, `scan_all`, `complete_game`).
  - `config.rs` (shipped `games.json`, the user's `game-settings.json`: edits, hidden games,
    the `pinned` list in pin order, into which older favorites are moved, each game's `display`
    while it plays (`DisplayChoice`), and `library`, how the lists are sorted, filtered and sized
    (`LibraryView`, including `cover_size` `50`–`140`%); `apply`).
  - `snapshot.rs` (last scan, for a fast start).
  - `play/mod.rs` (play tracking: sessions from what runs, `Tracker`, `play-history.json`,
    Steam's history merged by the larger of each, `merged`), `play/processes.rs` (which games
    run: a Toolhelp snapshot matched to the games' programs, `Watchlist`, `running`; the stores'
    own programs, each scanner's `CLIENT_PROGRAMS`, never count) and `play/display.rs` (a game's
    display settings while it plays, `config::DisplayChoice`: applied before Play starts it, put
    back when it ends, kept in the history meanwhile); `local_time.rs` (dates on this PC's clock,
    no date crate).
  - `pe.rs` (architecture and imports from PE headers).
  - `sizes.rs` (each game's install folder measured, links not followed, kept a day in
    `cache\sizes.json`) and `watch.rs` (new installs: the folders and `HKLM` keys the store
    scanners read, each scanner's `watched_folders` or `WATCHED_KEYS`, waited on together with
    change notifications and a manual-reset `Stop` cancellation event; Xbox and custom games
    aren't watched).
  - `unreal.rs` (an Unreal Engine game's root launcher names the program the game runs as, where
    mods go: its resource `RCDATA 201`).
- **Around games**:
  - `launcher.rs` (`launch`, `open_folder`, `validate_launch`; uses `ComGuard::sta` and
    `ShellExecuteExW` with `SEE_MASK_NOASYNC` so callers run it on a dedicated worker thread
    instead of blocking `WndProc`, maps UAC cancellation to `Error::LaunchCancelled`, restricts URI
    schemes to `ALLOWED_URI_SCHEMES`, `shell:` to `shell:AppsFolder\`, and rejects control
    characters).
  - `uninstall.rs` (how a game is uninstalled: `route` reads the registry, `run` hands over
    through `launch`; nothing is deleted here).
  - `icon.rs` (the user's own icon first (`set_own`, `%APPDATA%\Game Manager\icons`), else icons
    as they are in the games' files, at their best: each icon's single best
    image, the largest in true colour (its depth as the icon's directory lists it too), byte for
    byte from `.ico` files and programs' icon resources, as a `.png` or a one-image `.ico` so
    Windows' own decoder shows it too; cached; handed over one at a time (`each`); nothing is
    decoded or scaled here, no icon handles, no GDI) and `data_module.rs` (a program or DLL mapped as data, for its resources:
    icons, EA's Game Definition File).
  - `covers.rs` (cover art: the user's own, the stores' originals downloaded once by id or by
    name into the cache, and meanwhile the smaller copies the stores keep on this PC; every file
    kept byte for byte, never re-encoded; a `Cover` names its file, read with `covers::read` when
    a tile needs it). Each store's facts are
    in its own module (`steam::cached_cover`, `epic::cover_url`, `gog::cached_cover`, …).
  - `page_art.rs` (the game page's wide background and logo, the same way: the user's own first
    (`set_own`, in `%APPDATA%\Game Manager\page-art`), originals by id or by name in their own
    cache, the stores' copies on this PC meanwhile; each store's sources in
    order, Epic's after the Steam store's; `steam::page_art_urls`, `gog::cached_background`, …).
  - `picture.rs` (pictures in pure Rust: JPEG, PNG and WebP through their crates, BMP and icon
    bitmaps read here, sizes from headers, icons fitted with Catmull-Rom, logos trimmed, covers
    blurred, icons made into covers as Steam makes them from wide pictures (`capsule`), animated
    WebP read a frame at a time as it plays (`Frames`), the capture's PNG; no Windows API).
  - `graphics.rs` + `pcgamingwiki.rs` (graphics APIs, wiki links, a game's page found by id or
    by full-text search and kept ten minutes, its `Game data` paths) and `game_data.rs` (a game's
    saves and config folders on this PC: the wiki's paths cached a month, their `{{p|…}}`
    placeholders filled in, the first folder on disk in the store's then Windows' order) and
    `save_backups.rs` (ZIP backups of a game's saves folder in
    `Documents\Game Manager\Save backups\<game>`, the newest 10 kept; after each session if they
    changed, by hand, and Restore, which backs up the saves it replaces first).
  - `nexus_mods.rs` (a game's Nexus Mods page: its domain from `games.json`'s `nexusMods`, else
    by name in Nexus's public list of games, cached a week; else Nexus's games search).
  - `http.rs` (WinHTTP `get`/`get_with` (request headers, an API key, with HTTP redirects disabled
    so auth headers never leak cross-origin)/`download`/`etag`, on one session for the process).
  - `steamgriddb.rs` (SteamGridDB's API v2 with the user's own key: a game by Steam app id or by
    name, its covers, heroes, logos and icons a page at a time, thumbnails cached, a picture
    chosen downloaded; which was chosen, in `steamgriddb.json`) and `credentials.rs` (secrets in
    Windows Credential Manager).
- **Mods**:
  - `mods/mod.rs` (`mods.json`, `FileOp` plans that undo themselves, `apply`; `CopyTree` and
    `DeleteFiles` move a folder of files as one operation; `scratch` folders, removed however a
    step ends: a job's staging, a download being unpacked).
  - `mods/dxvk.rs` (Stable, Development, HDR-mod; `install_with`, `save_settings`).
  - `mods/laa.rs` (Large Address Aware for 32-bit programs: status, enable, restore; the patched
    program is recorded in `mods.json` under `laa`).
  - `mods/reshade.rs` (Stable, Development, No Addons; the DLL, `ReShade.ini`, the
    `reshade-shaders` folder, `install_variant`, `migrate_to_layer_with_dxvk`, `deploy`) and
    `mods/reshade_layer.rs` (ReShade's global Vulkan layer, shared with ReShade's own setup).
  - `mods/shader_packs.rs` (ReShade ▸ Shaders: the shipped `config/reshade-shaders.json`, the pack
    cache, layout and staging) and `mods/reshade_settings.rs` (`reshade.json`: the shared
    selection and add-ons, games' own ones, and profiles).
  - `mods/reshade_addons.rs` (ReShade ▸ Addons: ReShade's `Addons.ini`, the shipped
    `config/reshade-addons.json` and the user's own; the add-on cache).
  - `mods/upscalers.rs` (DLSS, Streamline, FSR 3.1+, XeSS DLLs: the shipped
    `config/upscalers.json`, the vendors' versions, the cache, `scan`, `swap`, `swap_many`,
    `restore`, `restore_many`; swaps are recorded in `mods.json` under `upscalers`; `update_for`, a
    swapped DLL's newer version)
    and `signature.rs` (`WinVerifyTrust`, and the signer's name, which must be the kind's vendor;
    ReShade's files and add-ons are refused only for a broken signature, `reject_broken`).
  - `mods/updates.rs` (update notices: the installed ReShade or DXVK line, `Line`, its latest
    build kept a day in `cache\mod-latest.json` (failures an hour), installs `remember` theirs,
    `newer` by version, HDR-mod's two parts or commit).
  - `seven_zip.rs` (the shipped 7-Zip: names after `--`, `@`-prefixed paths prefixed with `.\`,
    stopped after ten minutes; extractions accept exit code 1 warnings while packing requires exit
    code 0 and supports excluding skipped links).
  - `elevate.rs` (`runas` + `--file-ops` / `--reshade-ops` / `--nvidia-ops` /
    `--gpu-scheduling`; long work in a file checked by its SHA-256; `check_paths`, where work
    as administrator may go).
  - `nvidia.rs` (the game's NVIDIA driver profile through NVAPI: any DWORD settings read,
    planned and saved, with DXVK's Present Method and its flags; the driver's version and its NGX
    DLLs) and `mods/dlss_override.rs` (the DLSS overrides: `config/nvidia-overrides.json`,
    recorded in `mods.json` under `dlssOverride`).
- **My PC** (`pc/`, registry and Win32, no WMI):
  - `pc/mod.rs` (`Snapshot`, each part read on its own).
  - `pc/hardware.rs` (processor, graphics cards, memory, Windows, board, drives).
  - `pc/smbios.rs` (memory modules from the SMBIOS table).
  - `pc/displays.rs` (displays, modes, HDR, colour profiles, DDC/CI brightness, and changing them;
    a new mode is tried unsaved, `try_mode`, and saved only when kept, `keep_mode`; each display's
    `id` is its monitor's device path).
  - `pc/switches.rs` (GPU scheduling, Game Mode, windowed optimizations, Auto HDR).
- **Shared**:
  - `error.rs` (`Error`, `Result`, `ScanError`).
  - `crash.rs` (the crash log: a panic hook writes `crash.log`, the next start takes it once).
  - `crypto.rs` (SHA-256 and random bytes from Windows' CNG).
  - `json_file.rs` (where files live, JSON load with sharing-violation retry, `save` synced for
    roaming `%APPDATA%` files, `save_cache` unsynced for `%LOCALAPPDATA%` caches, and `FileLock`
    cross-process & cross-thread locking through session-scoped Windows named mutexes
    (`CreateMutexW` under `Local\`) keyed by canonical path, leaving no `.lock` files on disk) and
    `whole_file.rs` (files written whole through a temporary file of their own with PID-reuse and
    rename retries, `read_with_retry`, flushed to the disk first only for the user's own files,
    `write_synced`, not caches; leftovers pruned after ten minutes).
  - `bytes.rs` (little-endian numbers in file data, `None` past the end).
  - `picture_cache.rs` (a folder of downloaded pictures kept byte for byte, with week-long
    misses, for covers and page art).
  - `appearance.rs` (how the window looks: theme including OLED Black, background including
    Acrylic, surface tint, Windows or custom RGB accent with HEX/HSV helpers and preset swatches,
    Play button colour, Windows 11 corners & frame border, interface scale, and `AnimatedCovers`,
    saved by `config::save_appearance` under `appearance`; Windows' light/dark apps, transparency,
    Windows 11 build capabilities, and accent palette read from the registry).
  - `security.rs` (the user's SID, whether elevated, handle-based granting and rollback DACL
    restoration rejecting symlink/mount-point reparse tags via `reject_link_handle` while allowing
    CompactOS/OneDrive files, `owner_is_admin`).
  - `clipboard.rs` (a file (`CF_HDROP`) or text (`CF_UNICODETEXT`) put on the clipboard, and its
    text read back, through a message-only window).
  - `version_info.rs` (a file's `ProductName`/`ProductVersion`, and its fixed file version).
  - `text.rs` (`file_name_for`: a file or folder name from a game's name) and `xml.rs` (flat-arena
    XML reader for EA and Xbox manifests).
  - `com.rs` (`ComGuard::new` for MTA and `ComGuard::sta` for STA).
- `examples/scan.rs` – headless check: `-v` (with each game's uninstall route and Nexus Mods
  page), `--graphics`, `--icons <dir>`, `--nvidia`, `--pc`, `--covers` (each game's cover source,
  read only), `--saves` (each game's saves and config folders from PCGamingWiki), `--play` (last
  played and play time as the app shows them, open sessions, display changes to put back, what
  runs now; read only).

## Scanning
- `scan_all` runs these steps in order:
  1. The store scanners (`SCANNERS` in `lib.rs`, running concurrently in `std::thread::scope` while
     local config and custom games load on the calling thread, then merged in priority order: when
     two stores report one install folder, the earlier keeps the game).
  2. `config::apply`.
  3. `default_program`.
  4. `dedupe_install_dirs` (a dropped duplicate gives its program to the kept game).
  5. Custom games, with `apply` too.
  6. `complete_game` (an Unreal launcher gives way to the program it starts unless the user chose
     the program, icon fallback, then `arch` from the PE header unless already set, and
     `installed`, the day the game's folder was created).
- A store that fails adds a `ScanError` to `ScanReport::errors`; it never hides other stores'
  games.
- **New store**: a module with `pub fn scan() -> Result<Vec<Game>>`, a `Store` variant, and an
  entry in `SCANNERS`.
- **Game ids** are `<store>:<store id>` and stable: they key the list and the user's files.
- **Program precedence**: the user's choice > the shipped `config/games.json` (recognised by the
  game's binaries, never store ids) > the scanner's. A chosen bitness replaces `Game::arch`. An
  entry's `nexusMods` domain wins over Nexus's name for the game in the same way.

## Files
- `json_file::user_file` → `%APPDATA%\Game Manager`: the user's `game-settings.json`,
  `custom-games.json`, `mods.json` and `reshade.json`, their own shaders and add-ons in
  `reshade\custom`, and their own covers in `covers` (`<game id>.jpg`, `:` as `_`), page art in
  `page-art` and icons in `icons` the same way, and `steamgriddb.json` (which SteamGridDB picture
  each part came from), `play-history.json` (each game's last played, seconds and sessions,
  the sessions still open, and display changes still to put back), and `save-backups.json` (each
  game's backups folder name and its After each session switch). The SteamGridDB key is in
  Credential Manager, not in a file.
  - They are loaded before saving, so an unreadable file is never overwritten, and unknown fields
    are kept. Each read-modify-write acquires a session-scoped Windows named mutex keyed by the
    file's path (`json_file::lock`), serializing threads and separate `app.exe` processes without
    leaving `.lock` files in `%APPDATA%\Game Manager`.
- `json_file::local_file` → `%LOCALAPPDATA%\Game Manager`: caches, safe to delete
  (`cache\sizes.json` among them: each game's size and when it was measured).
- `Documents\Game Manager\Save backups\<game>\<YYYY-MM-DD HH-MM-SS>.zip` (`save_backups.rs`):
  the user's save backups, never a cache.
- `build.rs` ships every `config/*.json` and `7-Zip\` next to `app.exe` (the parent of the
  `build` folder above `OUT_DIR`, since Cargo gives a build script no other); `config::shipped_file`
  finds them there or one folder up (examples). Unit tests read the repository's own `config\` and
  `tools\` instead: Cargo's build folder layout is its own, and Rust 1.100 moved the tests deeper.
- **Format numbers**: bump the one whose layout changes.
  - `snapshot::VERSION`: the serde form of `Game`.
  - `icon::CACHE_FORMAT`.
  - `covers::CACHE_FORMAT` (what is cached for a cover).
  - `page_art::CACHE_FORMAT` (what is cached for a page's background and logo).
  - `dxvk::CACHE_FORMAT`.
  - `reshade::CACHE_FORMAT`.

## Rules
- **Errors**: return `gm_core::Result<T>` with a `gm_core::Error` variant, never a `String`
  error. A new failure gets its own variant when a caller may want to tell it apart.
- **`unsafe`**: every block holds one operation and gets a `// SAFETY:` comment (Clippy enforces
  both). A handle that must be freed is owned by a type whose `Drop` frees it:
  `data_module::DataModule`, `ItemIdList`, `ComGuard`, WinHTTP's `Handle`, `elevate::OwnedHandle`.
- **No game-specific data in code**: knowledge of particular games goes into `config/games.json`.
  Store file formats and registry locations stay in the scanners.
- **Network goes through `http.rs`**, with a User-Agent that has contact details.
  - PCGamingWiki: one request a second.
  - GitHub's API: 60 anonymous requests an hour.
  - Nexus Mods: only its public list of games (`data.nexusmods.com`, 1.8 MB), at most once a
    week. Its v1 API needs a personal key, and its API policy forbids one in an app for others.
  - SteamGridDB: only with the user's own key (Settings), only while the Artwork dialog is open,
    one game at a time. It publishes no terms for sharing a key, so none ships with the app.
- **windows-rs bindings**: Win32 features follow namespace paths (`core/Cargo.toml`, e.g.
  `Win32_UI_Shell`). The bindings come from windows-rs master and change shape between commits
  (typed handles/flags, `Option` vs raw pointers, `Result` returns): fix call sites to the new
  signatures.
  - A function the crate has no binding for (dxva2's monitor API) is declared in its module with
    `#[link(name = "…")] unsafe extern "system"`, not through another windows-rs crate.
  - A function newer than Windows 10 1703 (mscms's per-display colour profiles) is loaded with
    `GetProcAddress`: an import would stop `app.exe` from starting on older Windows.

## Facts learned the hard way
- **Saves and config folders** (`game_data.rs`): PCGamingWiki's `GameData` table needs a
  bot-password login since August 2026, so the paths come from the page's
  `{{Game data/saves|<platform>|<path>|…}}` and `{{Game data/config|…}}` templates. Paths use
  `Template:Path`'s placeholders (`{{p|userprofile\Documents}}`, `{{p|game}}`, `{{p|uid}}`…, also
  written `{{path|…}}`); Documents and Saved Games are the known folders, wherever the user moved
  them. On 38 games: 31 pages (27 with the prefix search), the saves folder on disk for 24, the
  config folder for 18, 6 configs only in the registry (named, never opened), and Hogwarts
  Legacy's config path wrong on the wiki ("Hogwarts Legacy" for "HogwartsLegacy").
- **Graphics APIs**: PCGamingWiki first, because files alone mislead. On 37 games:
  - GTA V imports only `d3d9.dll` but runs Direct3D 11.
  - Every Unreal game imports `d3d9.dll`/`opengl32.dll`.
  - Plug-ins import Direct3D 11/12.
  - Unity loads its API at run time.

  The answer is a suggestion; the user picks one API in Game settings, so detection keeps no
  cross-checks.
- **My PC** (each fact is in its module's `//!` doc too):
  - `ProductName` still says "Windows 10" on Windows 11: build 22000 and later are named 11.
  - NVIDIA's driver number is the last five digits of Windows' driver version (32.0.16.2112 is
    621.12).
  - The display class key keeps drivers of cards no longer plugged in, and virtual adapters
    (Parsec) have no PCI `VEN_`: a card counts when `EnumDisplayDevicesW` lists it.
  - SMBIOS memory sizes with bit 15 set are in KB; 32 GB and larger modules use the extended size.
  - `HwSchMode` is 2 for GPU scheduling on, 1 off; with no value it isn't offered.
  - `DirectXUserGlobalSettings` flags can hold more bits (2097): only the lowest is on or off.
  - `scan --pc` read everything here in about 50 ms; DDC/CI brightness is slower, and a TV
    over HDMI has none.
- **Unreal Engine games** (`unreal.rs`): Steam's and Epic's data name the small launcher at the
  game's root (Unreal's `BootstrapPackagedGame`, 200–440 KB, beside `Engine\`), which only starts
  the game. On 5 games its resource `RCDATA 201` named the real program every time:
  `Snowfall\Binaries\Win64\GWT.exe` for `GWT.exe`, `Phoenix\Binaries\Win64\HogwartsLegacy.exe`,
  `SwayzeGame\Binaries\Win64\SwayzeGame.exe`; only Sifu's and The Outer Worlds' were
  `*-Shipping.exe`, so names are never guessed. Unreal Engine 3 games (Assassin's Creed
  Chronicles) have no launcher.
- **Stores**:
  - **Steam's app info cache** (`steam.rs`): modern Steam clients shard `appcache\appinfo.vdf`
    into 256 V2A (`0x0756442A`, v42) files in `appcache\appinfo\appinfo_<xx>.vdf`, indexed by the
    low byte of the 32-bit MurmurHash3 finalizer (`fmix32`) of the app id. Index entries are
    variable-length (`16 + meta_size` bytes: 64 normally, 76 with extra app ids) and each app's
    data blob begins with a 20-byte SHA-1 before binary KeyValues; legacy monolithic V28/V29
    `appcache\appinfo.vdf` stays as a fallback.
  - The EA app's data is encrypted: there is no EA-app launch link.
  - Xbox packaged games start only through `shell:AppsFolder\<family>!<app>`.
  - A GOG primary task can be a launcher (Witcher 3's `REDprelauncher.exe`).
  - **Steam's play history** (`steam::play_times`): `userdata\<account>\config\localconfig.vdf`,
    `UserLocalConfigStore > Software > Valve > Steam > apps > <appid>` with `LastPlayed` (seconds
    since 1970) and `Playtime` (minutes); key case varies (`Software`/`software`, `apps`/`Apps`).
    The account is `config\loginusers.vdf`'s user with `MostRecent` "1": its SteamID64's low 32
    bits name the `userdata` folder. On this PC: 111 apps, read in about 0.2 s. Steam writes the
    file a while after a game ends, not at once.
  - **Ubisoft Connect** (`ubisoft.rs`):
    - The registry has each game's folder (`Ubisoft\Launcher\Installs\<install id>`, checked in
      both 32-bit `WOW6432Node` and 64-bit hives, forward slashes) and an Uninstall entry
      `Uplay Install <id>` with its name and icon. Entries outlive their folders (games bought on
      Epic and removed there), so folders without a real game `.exe` are skipped.
    - Current launchers encrypt their game list
      (`%LOCALAPPDATA%\Ubisoft Game Launcher\cache\configuration\configurations.vdat`). Any
      plaintext `configurations` file in `%LOCALAPPDATA%\Ubisoft Game Launcher\cache\configuration`
      or `<launcher>\cache\configuration` is read when present (programs via `path.relative` or
      `path.register`, extra launch actions with `{AppId}` expansion, `thumb_image`,
      `background_image`, `logo_image`), never required.
    - That cache is keyed by the install id (field 2), falling back to the Ubisoft id (field 1)
      for standalone older titles with install id 0 and `start_game` (Rayman Origins, Splinter
      Cell, Prince of Persia: The Sands of Time), and preferring entries with `start_game` when an
      install id appears multiple times (Assassin's Creed Unity 720).
    - Without it the game's program is the largest `.exe` outside installer/staging/anti-cheat
      folders (walking breadth-first in `graphics::binaries`), skipping redistributables and
      deprioritizing settings/updater tools behind real game binaries.
- **Uninstalling** (`uninstall.rs`):
  - Steam: `steam://uninstall/<appid>` shows Steam's own confirmation.
  - Ubisoft Connect: `uplay://uninstall/<install id>`, the link its Uninstall entries pass to
    `upc.exe`. Not run in a check; the user tries it.
  - GOG and the EA app write a Windows Uninstall entry whose `InstallLocation` is the game's
    folder. GOG's is the game's `unins000.exe`; the EA app's is
    `Common Files\EAInstaller\<game>\Cleanup.exe uninstall_game -autologging`, unquoted, so the
    command is split after `.exe`.
  - Epic keeps no Uninstall entry: the app opens the launcher's library
    (`com.epicgames.launcher://library`). Xbox games go to `ms-settings:appsfeatures`.
  - On 37 games, `scan -v` found every Steam, GOG and EA route.
- **Windows' look** (`appearance.rs`):
  - `AccentPalette` (`HKCU\...\Explorer\Accent`) is 32 bytes: eight RGBA colours, Light 3 to
    Dark 3 around the accent and one unused. WinUI fills accent controls with Light 2 in dark apps
    and Dark 1 in light ones; this PC's gold read as (255, 213, 42) and (225, 157, 0).
  - Mica needs build 22621 (`DWMWA_SYSTEMBACKDROP_TYPE`). With transparency effects off
    (`EnableTransparency` 0) Windows draws Mica as a solid colour itself: the app needs no case
    for it.
- **Page art** (`page_art.rs`):
  - **Steam**: `GetItems` lists `library_hero` and `library_hero_2x` (3840 × 1240, about 1 MB, no
    text in it) but no logo; the store serves `logo_2x.png` and `logo.png` beside them all the
    same, through `asset_url_format`. Steam draws its logos on a canvas up to 1280 × 720 with
    transparent margins, so the app trims them. The client keeps `library_hero.jpg` (1920 × 620)
    and `logo.png` where it keeps the cover. Older apps have neither (Child of Light: 404).
  - **GOG**: the API's `_links` has `galaxyBackgroundImage` (2560 × 670), `backgroundImage` and
    `logo` (1600 × 740 PNG); Galaxy keeps `<hash>_glx_bg_top_padding_7.webp` beside the cover.
  - **Epic**: the catalog's `DieselGameBox` (or `DieselGameBoxWide` / `OfferImageWide` /
    `DieselStoreFrontWide`) is 2560 × 1440 with the title drawn in it more often than not, and
    only 18 of 858 items have a `DieselGameBoxLogo`. Epic games ask the Steam store by name
    first: Cyberpunk 2077 and Hogwarts Legacy got clean heroes and logos there.
  - **Ubisoft**: the configuration's `background_image` (typically 1200 × 700 JPEG) and
    `logo_image` (transparent PNG) are cached locally in
    `%ProgramData%\Ubisoft\Ubisoft Game Launcher\cache\assets` (current launcher) or
    `<launcher>\cache\assets` (older launcher) and served on Ubisoft's CDN; Ubisoft games ask the
    Steam store by name first and fall back to Ubisoft's art when Steam has none (Child of Light).
  - **Xbox**: the catalog's `SuperHeroArt` (3840 × 2160, a 2.4 MB JPEG for Forza Horizon 5) has
    no text; `TitledHeroArt` (1920 × 1080) does; few products list a `Logo`.
- **Cover art** (`covers.rs`):
  - **Steam's client** keeps 300 × 450 covers in `appcache\librarycache\<appid>`, as
    `library_600x900.jpg` whatever their size, or as `library_capsule.jpg`, often in a folder
    named after a hash. The 600 × 900 one: `IStoreBrowseService/GetItems` with
    `include_assets` gives `asset_url_format` and `library_capsule_2x`, under
    `shared.fastly.steamstatic.com/store_item_assets/`.
  - **GOG Galaxy** keeps 342 × 482 WebP covers in
    `%ProgramData%\GOG.com\Galaxy\webcache\<user>\gog\<id>\<hash>_glx_vertical_cover.webp`
    (image-webp reads them; WIC needed Windows' WebP extension). The original:
    `api.gog.com/v2/games/<id>` → `_links.boxArtImage`, a JPEG. It is usually 342 × 482 too (older
    titles like Deus Ex: Invisible War return 171 × 241, in which case `covers.rs` keeps Galaxy's
    sharper 342 × 482 local copy when present).
  - **The Epic launcher** keeps its catalog, not the pictures: the legacy launcher in
    `Data\Catalog\catcache.bin` (base64 JSON), the current one in `cache\prod\catalog-cache.json`.
    Items list a `DieselGameBoxTall` address on `cdn1.epicgames.com`: the original is a
    1200 × 1600 PNG of about 1.7 MB (its server would resize it on `?h=600&w=450&resize=1`, as a
    JPEG). Epic's GraphQL store lookup needs a browser's User-Agent: not used.
  - **Xbox**: `displaycatalog.mp.microsoft.com/v7.0/products?bigIds=<StoreId>` lists a 2:3
    `Poster`: Forza Horizon 5's original is a 1440 × 2160 JPEG of 617 KB (`?w=400&h=600` would
    resize it).
  - **Originals at the display's scaling**: a 200 × 300 DIP tile is 450 × 675 px at 225%. The old
    400 × 600 thumbnails were enlarged there; the originals are shrunk by Direct2D instead.
  - **Ubisoft Connect** has no cover by id. Its old cache's picture is 240 × 280, so the Steam
    store is asked by name first and the picture stays only when that finds nothing. On 4
    games the store had 2 under the same name (not "Beyond Good & Evil - 20th Anniversary
    Edition", nor "Tom Clancy's Splinter Cell Chaos Theory" for the entry's shorter name).
  - **By name**: the Steam store's `storesearch` is loose ("Alan Wake 2" finds a Beat Saber
    song), so only a result with the same letters counts. It found all 3 EA games and Shadow of
    War on 37; Alan Wake 2 isn't on Steam.
  - On 37 games: all 16 Steam and 3 GOG covers were on the PC, all 9 Epic addresses were in the
    catalog cache, and the first start had 48 covers cached after about 20 s.
- **Protected folders**: Epic/EA under `C:\Program Files` need administrator rights; Steam's and
  some Epic folders grant Users full control. Mod file changes there run in
  `app.exe --file-ops <ops>`, started with `runas`.
  - **The ops go on the command line, or in a file whose SHA-256 is on it** (over 30 000
    characters: Deploy to many protected games), so the elevated copy uses nothing another
    program changed. Game Manager deletes that file afterwards, never the elevated copy.
  - **The elevated copy checks the work before any of it runs** (`mods::vet`,
    `elevate::check_paths`): whole local paths without NTFS `:` streams, none in the Windows
    directory (`GetWindowsDirectoryW` + `GetLongPathNameW`, failing closed if unreadable), no
    junction or symbolic link a standard user made on the way (an administrator's is followed),
    none inside a `CopyTree`'s source, and `Writable` only for ReShade's saved files. Otherwise
    nothing runs, and the exit code says why (`ERROR_BAD_PATHNAME`,
    `ERROR_REPARSE_POINT_ENCOUNTERED`, `ERROR_NOT_SUPPORTED`, `ERROR_DATA_CHECKSUM_ERROR`).
  - **What it copies is what was planned** (`mods::SourceHashes`): every source (the caches and
    staging in `%LOCALAPPDATA%`, the Vulkan layer's DLLs too) travels with its SHA-256, read
    before the UAC prompt. As administrator a source is read once and written from those bytes
    only when they still have it; a file swapped meanwhile fails with `ERROR_DATA_CHECKSUM_ERROR`
    and the run is undone.
- **Development builds** (DXVK's master, ReShade's CI) come from GitHub Actions through
  nightly.link, a third party: the ZIP must have the SHA-256 GitHub's API lists for the artifact
  (`digest`) before it is unpacked, and a run that lists none offers no build. nightly.link's
  ZIP is the artifact byte for byte (checked on ReShade's "ReShade Setup").
- **NVAPI**: `nvapi64.dll` (System32 only) exports just `nvapi_QueryInterface`; functions are
  fetched by the ids in NVIDIA's `nvapi_interface.h`.
  - **Struct packing**: `NVDRS_SETTING_V1` is inside `#pragma pack(4)` in `nvapi.h`. Its value
    unions are 4 100 bytes, so the struct is 12 320 bytes and its version `0x13020`. Assuming
    8-byte alignment gave 0x13028 and the driver answered −9 (incompatible struct version).
  - **Settings**: Present Method `0x20D690F8` and its flags `0x20324987`, from
    nvidiaProfileInspector's `CustomSettingNames.xml`.
  - **Reads and writes**: reading needs no rights, and neither does setting Present Method.
    Writing the flags (`OGL_DX_PRESENT_DEBUG`) answers −137 without administrator rights, so
    plans fall back to `app.exe --nvidia-ops <plan>` (the UAC prompt).
    - A refused session is never saved: nothing is left.
    - `cargo test -p gm-core live_profile_round_trip -- --ignored` checks this on an NVIDIA PC.
    - `app.exe --nvidia-ops <percent-encoded plan>` can be run directly.
  - Many games' predefined profiles already hold NVIDIA's "Auto".
- **Large Address Aware**:
  - **The flag**: bit `0x0020` of the COFF Characteristics (PE offset + 22); only x86 PE32 programs
    are patched.
  - **The checksum** (optional header + 64) is the folded 16-bit word sum without the field, plus
    the file's length (`pe::checksum`). It reproduces the stored checksum of Windows' own programs
    exactly. It is kept valid when a program has one; 0 stays 0.
  - **Steam's DRM wrapper** (SteamStub) adds a `.bind` section (Tomb Raider: Legend's `trl.exe`).
    A changed program may not start, so the app warns but still patches.
  - **Updates**: a game update replaces the patched program, and the old backup is then stale and
    removed.
- **ReShade**:
  - **Builds**: every setup (reshade.me's `ReShade_Setup_<v>_Addon.exe` and `ReShade_Setup_<v>.exe`,
    and the CI's "ReShade Setup" artifact) appends a ZIP of `ReShade32/64.dll` and their layer
    `.json` files. The ZIP's offsets count from its own start, not the file's: it starts at the
    central directory minus the offset the directory states (`appended_zip`).
  - **Add-ons**: the CI's `Release` configuration is `RESHADE_ADDON=2` (full, like `_Addon`); the
    official no-add-on build is `Release Signed`, `=1`. CI artifacts expire after 90 days.
  - **Signatures**: the No Addons build's `ReShade32/64.dll` are signed with ReShade's own
    self-signed certificate (`CN=ReShade, E=info@reshade.me`), which Windows answers with
    `CERT_E_UNTRUSTEDROOT`; the Addon and CI builds' DLLs are unsigned (6.8.0). So only a broken
    signature refuses a ReShade file (`signature::reject_broken`), never an untrusted one.
  - **As its setup does**: `d3d9.dll` (D3D9), `dxgi.dll` (D3D10–12), `opengl32.dll`; Direct3D 8
    needs d3d8to9 or DXVK; a DLL whose ProductName is "DXVK" means the Vulkan layer. Default
    effects are the `Enabled=1`/`Required=1` packages of `EffectPackages.ini`. In a protected
    folder, `ReShade.ini`, `ReShadePreset.ini` and `ReShade.log` are created and given to the
    user (Modify), or ReShade cannot save there.
  - **The Vulkan layer**: `%ProgramData%\ReShade` (`ReShade32/64.dll` + `.json`), registered under
    `HKLM\SOFTWARE\Khronos\Vulkan\ImplicitLayers` (32-bit under `WOW6432Node`); the folder grants
    ALL APPLICATION PACKAGES read & execute. A standard user may create folders in
    `%ProgramData%`, so an existing `ReShade` folder and its layer files must be owned by
    Administrators, SYSTEM or TrustedInstaller, and not be junctions; otherwise the layer isn't
    touched and the error asks to delete the folder. `ReShadeApps.ini` (UTF-8 with BOM) has one
    `Apps=` line of paths split by commas, so a path with a comma can never match; it is left
    byte for byte except for the game's own entry. ReShade's setup removes the layer when the
    list ends empty, and so does Game Manager.
  - **Shader packs**: GitHub's and GitLab's branch archives answer HEAD with an ETag, which tells whether a
    pack changed. Some releases carry no files (PumboAutoHDR): use the branch archive.
    `cargo test -p gm-core live_packs -- --ignored --nocapture` downloads every pack and reports
    its effects.
  - **Add-ons**: some entries of `Addons.ini` link a plain `.addon` as `DownloadUrl64`; it is
    kept as `.addon64`. Its links can be broken (ShaderToggler's 32-bit one): one bitness that
    downloads is enough. `live_addons` downloads every add-on. A No Addons build gets none.
- **Upscalers**:
  - **Sources**: only the vendors' own signed DLLs, from their GitHub repositories at each tag.
    Each kind names its `signer` in `config/upscalers.json` (NVIDIA Corporation, Advanced Micro
    Devices, Intel Corporation, as their certificates say; DLSS 2.2.1's reads "Nvidia
    Corporation", so case is ignored): a DLL signed by anyone else is not kept.
    - NVIDIA/DLSS `lib/Windows_x86_64/rel` (SR since 2.2.1, RR 310.1.0, FG 310.4.0).
    - intel/xess `bin` (SR since 1.2.0, as 1.0 and 1.1 need more DLLs; DX11, FG, XeLL 2.0.1).
    - FidelityFX-SDK `PrebuiltSignedDLL` (1.1.x) and `Kits/FidelityFX/signedbin` (2.x).
    - Streamline only inside its release archives since 2.7.32, `bin\x64\` (production;
      `bin\x64\development\` is not). Older tags hold Git LFS pointers (real files on
      `media.githubusercontent.com`).
  - **Streamline 1 games can't load Streamline 2**: the catalog's `sameMajor` offers only
    versions of the game's own major version, and every listed version is 2.x.
  - **No community archive**: DLSS Swapper's is GPL-3.0, and its author pays for its hosting.
  - **Versions**: the SDK's tag is not always the DLL's version. DLSS SDK 2.2.1 ships DLL
    2.2.16, FidelityFX SDK 1.1.4 DLL 1.0.1, XeSS SDK 3.0.2 DLL 2.0.2. Version strings can read
    "2,14,16,0", so the fixed file version is used.
  - `cargo test -p gm-core live_upscalers -- --ignored --nocapture` downloads the oldest
    version of every kind (about 450 MB, Streamline's archive included) and checks each DLL.
- **NVIDIA DLSS overrides** (`mods/dlss_override.rs`):
  - **Settings**: from nvidiaProfileInspector's `CustomSettingNames.xml`, group "05 - Upscaling
    and Frame Generation", copied into `config/nvidia-overrides.json` with each one's minimum
    driver. NVIDIA adds presets with drivers: add them there.
  - **Rights**: with driver 621.12 all of them were written without administrator rights.
  - **The driver's DLLs**: `%ProgramData%\NVIDIA\NGX\models\<model>\versions\<n>`, with n =
    major << 16 | minor << 8 | patch (20318480 = 310.9.16). The models are `dlss`, `dlssd`,
    `dlssg` and `sl_*_0`.
  - **The driver's version**: `NvAPI_SYS_GetDriverAndBranchVersion` (`0x2926AAAD`), 62112 for
    621.12.
  - **What the NVIDIA app writes**: resetting its DLSS override writes every setting as Off or
    N/A, as the user's own values in the profile. Most profiles inherit them from the base
    profile instead.
  - **One profile for two records**: DXVK's Present Method and the overrides share the `.exe`'s
    profile. Each keeps its own originals. A profile either record says Game Manager created
    counts as created for the other too (the `ours` argument of `nvidia::plan_settings`), and
    `apply` deletes it only once it is empty.
  - **Checks**:
    - `cargo test -p gm-core live_overrides_round_trip -- --ignored` writes to a made-up `.exe`'s
      new profile, alone and shared with DXVK's.
    - `scan --nvidia` lists what each profile holds.
