//! Windows security for mod files: who Game Manager runs as, and access rights added to a file
//! or folder. ReShade needs both, as its own setup does:
//!
//! - In a protected game folder (`C:\Program Files`) the files ReShade saves (`ReShade.ini`, its
//!   preset and log) are created by the copy running as administrator, so they would be read-only
//!   for the user; they are given to the user who started Game Manager. That user's SID is read
//!   here before elevating and travels with the work, as the elevated copy may run as another
//!   account.
//! - ReShade's shared Vulkan layer folder is opened to ALL APPLICATION PACKAGES, so Store and Xbox
//!   games can load the layer.
//!
//! **Who made a file** (`owner_is_admin`): work done as administrator trusts a file, folder or
//! junction only when its owner is Administrators, SYSTEM or TrustedInstaller. A standard user
//! owns what they create, so this tells apart what they could have put in place (a folder in
//! `%ProgramData%`, a junction) from what an administrator or Windows made. The owner read is the
//! path's own: a junction or symbolic link is opened, not followed. Handle-based DACL helpers
//! (`grant_with_backup`, `reject_link_handle`) reject symlink and mount-point reparse tags while
//! still allowing non-link reparse points such as CompactOS/WOF and OneDrive cloud files.

use crate::elevate::OwnedHandle;
use crate::{Error, Result};
use std::fs;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows::Win32::Foundation::{ERROR_REPARSE_POINT_ENCOUNTERED, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSidToSidW, EXPLICIT_ACCESS_W, GRANT_ACCESS,
    GetSecurityInfo, SE_FILE_OBJECT, SetEntriesInAclW, SetSecurityInfo, TRUSTEE_IS_SID,
    TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows::Win32::Security::{
    ACE_FLAGS, ACL, DACL_SECURITY_INFORMATION, GetTokenInformation, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SUB_CONTAINERS_AND_OBJECTS_INHERIT, TOKEN_ELEVATION, TOKEN_QUERY,
    TOKEN_USER, TokenElevation, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_EXECUTE,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FileAttributeTagInfo, GetFileInformationByHandleEx,
    READ_CONTROL, WRITE_DAC,
};
use windows::Win32::System::SystemServices::{IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{HSTRING, PWSTR, WIN32_ERROR};

/// Read, write, execute and delete: the "Modify" permission.
pub(crate) const MODIFY: u32 =
    FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0 | FILE_GENERIC_EXECUTE.0 | DELETE.0;
/// "Read & execute".
pub(crate) const READ_EXECUTE: u32 = FILE_GENERIC_READ.0 | FILE_GENERIC_EXECUTE.0;
/// ALL APPLICATION PACKAGES, the group of every Store app.
pub(crate) const ALL_APPLICATION_PACKAGES: &str = "S-1-15-2-1";
/// The owners of what an administrator or Windows made: Administrators, SYSTEM and
/// TrustedInstaller.
const ADMIN_OWNERS: [&str; 3] = [
    "S-1-5-32-544",
    "S-1-5-18",
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
];

/// The SID of the user this process runs as ("S-1-5-21-…").
pub(crate) fn current_user_sid() -> Result<String> {
    const WHAT: &str = "the user's account";
    let token = process_token()?;
    let mut size = 0u32;
    // SAFETY: asks only for the size; `size` is a valid out-pointer. It fails by design.
    let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut size) };
    // u64 storage keeps the TOKEN_USER at the start of the buffer aligned and large enough.
    let min_words = size_of::<TOKEN_USER>().div_ceil(8);
    let mut buffer = vec![0u64; (size as usize).div_ceil(8).max(min_words)];
    // SAFETY: `buffer` holds at least `size` bytes, and `size` is a valid out-pointer.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size,
            &mut size,
        )
    }
    .map_err(Error::windows(WHAT))?;
    // SAFETY: the call wrote a TOKEN_USER at the start of the aligned buffer, which outlives
    // this borrow.
    let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    // SAFETY: the SID points into `buffer`, alive for the call.
    unsafe { sid_text(user.User.Sid, WHAT) }
}

/// `sid` as text ("S-1-5-…"); `what` names whose it is in an error.
///
/// # Safety
/// `sid` must point to a valid SID for the call.
unsafe fn sid_text(sid: PSID, what: &str) -> Result<String> {
    let mut text = PWSTR::null();
    // SAFETY: the caller keeps `sid` valid; `text` is a valid out-pointer.
    unsafe { ConvertSidToStringSidW(sid, &mut text) }.map_err(Error::windows(what))?;
    let owner = Local(HLOCAL(text.0.cast()));
    // SAFETY: a null-terminated string from ConvertSidToStringSidW, freed by `owner` afterwards.
    let sid = unsafe { text.to_string() };
    drop(owner);
    sid.map_err(|_| Error::UnreadableText {
        what: format!("the SID of {what}"),
    })
}

