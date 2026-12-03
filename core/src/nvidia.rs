//! NVIDIA driver profile settings, in the driver profile that holds the game's `.exe` (the
//! database the NVIDIA Control Panel and nvidiaProfileInspector edit; ids and values from the
//! inspector's `CustomSettingNames.xml`):
//! - DXVK's for HDR on NVIDIA GPUs, "Vulkan/OpenGL Present Method" (`0x20D690F8`) and its flags
//!   (`0x20324987`, `OGL_DX_PRESENT_DEBUG`): `read` and `plan`, recorded as `NvidiaOriginal`.
//! - Any DWORD settings, such as the DLSS overrides (`mods::dlss_override`): `read_settings` and
//!   `plan_settings`, recorded as `Originals`. DXVK's two go through the same planner.
//! - The driver's version (`driver_version`), and the versions of the DLSS and Streamline DLLs it
//!   keeps in its NGX models folder (`ngx_version`).
//!
//! **Planning**: a setting changed for the first time has the user's value recorded first, and
//! going back sets it again (or takes the setting out when there was none). A profile Game
//! Manager created is deleted once it is empty. DXVK and the overrides may share one profile,
//! so either record's "created" counts for both (`ours`).
//!
//! NVAPI's driver settings (DRS) functions come from `nvapi64.dll`, which the driver installs in
//! System32 and which exports only `nvapi_QueryInterface`: each function is asked for by its id
//! (NVIDIA's `nvapi_interface.h`), with the structures of `nvapi.h` (sizes checked below).
//!
//! Reading needs no rights, and neither does writing the Present Method; the flags setting needs
//! administrator rights (the driver answers `NVAPI_INVALID_USER_PRIVILEGE`, as tested with
//! driver 32.0.16.2112). Then the same plan runs in a copy of Game Manager started as
//! administrator with `--nvidia-ops <plan>` (see `elevate`). A plan's changes are saved together
//! (`DRS_SaveSettings`) or not at all: a refused session is dropped unsaved.

use crate::elevate;
use crate::text::{percent_decode, percent_encode};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{s, w};

/// The argument that makes `app.exe` run a `DrsPlan` instead of its window.
pub const NVIDIA_OPS_ARG: &str = "--nvidia-ops";

/// "Vulkan/OpenGL Present Method".
pub const PRESENT_METHOD: u32 = 0x20D6_90F8;
/// "Vulkan/OpenGL Present Method - Flags".
pub const PRESENT_FLAGS: u32 = 0x2032_4987;

/// The Present Method values.
pub const PRESENT_METHODS: [(u32, &str); 3] = [
    (0, "Prefer native"),
    (1, "Prefer layered on DXGI Swapchain"),
    (2, "Auto"),
];

/// The Present Method flags that matter for DXVK.
pub const PRESENT_FLAG_VALUES: [(u32, &str); 2] = [
    (0x0008_0004, "Allow promoting DXVK to DXGI/DirectFlip"),
    (0x0008_02A5, "Treat DXVK as Native"),
];

/// A Present Method value's name.
pub fn method_label(value: u32) -> String {
    PRESENT_METHODS
        .iter()
        .find(|(known, _)| *known == value)
        .map_or_else(
            || format!("0x{value:08X}"),
            |(_, label)| (*label).to_owned(),
        )
}

/// A Present Method flags value's name; other bit sets as hex.
pub fn flags_label(value: u32) -> String {
    if value == 0 {
        return "None".to_owned();
    }
    PRESENT_FLAG_VALUES
        .iter()
        .find(|(known, _)| *known == value)
        .map_or_else(
            || format!("0x{value:08X}"),
            |(_, label)| (*label).to_owned(),
        )
}

/// The game's choice in DXVK settings; `None` is "as it was before Game Manager changed it".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NvidiaChoice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub present_method: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub present_flags: Option<u32>,
}

impl NvidiaChoice {
    pub fn is_original(&self) -> bool {
        *self == Self::default()
    }
}

/// What the `.exe`'s driver profile held before Game Manager changed it, to put it back.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NvidiaOriginal {
    pub profile: String,
    /// Game Manager created the profile (the `.exe` had none), so going back deletes it.
    #[serde(default)]
    pub created_profile: bool,
    /// The values the user had set in the profile; `None`: none (NVIDIA's or inherited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flags: Option<u32>,
}

/// A setting in the `.exe`'s profile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SettingState {
    /// The profile's value, the user's or NVIDIA's; `None`: not in the profile (the driver's
    /// global value applies).
    pub value: Option<u32>,
    /// The value when the user set it in this profile.
    pub user_value: Option<u32>,
}

/// The `.exe`'s driver profile, as far as DXVK's settings go.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileState {
    /// The profile's name; `None`: no profile holds the `.exe`.
    pub profile: Option<String>,
    pub method: SettingState,
    pub flags: SettingState,
}

impl ProfileState {
    /// The DXVK settings Game Manager chose that this profile no longer holds, with the user value
    /// it holds now (`None`: nothing user-set, i.e. NVIDIA's or global default): a driver update,
    /// the NVIDIA app or another tool changed them or deleted the profile.
    pub fn changed_elsewhere(&self, chosen: NvidiaChoice) -> Vec<(u32, Option<u32>)> {
        let mut changed = Vec::new();
        for (id, wanted, now) in [
            (
                PRESENT_METHOD,
                chosen.present_method,
                self.method.user_value,
            ),
            (PRESENT_FLAGS, chosen.present_flags, self.flags.user_value),
        ] {
            if let Some(wanted) = wanted
                && now != Some(wanted)
            {
                changed.push((id, now));
            }
        }
        changed
    }
}

/// The `.exe`'s driver profile, as far as the settings asked for go.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profile {
    /// The profile's name; `None`: no profile holds the `.exe`.
    pub name: Option<String>,
    /// Each setting asked for, in the order asked.
    pub settings: Vec<(u32, SettingState)>,
}

