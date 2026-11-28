//! Starts games through the Windows shell (`ShellExecuteW`, restricting URIs to
//! `ALLOWED_URI_SCHEMES`, `shell:` to `shell:AppsFolder\`, and rejecting control characters), and
//! opens their folders in File Explorer.

use crate::{Error, Launch, Result, folder_key, on_disk_case};
use std::path::Path;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

/// URI schemes `launch` allows passing to `ShellExecuteW`: store launchers, Windows shell and
/// settings links, and web pages. Local `file:` URIs, script schemes and arbitrary protocol
/// handlers are rejected.
const ALLOWED_URI_SCHEMES: &[&str] = &[
    "steam",
    "com.epicgames.launcher",
    "uplay",
    "goggalaxy",
    "origin2",
    "ea",
    "msxbox",
    "shell",
    "ms-settings",
    "ms-windows-store",
    "http",
    "https",
];

fn is_allowed_uri(uri: &str) -> bool {
    if uri.chars().any(char::is_control) {
        return false;
    }
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Some((scheme, rest)) = trimmed.split_once(':') else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    if scheme.eq_ignore_ascii_case("shell") {
        // Only allow launching registered UWP/Xbox apps (`shell:AppsFolder\...`), never arbitrary
        // `shell:::{CLSID}` namespaces.
        return rest
            .get(..r"AppsFolder\".len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"AppsFolder\"))
            && rest.len() > r"AppsFolder\".len();
    }
    ALLOWED_URI_SCHEMES
        .iter()
        .any(|allowed| scheme.eq_ignore_ascii_case(allowed))
}

/// Launches a game. Store URIs (e.g. `steam://`) are handed to their registered client.
pub fn launch(launch: &Launch) -> Result<()> {
    let (target, args, working_dir) = match launch {
        Launch::Uri(uri) => {
            if !is_allowed_uri(uri) {
                return Err(Error::UnsupportedUri(uri.clone()));
            }
            (HSTRING::from(uri.trim()), HSTRING::new(), HSTRING::new())
        }
        Launch::Exe {
            path,
            args,
            working_dir,
        } => {
            // Many games load their data relative to the current folder, so never inherit ours.
            let dir = working_dir.as_deref().or_else(|| path.parent());
            (
                HSTRING::from(path.as_os_str()),
                HSTRING::from(args.as_str()),
                dir.map_or_default(|d| HSTRING::from(d.as_os_str())),
            )
        }
    };
    let optional = |s: &HSTRING| {
        if s.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(s.as_ptr())
        }
    };

    // SAFETY: all string arguments are valid, null-terminated wide strings that outlive the call.
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &target,
            optional(&args),
            optional(&working_dir),
            SW_SHOWNORMAL,
        )
    };

    // ShellExecuteW reports success with a value greater than 32.
    let code = result.0 as usize;
    if code > 32 {
        Ok(())
    } else {
        Err(Error::Shell {
            action: "launch",
            target: target.to_string_lossy(),
            code,
        })
    }
}

/// Opens a game's folder in File Explorer, with `program` selected when it is directly in that
/// folder. Call it on the UI thread, like `launch`: the Shell needs COM, which is initialized there.
pub fn open_folder(dir: &Path, program: Option<&Path>) -> Result<()> {
    // Follows links: an Xbox game's `WindowsApps` package folder is a link to its real
    // `XboxGames\...\Content` folder, which File Explorer can show.
    let folder = on_disk_case(dir);
    if !folder.is_dir() {
        return Err(Error::NotFound(dir.to_path_buf()));
    }
    if let Some(name) = item_to_select(dir, program).and_then(Path::file_name)
        && select_in_folder(&folder.join(name))
    {
        return Ok(());
    }

    let path = HSTRING::from(folder.as_os_str());
    // SAFETY: `path` is a valid, null-terminated wide string that outlives the call.
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &path,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = result.0 as usize;
    if code > 32 {
        Ok(())
    } else {
        Err(Error::Shell {
            action: "open",
            target: folder.display().to_string(),
            code,
        })
    }
}