/// Whether `path` itself (a junction or symbolic link is not followed) is owned by
/// Administrators, SYSTEM or TrustedInstaller (see the module's doc). An error when it can't be
/// opened.
pub(crate) fn owner_is_admin(path: &Path) -> Result<bool> {
    let file = fs::OpenOptions::new()
        .access_mode(READ_CONTROL.0)
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0)
        .open(path)
        .map_err(Error::io(path))?;
    let mut owner = PSID::default();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `file` is open with READ_CONTROL and outlives the call; the out-pointers are
    // valid; `owner` points into `descriptor`, freed by `_descriptor` after its last use below.
    let code = unsafe {
        GetSecurityInfo(
            HANDLE(file.as_raw_handle()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut descriptor),
        )
    };
    let _descriptor = Local(HLOCAL(descriptor.0));
    code.ok()
        .map_err(Error::windows(format!("the owner of {}", path.display())))?;
    // SAFETY: `owner` points into the descriptor, alive until `_descriptor` drops.
    let owner = unsafe { sid_text(owner, "the owner") }?;
    Ok(ADMIN_OWNERS.contains(&owner.as_str()))
}

/// Whether this process runs as administrator (elevated).
pub(crate) fn is_elevated() -> bool {
    let Ok(token) = process_token() else {
        return false;
    };
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = 0u32;
    // SAFETY: `elevation` is a TOKEN_ELEVATION of the size passed; both pointers are valid.
    let read = unsafe {
        GetTokenInformation(
            token.0,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
    };
    read.is_ok() && elevation.TokenIsElevated != 0
}

fn process_token() -> Result<OwnedHandle> {
    let mut token = HANDLE::default();
    // SAFETY: the pseudo-handle of this process needs no closing.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: `token` is a valid out-pointer; the handle is owned by the returned value.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }
        .map_err(Error::windows("this process's account"))?;
    Ok(OwnedHandle(token))
}

/// A file's previous DACL, kept in memory so a failed mod operation can restore it.
pub(crate) struct DaclBackup {
    /// Points into `_descriptor`, or null when the file had a NULL DACL.
    dacl: *mut ACL,
    _descriptor: Local,
}

/// Refuses an already-open handle when it is a symbolic link or NTFS mount point (junction),
/// returning its Win32 file attributes otherwise. Benign non-link reparse points such as
/// CompactOS/WOF (`IO_REPARSE_TAG_WOF`) or OneDrive cloud files are allowed.
pub(crate) fn reject_link_handle(file: &fs::File, path: &Path) -> Result<u32> {
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: `file` is an open handle and `info` is a properly sized `FILE_ATTRIBUTE_TAG_INFO`.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileAttributeTagInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    }
    .map_err(Error::windows(format!(
        "the attributes of {}",
        path.display()
    )))?;
    let is_reparse = info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0;
    let is_link_tag =
        info.ReparseTag == IO_REPARSE_TAG_SYMLINK || info.ReparseTag == IO_REPARSE_TAG_MOUNT_POINT;
    if is_reparse && is_link_tag {
        return Err(Error::io(path)(io::Error::from_raw_os_error(
            ERROR_REPARSE_POINT_ENCOUNTERED.0 as i32,
        )));
    }
    Ok(info.FileAttributes)
}

/// Adds an entry granting `rights` to `sid` on `path` (a file, or a folder whose files and
/// subfolders inherit it), keeping the entries already there. Opens the target once without
/// following reparse points and modifies the DACL on that handle to prevent symlink TOCTOU swaps.
pub(crate) fn grant(path: &Path, sid: &str, rights: u32) -> Result<()> {
    grant_with_backup(path, sid, rights).map(|_| ())
}

/// Like `grant`, returning the target's previous DACL so a rollback can restore it with
/// `restore_dacl`.
pub(crate) fn grant_with_backup(path: &Path, sid: &str, rights: u32) -> Result<DaclBackup> {
    let context = || format!("the permissions of {}", path.display());
    let check = |code: WIN32_ERROR| code.ok().map_err(Error::windows(context()));
    let file = fs::OpenOptions::new()
        .access_mode((READ_CONTROL | WRITE_DAC).0)
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0)
        .open(path)
        .map_err(Error::io(path))?;
    let attributes = reject_link_handle(&file, path)?;

    let mut sid_ptr = PSID::default();
    // SAFETY: `HSTRING` is null-terminated; `sid_ptr` is a valid out-pointer, freed by `_sid`.
    unsafe { ConvertStringSidToSidW(&HSTRING::from(sid), &mut sid_ptr) }
        .map_err(Error::windows(context()))?;
    let _sid = Local(HLOCAL(sid_ptr.0));

    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `file` is open with READ_CONTROL | WRITE_DAC and outlives the call; `dacl` points
    // into `descriptor`, owned by `backup` below until dropped.
    let code = unsafe {
        GetSecurityInfo(
            HANDLE(file.as_raw_handle()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut dacl),
            None,
            Some(&mut descriptor),
        )
    };
    let backup = DaclBackup {
        dacl,
        _descriptor: Local(HLOCAL(descriptor.0)),
    };
    check(code)?;

    let inheritance = if attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
        SUB_CONTAINERS_AND_OBJECTS_INHERIT
    } else {
        ACE_FLAGS(0)
    };
    let entry = EXPLICIT_ACCESS_W {
        grfAccessPermissions: rights,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: inheritance,
        Trustee: TRUSTEE_W {
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: PWSTR(sid_ptr.0.cast()),
            ..Default::default()
        },
    };
    let mut new_dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY: a list of one entry, `entry`, which names the live SID; `backup.dacl` is the file's
    // list, alive with `backup._descriptor`; `new_dacl` is a valid out-pointer, freed by
    // `_new_dacl`.
    let code = unsafe {
        SetEntriesInAclW(
            Some(&[entry]),
            (!backup.dacl.is_null()).then_some(backup.dacl.cast_const()),
            &mut new_dacl,
        )
    };
    let _new_dacl = Local(HLOCAL(new_dacl.cast()));
    check(code)?;
    // SAFETY: `file` is open with WRITE_DAC and `new_dacl` is valid until `_new_dacl` drops.
    let code = unsafe {
        SetSecurityInfo(
            HANDLE(file.as_raw_handle()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(new_dacl.cast_const()),
            None,
        )
    };
    check(code)?;
    Ok(backup)
}