impl Profile {
    pub fn setting(&self, id: u32) -> SettingState {
        self.settings
            .iter()
            .find(|(known, _)| *known == id)
            .map_or_else(SettingState::default, |(_, state)| *state)
    }
}

/// What the `.exe`'s driver profile held before Game Manager changed some of its settings, to put
/// it back.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Originals {
    pub profile: String,
    /// Game Manager created the profile (the `.exe` had none, or another of its records says it
    /// made the profile), so going back deletes it once nothing else is in it.
    #[serde(default)]
    pub created_profile: bool,
    /// Each setting Game Manager changed, with the value the user had set before (`None`: none,
    /// NVIDIA's or inherited). Settings not listed were never changed.
    #[serde(default)]
    pub values: BTreeMap<u32, Option<u32>>,
}

impl Originals {
    /// Whether this record says Game Manager created `profile`.
    pub fn created(&self, profile: &str) -> bool {
        self.created_profile && self.profile == profile
    }
}

impl NvidiaOriginal {
    /// Whether this record says Game Manager created `profile`.
    pub fn created(&self, profile: &str) -> bool {
        self.created_profile && self.profile == profile
    }
}

/// The name of a profile Game Manager creates for a game whose `.exe` has none.
pub fn new_profile_name(game: &str) -> String {
    format!("{game} (Game Manager)")
}

impl From<&NvidiaOriginal> for Originals {
    fn from(original: &NvidiaOriginal) -> Self {
        Self {
            profile: original.profile.clone(),
            created_profile: original.created_profile,
            values: BTreeMap::from([
                (PRESENT_METHOD, original.method),
                (PRESENT_FLAGS, original.flags),
            ]),
        }
    }
}

impl From<Originals> for NvidiaOriginal {
    fn from(original: Originals) -> Self {
        Self {
            method: original.values.get(&PRESENT_METHOD).copied().flatten(),
            flags: original.values.get(&PRESENT_FLAGS).copied().flatten(),
            profile: original.profile,
            created_profile: original.created_profile,
        }
    }
}

/// Changes to one `.exe`'s driver profile, saved together.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DrsPlan {
    /// The program's file name (`game.exe`), as profiles list it.
    pub exe: String,
    /// A profile to create for the `.exe` first, which has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_profile: Option<String>,
    #[serde(default)]
    pub set: Vec<(u32, u32)>,
    /// Settings to take out of the profile, so NVIDIA's or the inherited value applies again.
    #[serde(default)]
    pub delete: Vec<u32>,
    /// Delete the profile at the end when nothing else is in it (Game Manager created it).
    #[serde(default)]
    pub delete_profile: bool,
}

impl DrsPlan {
    pub fn is_empty(&self) -> bool {
        self.create_profile.is_none()
            && self.set.is_empty()
            && self.delete.is_empty()
            && !self.delete_profile
    }
}

/// DXVK's Present Method settings through `plan_settings`: both settings are recorded together,
/// as `NvidiaOriginal` keeps them. `ours`: another record of Game Manager says it created the
/// profile that holds the `.exe` now.
pub fn plan(
    exe: &str,
    new_profile: &str,
    state: &ProfileState,
    wanted: NvidiaChoice,
    original: Option<&NvidiaOriginal>,
    ours: bool,
) -> (DrsPlan, Option<NvidiaOriginal>) {
    let profile = Profile {
        name: state.profile.clone(),
        settings: vec![(PRESENT_METHOD, state.method), (PRESENT_FLAGS, state.flags)],
    };
    let original = match original {
        Some(original) => Some(Originals::from(original)),
        // The first change records both settings, as `NvidiaOriginal` always has.
        None if !wanted.is_original() => Some(Originals {
            profile: state
                .profile
                .clone()
                .unwrap_or_else(|| new_profile.to_owned()),
            created_profile: state.profile.is_none() || ours,
            values: BTreeMap::from([
                (PRESENT_METHOD, state.method.user_value),
                (PRESENT_FLAGS, state.flags.user_value),
            ]),
        }),
        None => None,
    };
    let wanted = [
        (PRESENT_METHOD, wanted.present_method),
        (PRESENT_FLAGS, wanted.present_flags),
    ];
    let (plan, original) =
        plan_settings(exe, new_profile, &profile, &wanted, original.as_ref(), ours);
    (plan, original.map(NvidiaOriginal::from))
}

/// The plan that gives the `.exe`'s profile (`state`) the `wanted` values (`None`: as it was
/// before Game Manager changed it), and the originals to keep afterwards: `None` once everything
/// is as it was. `new_profile` names a profile to create when the `.exe` has none; `ours`:
/// another record of Game Manager says it created the profile that holds the `.exe` now.
///
/// A setting changed for the first time has its user value recorded first. Going back sets the
/// recorded value again, or takes the setting out of the profile when there was none; settings
/// never changed are left alone. A profile Game Manager created is deleted at the end, when
/// nothing else is in it.
pub fn plan_settings(
    exe: &str,
    new_profile: &str,
    state: &Profile,
    wanted: &[(u32, Option<u32>)],
    original: Option<&Originals>,
    ours: bool,
) -> (DrsPlan, Option<Originals>) {
    let mut plan = DrsPlan {
        exe: exe.to_owned(),
        ..DrsPlan::default()
    };
    let changing = wanted.iter().any(|(_, value)| value.is_some());
    let mut original = match original {
        Some(original) => original.clone(),
        None if changing => Originals {
            profile: state.name.clone().unwrap_or_else(|| new_profile.to_owned()),
            created_profile: state.name.is_none() || ours,
            values: BTreeMap::new(),
        },
        // Nothing changed before, nothing to change now.
        None => return (plan, None),
    };
    if state.name.is_none() {
        if !changing {
            // The profile is gone already: nothing is left to put back.
            return (plan, None);
        }
        plan.create_profile = Some(new_profile.to_owned());
        original.profile = new_profile.to_owned();
        original.created_profile = true;
    }
    for &(id, wanted) in wanted {
        let now = state.setting(id).user_value;
        let before = match original.values.get(&id) {
            Some(&before) => before,
            None if wanted.is_some() => {
                original.values.insert(id, now);
                now
            }
            // Never changed: not Game Manager's to put back.
            None => continue,
        };
        match (wanted, before) {
            // Skip writing settings that already hold this exact user value in the profile
            // (avoids unnecessary UAC prompts when only another setting changed or drifted).
            (Some(value), _) | (None, Some(value)) if now != Some(value) => {
                plan.set.push((id, value));
            }
            (Some(_), _) | (None, Some(_)) => {}
            (None, None) if now.is_some() => plan.delete.push(id),
            (None, None) => {}
        }
    }
    if changing {
        return (plan, Some(original));
    }
    plan.delete_profile = original.created_profile;
    (plan, None)
}