/// Opens the folder holding `file` with `file` selected; `false` when the Shell could not.
fn select_in_folder(file: &Path) -> bool {
    let path = HSTRING::from(file.as_os_str());
    // SAFETY: `path` is a valid, null-terminated wide string that outlives the call.
    let pidl = unsafe { ILCreateFromPathW(&path) };
    if pidl.is_null() {
        return false;
    }
    let item = ItemIdList(pidl);
    // SAFETY: `item` holds a valid absolute item ID list from ILCreateFromPathW. Without child
    // items, the Shell opens the item's parent folder and selects the item.
    let result = unsafe { SHOpenFolderAndSelectItems(item.0.cast_const(), None, 0) };
    result.is_ok()
}

/// An item ID list from `ILCreateFromPathW`, freed when dropped.
struct ItemIdList(*mut ITEMIDLIST);

impl Drop for ItemIdList {
    fn drop(&mut self) {
        // SAFETY: allocated by ILCreateFromPathW, only this value owns it, and it is freed once,
        // here.
        unsafe { ILFree(Some(self.0.cast_const())) };
    }
}

/// The program to select in the game's folder: only one directly inside it, so File Explorer
/// still shows the game folder itself (Witcher 3's `bin\x64_dx12\witcher3.exe` is not selected).
fn item_to_select<'a>(dir: &Path, program: Option<&'a Path>) -> Option<&'a Path> {
    program.filter(|program| {
        program
            .parent()
            .is_some_and(|parent| folder_key(parent) == folder_key(dir))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn selects_only_a_program_directly_in_the_folder() {
        let dir = Path::new(r"C:\Program Files\EA Games\Dead Space (2023)");
        let exe = PathBuf::from(r"C:\Program Files\EA Games\Dead Space (2023)\Dead Space.exe");
        assert_eq!(item_to_select(dir, Some(&exe)), Some(exe.as_path()));
        // Letter case and a trailing backslash do not matter.
        let other_case = Path::new(r"c:\program files\ea games\dead space (2023)\");
        assert_eq!(item_to_select(other_case, Some(&exe)), Some(exe.as_path()));

        let witcher = Path::new(r"C:\GOG Games\The Witcher 3");
        let nested = PathBuf::from(r"C:\GOG Games\The Witcher 3\bin\x64_dx12\witcher3.exe");
        assert_eq!(item_to_select(witcher, Some(&nested)), None);
        assert_eq!(item_to_select(witcher, Some(&exe)), None);
        assert_eq!(item_to_select(witcher, None), None);
    }

    #[test]
    fn missing_folders_are_reported_without_opening_anything() {
        let missing = Path::new(r"C:\does\not\exist\Special K");
        let error = open_folder(missing, None).unwrap_err();
        assert!(matches!(&error, Error::NotFound(dir) if dir == missing));
        assert_eq!(
            error.to_string(),
            r"C:\does\not\exist\Special K does not exist"
        );
    }

    #[test]
    fn launch_uri_enforces_scheme_allowlist() {
        for allowed in [
            "steam://rungameid/220",
            "STEAM://uninstall/220",
            "com.epicgames.launcher://apps/fn?action=launch",
            "uplay://launch/232/0",
            "goggalaxy://openGameView/42",
            "origin2://game/launch",
            "ea://launch",
            "msxbox://game/?productId=9N3PVJ211XZ2",
            r"shell:AppsFolder\Microsoft.Halo!Game",
            "ms-settings:display",
            "ms-windows-store://pdp/?productid=9N3PVJ211XZ2",
            "https://www.pcgamingwiki.com/wiki/Half-Life_2",
            "http://example.com/",
        ] {
            assert!(is_allowed_uri(allowed), "should allow {allowed}");
        }
        for rejected in [
            "",
            "   ",
            "file:///C:/Windows/System32/cmd.exe",
            "javascript:alert(1)",
            "cmd:calc",
            "ms-msdt:/id PCWDiagnostic",
            r"\\server\share\evil.exe",
            "C:\\Windows\\System32\\calc.exe",
            "steam://rungameid/220\r\n",
            "steam:",
            "shell:AppsFolder\\",
            "shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
        ] {
            assert!(!is_allowed_uri(rejected), "should reject {rejected}");
            let error = launch(&Launch::Uri(rejected.to_owned())).unwrap_err();
            assert!(
                matches!(error, Error::UnsupportedUri(_)),
                "{rejected}: {error}"
            );
        }
    }
}