/// Restores a DACL previously captured by `grant_with_backup` on `path`, without following
/// reparse points.
pub(crate) fn restore_dacl(path: &Path, backup: &DaclBackup) -> Result<()> {
    let context = || format!("restoring permissions of {}", path.display());
    let file = fs::OpenOptions::new()
        .access_mode((READ_CONTROL | WRITE_DAC).0)
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0)
        .open(path)
        .map_err(Error::io(path))?;
    let _ = reject_link_handle(&file, path)?;
    let dacl = (!backup.dacl.is_null()).then_some(backup.dacl.cast_const());
    // SAFETY: `file` is open with WRITE_DAC; `backup.dacl`, if non-null, points into the live
    // security descriptor owned by `backup`.
    let code = unsafe {
        SetSecurityInfo(
            HANDLE(file.as_raw_handle()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            dacl,
            None,
        )
    };
    code.ok().map_err(Error::windows(context()))
}

/// Memory Windows allocated with `LocalAlloc` (a SID, security descriptor, access list or
/// string), freed when dropped.
struct Local(HLOCAL);

impl Drop for Local {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: the pointer came from a Windows call that allocates with LocalAlloc, only
            // this value owns it, and it is freed once.
            unsafe { LocalFree(Some(self.0)) };
        }
    }
}

/// Makes `link` a junction to `target`, as a standard user may, for tests.
#[cfg(test)]
pub(crate) fn junction(link: &Path, target: &Path) {
    let made = std::process::Command::new("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(link)
        .arg(target)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn grants_a_user_rights_on_a_file() {
        let sid = current_user_sid().unwrap();
        assert!(sid.starts_with("S-1-5-"), "{sid}");
        let dir = std::env::temp_dir().join(format!("GM-Security-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ReShade.ini");
        fs::write(&file, b"").unwrap();

        let backup = grant_with_backup(&file, ALL_APPLICATION_PACKAGES, READ_EXECUTE).unwrap();
        grant(&file, &sid, MODIFY).unwrap();
        // icacls lists the new entries: ALL APPLICATION PACKAGES' by name.
        let listing = Command::new("icacls").arg(&file).output().unwrap();
        let listing = String::from_utf8_lossy(&listing.stdout).to_ascii_uppercase();
        assert!(listing.contains("APPLICATION PACKAGE"), "{listing}");
        // Restoring the saved DACL removes the granted explicit ACEs.
        restore_dacl(&file, &backup).unwrap();
        let restored = Command::new("icacls").arg(&file).output().unwrap();
        let restored = String::from_utf8_lossy(&restored.stdout).to_ascii_uppercase();
        assert!(!restored.contains("APPLICATION PACKAGE"), "{restored}");
        assert!(grant(&dir.join("missing"), &sid, MODIFY).is_err());
        assert!(grant(&file, "not a SID", MODIFY).is_err());
        // A junction must be refused rather than having its target's DACL modified.
        let target = dir.join("target");
        fs::create_dir(&target).unwrap();
        let link = dir.join("link");
        junction(&link, &target);
        let err = grant(&link, &sid, MODIFY).unwrap_err();
        assert!(
            matches!(
                err,
                Error::Io { ref source, .. }
                    if source.raw_os_error() == Some(ERROR_REPARSE_POINT_ENCOUNTERED.0 as i32)
            ),
            "{err}"
        );
        fs::remove_dir(&link).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn owners_are_read_from_the_path_itself() {
        let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        // Windows' own folder and programs: TrustedInstaller.
        assert!(owner_is_admin(&system).unwrap());
        assert!(owner_is_admin(&system.join(r"System32\hostname.exe")).unwrap());

        let dir = std::env::temp_dir().join(format!("GM-Owner-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // A junction to Windows' folder is the user's, whatever it leads to.
        let link = dir.join("link");
        junction(&link, &system);
        // Run as administrator, what the test makes is Administrators'.
        let by_user = !is_elevated();
        assert_eq!(owner_is_admin(&link).unwrap(), !by_user);
        assert_eq!(owner_is_admin(&dir).unwrap(), !by_user);
        assert!(owner_is_admin(&dir.join("missing")).is_err());
        fs::remove_dir(&link).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }
}