/// The `.exe`'s profile and both of DXVK's settings; `None` without an NVIDIA graphics driver.
pub fn read(exe: &str) -> Result<Option<ProfileState>> {
    Ok(
        read_settings(exe, &[PRESENT_METHOD, PRESENT_FLAGS])?.map(|profile| ProfileState {
            method: profile.setting(PRESENT_METHOD),
            flags: profile.setting(PRESENT_FLAGS),
            profile: profile.name,
        }),
    )
}

/// The `.exe`'s profile and the settings `ids`; `None` without an NVIDIA graphics driver.
pub fn read_settings(exe: &str, ids: &[u32]) -> Result<Option<Profile>> {
    let Some(api) = Nvapi::load()? else {
        return Ok(None);
    };
    let session = api.session()?;
    let Some(profile) = session.find(exe)? else {
        return Ok(Some(Profile {
            name: None,
            settings: ids
                .iter()
                .map(|&id| (id, SettingState::default()))
                .collect(),
        }));
    };
    Ok(Some(Profile {
        name: Some(session.profile_name(profile)?),
        settings: ids
            .iter()
            .map(|&id| Ok((id, session.setting(profile, id)?)))
            .collect::<Result<_>>()?,
    }))
}

/// The driver's version, e.g. 62112 for 621.12; `None` without an NVIDIA graphics driver.
pub fn driver_version() -> Result<Option<u32>> {
    let Some(api) = Nvapi::load()? else {
        return Ok(None);
    };
    let mut version = 0;
    let mut branch = [0u8; 64];
    // SAFETY: NVAPI is initialized; both out-pointers are valid, the branch buffer is
    // `NvAPI_ShortString`'s 64 bytes.
    let status = unsafe { (api.driver_version)(&mut version, branch.as_mut_ptr()) };
    check(status, "read the driver's version")?;
    Ok(Some(version))
}

/// A driver version as NVIDIA writes it: 62112 → "621.12".
pub fn driver_label(version: u32) -> String {
    format!("{}.{:02}", version / 100, version % 100)
}

/// The folder where the driver keeps its own DLSS and Streamline DLLs, one subfolder per model
/// (`dlss`, `dlssd`, `dlssg`, `sl_common_0`, …), each with `versions\<n>`.
fn ngx_models() -> Option<PathBuf> {
    Some(
        PathBuf::from(std::env::var_os("ProgramData")?)
            .join("NVIDIA")
            .join("NGX")
            .join("models"),
    )
}

/// The newest version the driver has downloaded of an NGX model (`dlss`): "310.9.16".
pub fn ngx_version(model: &str) -> Option<String> {
    let folder = ngx_models()?.join(model).join("versions");
    std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .max()
        .map(ngx_label)
}

/// An NGX `versions` folder's number: major << 16 | minor << 8 | patch.
fn ngx_label(number: u32) -> String {
    format!(
        "{}.{}.{}",
        number >> 16,
        (number >> 8) & 0xFF,
        number & 0xFF
    )
}

/// Applies the plan, as administrator when the driver asks for it.
pub fn run(plan: &DrsPlan) -> Result<()> {
    if plan.is_empty() {
        return Ok(());
    }
    match apply(plan) {
        Err(Error::Nvapi {
            status: INVALID_USER_PRIVILEGE,
            ..
        }) => {
            let json = serde_json::to_string(plan).map_err(Error::json("NVIDIA settings"))?;
            match elevate::run(NVIDIA_OPS_ARG, &percent_encode(&json)) {
                // The elevated copy's exit code carries NVAPI's status (see `run_encoded`).
                Err(Error::Elevated { code }) if code & 0xFFFF_0000 == ELEVATED_STATUS => {
                    Err(Error::Nvapi {
                        action: "save the settings",
                        status: -((code & 0xFFFF) as i32),
                    })
                }
                other => other,
            }
        }
        other => other,
    }
}

/// Exit codes of `run_encoded` that carry an NVAPI status: `0xE0000000 | -status`.
const ELEVATED_STATUS: u32 = 0xE000_0000;

/// Runs the plan passed with `--nvidia-ops`. The result is the program's exit code: 0, or
/// `0xE0000000` with NVAPI's status (negated) in the low bits.
pub fn run_encoded(encoded: &str) -> u32 {
    let plan = percent_decode(encoded).and_then(|json| serde_json::from_str::<DrsPlan>(&json).ok());
    let Some(plan) = plan else {
        return ELEVATED_STATUS | INVALID_ARGUMENT.unsigned_abs();
    };
    match apply(&plan) {
        Ok(()) => 0,
        Err(Error::Nvapi { status, .. }) => ELEVATED_STATUS | (status.unsigned_abs() & 0xFFFF),
        Err(_) => ELEVATED_STATUS | ERROR.unsigned_abs(),
    }
}

/// Applies the plan in this process; `run` elevates when the driver asks for it.
pub(crate) fn apply(plan: &DrsPlan) -> Result<()> {
    let api = Nvapi::load()?.ok_or(Error::Nvapi {
        action: "find the NVIDIA driver",
        status: NVIDIA_DEVICE_NOT_FOUND,
    })?;
    let session = api.session()?;
    let profile = match &plan.create_profile {
        Some(name) => session.create_profile(name, &plan.exe)?,
        None => session.find(&plan.exe)?.ok_or(Error::Nvapi {
            action: "find the game's profile",
            status: EXECUTABLE_NOT_FOUND,
        })?,
    };
    for &(id, value) in &plan.set {
        session.set_dword(profile, id, value)?;
    }
    for &id in &plan.delete {
        session.delete_setting(profile, id)?;
    }
    if plan.delete_profile && session.profile_info(profile)?.num_of_settings == 0 {
        session.delete_profile(profile)?;
    }
    session.save()
}

// NVAPI status codes (`nvapi_lite_common.h`).
const OK: Status = 0;
const ERROR: Status = -1;
const INVALID_ARGUMENT: Status = -5;
pub(crate) const NVIDIA_DEVICE_NOT_FOUND: Status = -6;
pub(crate) const INVALID_USER_PRIVILEGE: Status = -137;
const SETTING_NOT_FOUND: Status = -160;
const PROFILE_NAME_IN_USE: Status = -164;
pub(crate) const EXECUTABLE_NOT_FOUND: Status = -166;

/// What an NVAPI status means, for error messages.
pub(crate) fn status_text(status: Status) -> &'static str {
    match status {
        NVIDIA_DEVICE_NOT_FOUND => "no NVIDIA graphics driver was found",
        -9 => "this driver does not know the structure version Game Manager uses",
        INVALID_USER_PRIVILEGE => "it needs administrator rights",
        SETTING_NOT_FOUND => "the setting is not in the profile",
        -163 => "the profile was not found",
        PROFILE_NAME_IN_USE => "a profile with that name exists",
        EXECUTABLE_NOT_FOUND => "no profile holds the game's program",
        -167 => "another profile holds the game's program",
        _ => "NVAPI failed",
    }
}

type Status = i32;
type SessionHandle = *mut c_void;
type ProfileHandle = *mut c_void;

const UNICODE_STRING_MAX: usize = 2048;
type UnicodeString = [u16; UNICODE_STRING_MAX];

/// `NVDRS_SETTING_V1`, packed to 4 bytes in nvapi.h. Its two value unions (DWORD, binary of
/// 4 + 4096 bytes, string or QWORD) are 4100 bytes aligned to 4: plain `u32` arrays, whose first
/// element holds a DWORD.
#[repr(C)]
struct Setting {
    version: u32,
    setting_name: UnicodeString,
    setting_id: u32,
    setting_type: u32,
    setting_location: u32,
    is_current_predefined: u32,
    is_predefined_valid: u32,
    predefined_value: [u32; 1025],
    current_value: [u32; 1025],
}

/// `NVDRS_PROFILE_V1`.
#[repr(C)]
struct ProfileInfo {
    version: u32,
    profile_name: UnicodeString,
    gpu_support: u32,
    is_predefined: u32,
    num_of_apps: u32,
    num_of_settings: u32,
}

/// `NVDRS_APPLICATION_V4`.
#[repr(C)]
struct Application {
    version: u32,
    is_predefined: u32,
    app_name: UnicodeString,
    user_friendly_name: UnicodeString,
    launcher: UnicodeString,
    file_in_folder: UnicodeString,
    /// `isMetro`, `isCommandLine` and reserved bits.
    flags: u32,
    command_line: UnicodeString,
}

const fn version(size: usize, version: u32) -> u32 {
    size as u32 | (version << 16)
}

const SETTING_VER: u32 = version(size_of::<Setting>(), 1);
const PROFILE_VER: u32 = version(size_of::<ProfileInfo>(), 1);
const APPLICATION_VER: u32 = version(size_of::<Application>(), 4);
// The sizes nvapi.h gives these structures.
const _: () = assert!(size_of::<Setting>() == 12_320);
const _: () = assert!(size_of::<ProfileInfo>() == 4_116);
const _: () = assert!(size_of::<Application>() == 20_492);

/// `NVDRS_DWORD_TYPE`.
const DWORD_TYPE: u32 = 0;
/// `NVDRS_CURRENT_PROFILE_LOCATION`: the value comes from the profile itself.
const CURRENT_PROFILE_LOCATION: u32 = 0;

impl Setting {
    fn new(id: u32) -> Box<Self> {
        Box::new(Self {
            version: SETTING_VER,
            setting_name: [0; UNICODE_STRING_MAX],
            setting_id: id,
            setting_type: DWORD_TYPE,
            setting_location: 0,
            is_current_predefined: 0,
            is_predefined_valid: 0,
            predefined_value: [0; 1025],
            current_value: [0; 1025],
        })
    }
}

impl ProfileInfo {
    fn new(name: &str) -> Box<Self> {
        Box::new(Self {
            version: PROFILE_VER,
            profile_name: wide(name),
            gpu_support: 0,
            is_predefined: 0,
            num_of_apps: 0,
            num_of_settings: 0,
        })
    }
}

impl Application {
    fn new(exe: &str) -> Box<Self> {
        Box::new(Self {
            version: APPLICATION_VER,
            is_predefined: 0,
            app_name: wide(exe),
            user_friendly_name: [0; UNICODE_STRING_MAX],
            launcher: [0; UNICODE_STRING_MAX],
            file_in_folder: [0; UNICODE_STRING_MAX],
            flags: 0,
            command_line: [0; UNICODE_STRING_MAX],
        })
    }
}

/// `text` as an NVAPI string: UTF-16, null-terminated, at most 2047 units.
fn wide(text: &str) -> UnicodeString {
    let mut string = [0; UNICODE_STRING_MAX];
    for (unit, slot) in text
        .encode_utf16()
        .zip(string.iter_mut().take(UNICODE_STRING_MAX - 1))
    {
        *slot = unit;
    }
    string
}

fn from_wide(string: &UnicodeString) -> String {
    let len = string
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(string.len());
    String::from_utf16_lossy(&string[..len])
}

fn check(status: Status, action: &'static str) -> Result<()> {
    if status == OK {
        Ok(())
    } else {
        Err(Error::Nvapi { action, status })
    }
}

type QueryInterface = unsafe extern "C" fn(u32) -> *const c_void;
type NoArgs = unsafe extern "C" fn() -> Status;
type CreateSession = unsafe extern "C" fn(*mut SessionHandle) -> Status;
type SessionCall = unsafe extern "C" fn(SessionHandle) -> Status;
type FindApplicationByName =
    unsafe extern "C" fn(SessionHandle, *const u16, *mut ProfileHandle, *mut Application) -> Status;
type CreateProfile =
    unsafe extern "C" fn(SessionHandle, *mut ProfileInfo, *mut ProfileHandle) -> Status;
type CreateApplication =
    unsafe extern "C" fn(SessionHandle, ProfileHandle, *mut Application) -> Status;
type GetProfileInfo =
    unsafe extern "C" fn(SessionHandle, ProfileHandle, *mut ProfileInfo) -> Status;
type GetSetting = unsafe extern "C" fn(SessionHandle, ProfileHandle, u32, *mut Setting) -> Status;
type SetSetting = unsafe extern "C" fn(SessionHandle, ProfileHandle, *mut Setting) -> Status;
type ProfileSettingCall = unsafe extern "C" fn(SessionHandle, ProfileHandle, u32) -> Status;
type ProfileCall = unsafe extern "C" fn(SessionHandle, ProfileHandle) -> Status;
type GetDriverVersion = unsafe extern "C" fn(*mut u32, *mut u8) -> Status;

/// `nvapi64.dll`, freed when dropped.
struct Library(HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: the module was loaded by `Nvapi::load`, only this value owns it, and it is
        // freed once, after `Nvapi` unloaded NVAPI.
        let _ = unsafe { FreeLibrary(self.0) };
    }
}

/// Serializes NVAPI initialization, DRS sessions, `NvAPI_Unload`, and `FreeLibrary` across
/// threads so two callers never tear down the DLL under each other.
static NVAPI_LOCK: Mutex<()> = Mutex::new(());

/// Calls `NvAPI_Unload` on drop, before `_library` frees `nvapi64.dll` and `_lock` releases.
struct InitGuard {
    unload: NoArgs,
    // Dropped after `Drop::drop` runs `NvAPI_Unload`, before `_lock` releases.
    _library: Library,
    _lock: MutexGuard<'static, ()>,
}

impl Drop for InitGuard {
    fn drop(&mut self) {
        // SAFETY: NVAPI was initialized before `InitGuard` was created, all sessions borrow
        // `Nvapi` (so they drop first), and `NVAPI_LOCK` serializes all process uses.
        let _ = unsafe { (self.unload)() };
    }
}

/// The NVAPI functions Game Manager uses. NVAPI is unloaded and the library freed when dropped.
struct Nvapi {
    create_session: CreateSession,
    destroy_session: SessionCall,
    load_settings: SessionCall,
    save_settings: SessionCall,
    find_application: FindApplicationByName,
    create_profile: CreateProfile,
    create_application: CreateApplication,
    profile_info: GetProfileInfo,
    get_setting: GetSetting,
    set_setting: SetSetting,
    delete_setting: ProfileSettingCall,
    delete_profile: ProfileCall,
    driver_version: GetDriverVersion,
    // Last, so it unloads NVAPI and frees the library after all borrows end.
    _guard: InitGuard,
}

/// The function `id` from `nvapi_QueryInterface`.
///
/// # Safety
/// `F` must be the `extern "C" fn` type `nvapi.h` gives that function.
unsafe fn function<F: Copy>(query: QueryInterface, id: u32) -> Result<F> {
    // SAFETY: nvapi_QueryInterface takes any id and answers null for one it does not know.
    let pointer = unsafe { query(id) };
    if pointer.is_null() {
        return Err(Error::Nvapi {
            action: "find an NVAPI function",
            status: -3,
        });
    }
    const { assert!(size_of::<F>() == size_of::<*const c_void>()) };
    // SAFETY: the caller guarantees `F` is the function's pointer type, as large as a pointer.
    Ok(unsafe { std::mem::transmute_copy(&pointer) })
}

impl Nvapi {
    /// NVAPI, or `None` without an NVIDIA driver.
    fn load() -> Result<Option<Self>> {
        let lock = NVAPI_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: a constant wide string; the search is limited to System32, where the driver
        // installs the library, so no other folder can supply it.
        let Ok(module) =
            (unsafe { LoadLibraryExW(w!("nvapi64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) })
        else {
            return Ok(None);
        };
        let library = Library(module);
        // SAFETY: a loaded module and a constant export name.
        let Some(query) = (unsafe { GetProcAddress(library.0, s!("nvapi_QueryInterface")) }) else {
            return Ok(None);
        };
        // SAFETY: nvapi_QueryInterface's signature: a function id in, the function's address out.
        let query: QueryInterface = unsafe { std::mem::transmute(query) };
        // SAFETY: NvAPI_Initialize takes nothing and returns a status (0x0150E828).
        let initialize: NoArgs = unsafe { function(query, 0x0150_E828) }?;
        // Resolve `NvAPI_Unload` before initializing so any subsequent lookup failure still
        // unloads NVAPI cleanly via `InitGuard`.
        // SAFETY: NvAPI_Unload takes nothing and returns a status (0xD22BDD7E).
        let unload: NoArgs = unsafe { function(query, 0xD22B_DD7E) }?;
        // SAFETY: the function just found, with its signature; serialized by `NVAPI_LOCK`.
        match unsafe { initialize() } {
            NVIDIA_DEVICE_NOT_FOUND => return Ok(None),
            status => check(status, "start NVAPI")?,
        }
        let guard = InitGuard {
            unload,
            _library: library,
            _lock: lock,
        };
        // SAFETY (each): the type is the one nvapi.h gives the function with this id
        // (nvapi_interface.h).
        Ok(Some(Self {
            // SAFETY: NvAPI_DRS_CreateSession.
            create_session: unsafe { function(query, 0x0694_D52E) }?,
            // SAFETY: NvAPI_DRS_DestroySession.
            destroy_session: unsafe { function(query, 0xDAD9_CFF8) }?,
            // SAFETY: NvAPI_DRS_LoadSettings.
            load_settings: unsafe { function(query, 0x375D_BD6B) }?,
            // SAFETY: NvAPI_DRS_SaveSettings.
            save_settings: unsafe { function(query, 0xFCBC_7E14) }?,
            // SAFETY: NvAPI_DRS_FindApplicationByName.
            find_application: unsafe { function(query, 0xEEE5_66B2) }?,
            // SAFETY: NvAPI_DRS_CreateProfile.
            create_profile: unsafe { function(query, 0xCC17_6068) }?,
            // SAFETY: NvAPI_DRS_CreateApplication.
            create_application: unsafe { function(query, 0x4347_A9DE) }?,
            // SAFETY: NvAPI_DRS_GetProfileInfo.
            profile_info: unsafe { function(query, 0x61CD_6FD6) }?,
            // SAFETY: NvAPI_DRS_GetSetting.
            get_setting: unsafe { function(query, 0x73BF_8338) }?,
            // SAFETY: NvAPI_DRS_SetSetting.
            set_setting: unsafe { function(query, 0x577D_D202) }?,
            // SAFETY: NvAPI_DRS_DeleteProfileSetting.
            delete_setting: unsafe { function(query, 0xE4A2_6362) }?,
            // SAFETY: NvAPI_DRS_DeleteProfile.
            delete_profile: unsafe { function(query, 0x1709_3206) }?,
            // SAFETY: NvAPI_SYS_GetDriverAndBranchVersion.
            driver_version: unsafe { function(query, 0x2926_AAAD) }?,
            _guard: guard,
        }))
    }

    /// A session with the driver's settings loaded.
    fn session(&self) -> Result<Session<'_>> {
        let mut handle: SessionHandle = std::ptr::null_mut();
        // SAFETY: NVAPI is initialized; `handle` is a valid out-pointer.
        let status = unsafe { (self.create_session)(&mut handle) };
        check(status, "open the driver settings")?;
        let session = Session { api: self, handle };
        // SAFETY: a session just created.
        let status = unsafe { (self.load_settings)(session.handle) };
        check(status, "load the driver settings")?;
        Ok(session)
    }
}

/// A DRS session, destroyed when dropped.
struct Session<'a> {
    api: &'a Nvapi,
    handle: SessionHandle,
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        // SAFETY: the session was created by `Nvapi::session` and is destroyed once.
        let _ = unsafe { (self.api.destroy_session)(self.handle) };
    }
}

impl Session<'_> {
    /// The profile that holds `exe`, if any.
    fn find(&self, exe: &str) -> Result<Option<ProfileHandle>> {
        let name = wide(exe);
        let mut profile: ProfileHandle = std::ptr::null_mut();
        let mut application = Application::new("");
        // SAFETY: a live session; `name` is a full NVAPI string; both out-pointers are valid.
        let status = unsafe {
            (self.api.find_application)(self.handle, name.as_ptr(), &mut profile, &mut *application)
        };
        match status {
            EXECUTABLE_NOT_FOUND => Ok(None),
            status => check(status, "find the game's profile").map(|()| Some(profile)),
        }
    }

    fn profile_info(&self, profile: ProfileHandle) -> Result<Box<ProfileInfo>> {
        let mut info = ProfileInfo::new("");
        // SAFETY: a live session, a profile of it, and a valid out-structure with its version.
        let status = unsafe { (self.api.profile_info)(self.handle, profile, &mut *info) };
        check(status, "read the game's profile")?;
        Ok(info)
    }

    fn profile_name(&self, profile: ProfileHandle) -> Result<String> {
        Ok(from_wide(&self.profile_info(profile)?.profile_name))
    }

    fn setting(&self, profile: ProfileHandle, id: u32) -> Result<SettingState> {
        let mut setting = Setting::new(id);
        // SAFETY: a live session, a profile of it, and a valid out-structure with its version.
        let status = unsafe { (self.api.get_setting)(self.handle, profile, id, &mut *setting) };
        if status == SETTING_NOT_FOUND {
            return Ok(SettingState::default());
        }
        check(status, "read a driver setting")?;
        // A DWORD is the union's first 4 bytes.
        let value = setting.current_value[0];
        let user = setting.setting_location == CURRENT_PROFILE_LOCATION
            && setting.is_current_predefined == 0;
        Ok(SettingState {
            value: Some(value),
            user_value: user.then_some(value),
        })
    }

    fn create_profile(&self, name: &str, exe: &str) -> Result<ProfileHandle> {
        let mut profile: ProfileHandle = std::ptr::null_mut();
        // A name in use gets a number: "DXVK Test (Game Manager) 2".
        let mut status = PROFILE_NAME_IN_USE;
        for attempt in 1..10 {
            let name = if attempt == 1 {
                name.to_owned()
            } else {
                format!("{name} {attempt}")
            };
            let mut info = ProfileInfo::new(&name);
            // SAFETY: a live session, a profile description with its version, a valid
            // out-pointer.
            status = unsafe { (self.api.create_profile)(self.handle, &mut *info, &mut profile) };
            if status != PROFILE_NAME_IN_USE {
                break;
            }
        }
        check(status, "create a profile for the game")?;
        let mut application = Application::new(&exe.to_lowercase());
        // SAFETY: a live session, the profile just created, an application with its version.
        let status =
            unsafe { (self.api.create_application)(self.handle, profile, &mut *application) };
        check(status, "add the game's program to its profile")?;
        Ok(profile)
    }

    fn set_dword(&self, profile: ProfileHandle, id: u32, value: u32) -> Result<()> {
        let mut setting = Setting::new(id);
        setting.current_value[0] = value;
        // SAFETY: a live session, a profile of it, and a DWORD setting with its version.
        let status = unsafe { (self.api.set_setting)(self.handle, profile, &mut *setting) };
        check(status, "change a driver setting")
    }

    /// Takes a setting out of the profile; one that is not there is fine.
    fn delete_setting(&self, profile: ProfileHandle, id: u32) -> Result<()> {
        // SAFETY: a live session and a profile of it.
        match unsafe { (self.api.delete_setting)(self.handle, profile, id) } {
            SETTING_NOT_FOUND => Ok(()),
            status => check(status, "restore a driver setting"),
        }
    }

    fn delete_profile(&self, profile: ProfileHandle) -> Result<()> {
        // SAFETY: a live session and a profile of it, not used afterwards.
        let status = unsafe { (self.api.delete_profile)(self.handle, profile) };
        check(status, "delete the game's profile")
    }

    fn save(&self) -> Result<()> {
        // SAFETY: a live session.
        let status = unsafe { (self.api.save_settings)(self.handle) };
        check(status, "save the driver settings")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structures_have_nvapi_sizes() {
        assert_eq!(SETTING_VER, 0x0001_3020);
        assert_eq!(PROFILE_VER, 0x0001_1014);
        assert_eq!(APPLICATION_VER, 0x0004_500C);
        let name = wide("gm-dxvk-test.exe");
        assert_eq!(from_wide(&name), "gm-dxvk-test.exe");
        assert_eq!(from_wide(&wide(&"x".repeat(5000))).len(), 2047);
    }

    #[test]
    fn driver_and_ngx_versions_read_as_nvidia_writes_them() {
        assert_eq!(driver_label(62112), "621.12");
        assert_eq!(driver_label(57186), "571.86");
        assert_eq!(driver_label(57605), "576.05");
        assert_eq!(ngx_label(20_318_480), "310.9.16");
        assert_eq!(ngx_label(134_672), "2.14.16");
    }

    #[test]
    fn values_have_names() {
        assert_eq!(method_label(1), "Prefer layered on DXGI Swapchain");
        assert_eq!(method_label(9), "0x00000009");
        assert_eq!(
            flags_label(0x0008_0004),
            "Allow promoting DXVK to DXGI/DirectFlip"
        );
        assert_eq!(flags_label(0), "None");
        assert_eq!(flags_label(0x0000_0003), "0x00000003");
    }

    fn state(profile: Option<&str>, method: SettingState, flags: SettingState) -> ProfileState {
        ProfileState {
            profile: profile.map(str::to_owned),
            method,
            flags,
        }
    }

    const WANTED: NvidiaChoice = NvidiaChoice {
        present_method: Some(1),
        present_flags: Some(0x0008_0004),
    };

    #[test]
    fn a_game_without_a_profile_gets_one_and_loses_it_again() {
        let none = state(None, SettingState::default(), SettingState::default());
        let (plan, original) = plan_for(&none, WANTED, None);
        assert_eq!(
            plan.create_profile.as_deref(),
            Some("DXVK Test (Game Manager)")
        );
        assert_eq!(
            plan.set,
            [(PRESENT_METHOD, 1), (PRESENT_FLAGS, 0x0008_0004)]
        );
        let original = original.unwrap();
        assert!(original.created_profile);

        // Back to original: our values go, then the profile, when nothing else is in it.
        let ours = SettingState {
            value: Some(1),
            user_value: Some(1),
        };
        let now = state(Some("DXVK Test (Game Manager)"), ours, ours);
        let (plan, kept) = plan_for(&now, NvidiaChoice::default(), Some(&original));
        assert_eq!(plan.delete, [PRESENT_METHOD, PRESENT_FLAGS]);
        assert!(plan.delete_profile && plan.set.is_empty());
        assert_eq!(kept, None);
    }

    #[test]
    fn existing_profiles_get_their_values_back() {
        // NVIDIA's own profile with its value for the method; the user had set the flags.
        let nvidia = SettingState {
            value: Some(2),
            user_value: None,
        };
        let users = SettingState {
            value: Some(8),
            user_value: Some(8),
        };
        let before = state(Some("Tomb Raider: Legend"), nvidia, users);
        let (plan, original) = plan_for(&before, WANTED, None);
        assert_eq!(plan.create_profile, None);
        let original = original.unwrap();
        assert_eq!(
            (original.method, original.flags, original.created_profile),
            (None, Some(8), false)
        );

        // Only the method back: the flags stay chosen and already match the driver, so they are
        // not redundantly rewritten (avoiding an unnecessary UAC prompt).
        let changed = state(
            Some("Tomb Raider: Legend"),
            SettingState {
                value: Some(1),
                user_value: Some(1),
            },
            SettingState {
                value: Some(0x0008_0004),
                user_value: Some(0x0008_0004),
            },
        );
        let flags_only = NvidiaChoice {
            present_method: None,
            present_flags: Some(0x0008_0004),
        };
        let (plan, kept) = plan_for(&changed, flags_only, Some(&original));
        assert_eq!(plan.delete, [PRESENT_METHOD]);
        assert!(plan.set.is_empty());
        assert_eq!(kept.as_ref(), Some(&original));

        // All back: the user's flags value returns, the profile stays.
        let (plan, kept) = plan_for(&changed, NvidiaChoice::default(), Some(&original));
        assert_eq!(plan.delete, [PRESENT_METHOD]);
        assert_eq!(plan.set, [(PRESENT_FLAGS, 8)]);
        assert!(!plan.delete_profile);
        assert_eq!(kept, None);
    }

    #[test]
    fn nothing_changed_means_nothing_to_do() {
        let before = state(Some("X"), SettingState::default(), SettingState::default());
        let (plan, kept) = plan_for(&before, NvidiaChoice::default(), None);
        assert!(plan.is_empty());
        assert_eq!(kept, None);
    }

    #[test]
    fn dxvk_settings_changed_elsewhere_are_detected_and_reapplied() {
        let active = state(
            Some("Tomb Raider: Legend"),
            SettingState {
                value: Some(1),
                user_value: Some(1),
            },
            SettingState {
                value: Some(0x0008_0004),
                user_value: Some(0x0008_0004),
            },
        );
        assert!(active.changed_elsewhere(WANTED).is_empty());
        assert!(active.changed_elsewhere(NvidiaChoice::default()).is_empty());

        let original = NvidiaOriginal {
            profile: "Tomb Raider: Legend".into(),
            created_profile: false,
            method: None,
            flags: None,
        };
        // Re-planning when driver already matches is a no-op (no unnecessary UAC prompt).
        let (noop, kept) = plan_for(&active, WANTED, Some(&original));
        assert!(noop.is_empty());
        assert_eq!(kept.as_ref(), Some(&original));

        // Driver update resets profile back to NVIDIA's predefined Auto + global flags.
        let wiped = state(
            Some("Tomb Raider: Legend"),
            SettingState {
                value: Some(2),
                user_value: None,
            },
            SettingState::default(),
        );
        assert_eq!(
            wiped.changed_elsewhere(WANTED),
            [(PRESENT_METHOD, None), (PRESENT_FLAGS, None)]
        );
        let (reapply, kept) = plan_for(&wiped, WANTED, Some(&original));
        assert_eq!(
            reapply.set,
            [(PRESENT_METHOD, 1), (PRESENT_FLAGS, 0x0008_0004)]
        );
        assert!(reapply.create_profile.is_none());
        assert_eq!(kept.as_ref(), Some(&original));

        // External app changes only Present Method while flags stay active: only method is rewritten.
        let partial = state(
            Some("Tomb Raider: Legend"),
            SettingState {
                value: Some(0),
                user_value: Some(0),
            },
            SettingState {
                value: Some(0x0008_0004),
                user_value: Some(0x0008_0004),
            },
        );
        assert_eq!(
            partial.changed_elsewhere(WANTED),
            [(PRESENT_METHOD, Some(0))]
        );
        let (partial_plan, _) = plan_for(&partial, WANTED, Some(&original));
        assert_eq!(partial_plan.set, [(PRESENT_METHOD, 1)]);

        // External app deletes the profile entirely: re-applying recreates it and marks it ours.
        let deleted = state(None, SettingState::default(), SettingState::default());
        assert_eq!(
            deleted.changed_elsewhere(WANTED),
            [(PRESENT_METHOD, None), (PRESENT_FLAGS, None)]
        );
        let (recreate, kept) = plan_for(&deleted, WANTED, Some(&original));
        assert_eq!(
            recreate.create_profile.as_deref(),
            Some("DXVK Test (Game Manager)")
        );
        let kept = kept.unwrap();
        assert!(kept.created_profile);
        assert_eq!(kept.profile, "DXVK Test (Game Manager)");
    }

    #[test]
    fn plans_travel_as_text() {
        let plan = DrsPlan {
            exe: "gm-dxvk-test.exe".into(),
            create_profile: Some("DXVK Test (Game Manager)".into()),
            set: vec![(PRESENT_METHOD, 1)],
            delete: vec![PRESENT_FLAGS],
            delete_profile: false,
        };
        let encoded = percent_encode(&serde_json::to_string(&plan).unwrap());
        let decoded: DrsPlan = serde_json::from_str(&percent_decode(&encoded).unwrap()).unwrap();
        assert_eq!(decoded, plan);
        assert_eq!(run_encoded("%zz"), ELEVATED_STATUS | 5);
    }

    /// Creates a profile for a made-up program in the real driver settings, sets both values,
    /// reads them back and goes back to original (the profile is deleted). Without administrator
    /// rights the driver may refuse the writes (NVAPI −137): that is the case the UAC path covers.
    #[test]
    #[ignore = "changes the NVIDIA driver settings; run by hand on an NVIDIA PC"]
    fn live_profile_round_trip() {
        let exe = "gm-nvapi-test.exe";
        let name = "Game Manager NVAPI test (Game Manager)";
        let Some(before) = read(exe).unwrap() else {
            return;
        };
        assert_eq!(before.profile, None, "{exe} already has a profile");
        let (first, original) = plan(exe, name, &before, WANTED, None, false);
        match apply(&first) {
            Err(Error::Nvapi {
                status: INVALID_USER_PRIVILEGE,
                ..
            }) => {
                // Nothing was saved: the session is dropped without DRS_SaveSettings.
                assert_eq!(read(exe).unwrap().unwrap().profile, None);
                eprintln!("NVAPI writes need administrator rights here: run this test elevated");
                return;
            }
            other => other.unwrap(),
        }
        let during = read(exe).unwrap().unwrap();
        assert_eq!(during.profile.as_deref(), Some(name));
        assert_eq!(during.method.user_value, Some(1));
        assert_eq!(during.flags.user_value, Some(0x0008_0004));
        let (back, kept) = plan(
            exe,
            name,
            &during,
            NvidiaChoice::default(),
            original.as_ref(),
            false,
        );
        assert_eq!(kept, None);
        apply(&back).unwrap();
        assert_eq!(read(exe).unwrap().unwrap().profile, None);
    }

    fn plan_for(
        state: &ProfileState,
        wanted: NvidiaChoice,
        original: Option<&NvidiaOriginal>,
    ) -> (DrsPlan, Option<NvidiaOriginal>) {
        plan(
            "gm-dxvk-test.exe",
            "DXVK Test (Game Manager)",
            state,
            wanted,
            original,
            false,
        )
    }
}
