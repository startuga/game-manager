//! Who signed a file, when it carries a valid Authenticode signature by a publisher Windows
//! trusts, as the "Digital Signatures" tab of its properties shows: `WinVerifyTrust` with the
//! generic verification policy, then the signing certificate's simple name ("NVIDIA Corporation",
//! its subject's common name). An upscaler DLL Game Manager downloads must be signed by its
//! vendor, as `config/upscalers.json` names it, before it goes into a game: a valid signature by
//! anyone else (a vendor's repository taken over, a certificate stolen from another company) is
//! not enough.
//!
//! No UI, and nothing is fetched from the network: revocation is not checked, so an offline check
//! gives the same answer (with it, an offline PC could keep no download at all).
//!
//! Only a signature embedded in the file counts; a file signed only through a Windows catalog reads
//! as unsigned here, which suits vendor DLLs, all signed in the file.
//!
//! ReShade's files and its add-ons (`reject_broken`) are mostly not signed by a publisher Windows
//! trusts: the Addon and development builds and most add-ons carry no signature, and the No Addons
//! build is signed with ReShade's own self-signed certificate (`CN=ReShade`), which Windows answers
//! with `CERT_E_UNTRUSTEDROOT`. Such a file is refused only when its signature is broken: the file
//! changed after it was signed (`TRUST_E_BAD_DIGEST`), a certificate's own signature doesn't
//! verify, or Windows distrusts the certificate (its Disallowed store). A signature Windows merely
//! doesn't trust (self-signed, expired, an issuer it doesn't know) is worth what none is, since
//! anyone can remove one, so it passes as an unsigned file does.

use crate::{Error, Result};
use std::path::Path;
use windows::Win32::{
    CERT_NAME_SIMPLE_DISPLAY_TYPE, CertGetNameStringW, HANDLE, WINTRUST_DATA, WINTRUST_DATA_0,
    WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_NONE,
    WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
    WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData, WinVerifyTrustEx,
};
use windows::core::{GUID, HSTRING, PCWSTR, PWSTR};

/// `WINTRUST_ACTION_GENERIC_VERIFY_V2` (softpub.h): Authenticode's own policy.
const GENERIC_VERIFY_V2: GUID = GUID::from_u128(0x00aac56b_cd44_11d0_8cc2_00c04fc295ee);
/// `TRUST_E_BAD_DIGEST` (winerror.h): the file changed after it was signed.
const TRUST_E_BAD_DIGEST: i32 = 0x8009_6010_u32 as i32;
/// `TRUST_E_CERT_SIGNATURE` (winerror.h): a certificate's signature doesn't verify (forged).
const TRUST_E_CERT_SIGNATURE: i32 = 0x8009_6004_u32 as i32;
/// `TRUST_E_EXPLICIT_DISTRUST` (winerror.h): the certificate is in Windows' Disallowed store.
const TRUST_E_EXPLICIT_DISTRUST: i32 = 0x800B_0111_u32 as i32;

/// What an offline Authenticode verification (`verify`) found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Verification {
    /// A valid signature by a publisher Windows trusts, with its signer's name when it can be read.
    Trusted(Option<String>),
    /// No signature Windows trusts, and none showing a change either: unsigned, or signed by a
    /// certificate Windows doesn't trust (self-signed, expired, an unknown issuer).
    Untrusted,
    /// A broken signature (`is_broken`), with Windows' answer.
    Broken(i32),
}

/// Whether Windows' answer means the signature itself is broken, not merely untrusted: the file
/// changed after it was signed, a certificate is forged, or Windows distrusts it.
fn is_broken(status: i32) -> bool {
    matches!(
        status,
        TRUST_E_BAD_DIGEST | TRUST_E_CERT_SIGNATURE | TRUST_E_EXPLICIT_DISTRUST
    )
}

/// Checks `file`'s embedded Authenticode signature offline. Blocking: reads the whole file.
pub(crate) fn verify(file: &Path) -> Verification {
    let path = HSTRING::from(file.as_os_str());
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(path.as_ptr()),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE as u32,
        fdwRevocationChecks: WTD_REVOKE_NONE as u32,
        dwUnionChoice: WTD_CHOICE_FILE as u32,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY as u32,
        dwProvFlags: (WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE) as u32,
        ..Default::default()
    };
    let mut action = GENERIC_VERIFY_V2;
    // SAFETY: `data` and the `info` it points to are valid for the call, and `path` (which `info`
    // points to) outlives both calls; no window is passed, as no UI is asked for.
    let status = unsafe { WinVerifyTrustEx(std::ptr::null_mut(), &mut action, &mut data) };
    // Read while the verification's state is kept, before it is closed.
    let outcome = match status {
        0 => Verification::Trusted(signer_name(data.hWVTStateData)),
        status if is_broken(status) => Verification::Broken(status),
        _ => Verification::Untrusted,
    };
    data.dwStateAction = WTD_STATEACTION_CLOSE as u32;
    // SAFETY: the same data, now asking to free the state the first call left in it.
    let _ = unsafe { WinVerifyTrustEx(std::ptr::null_mut(), &mut action, &mut data) };
    outcome
}

/// Refuses `file` when its signature is broken (see the module's doc); a trusted, untrusted or
/// missing signature passes. Blocking: reads the whole file to check its hash.
pub(crate) fn reject_broken(file: &Path) -> Result<()> {
    match verify(file) {
        Verification::Trusted(_) | Verification::Untrusted => Ok(()),
        Verification::Broken(code) => Err(Error::BrokenSignature {
            path: file.to_path_buf(),
            code: code as u32,
        }),
    }
}

/// The name `file`'s signer goes by, when it is validly signed; `None` when it is not, or the
/// name can't be read. Blocking: reads the whole file to check its hash.
pub(crate) fn signer(file: &Path) -> Option<String> {
    match verify(file) {
        Verification::Trusted(name) => name,
        Verification::Untrusted | Verification::Broken(_) => None,
    }
}

/// The first signer's certificate's simple name, from the state a successful verification left.
fn signer_name(state: HANDLE) -> Option<String> {
    // SAFETY: the state the verification left, alive until it is closed after this returns.
    let provider = unsafe { WTHelperProvDataFromStateData(state) };
    if provider.is_null() {
        return None;
    }
    // SAFETY: the provider data above; its first signer, not a countersigner.
    let signer = unsafe { WTHelperGetProvSignerFromChain(provider, 0, false, 0) };
    if signer.is_null() {
        return None;
    }
    // SAFETY: a signer WinTrust filled in, alive with the state.
    let count = unsafe { (*signer).csCertChain };
    // SAFETY: as above.
    let chain = unsafe { (*signer).pasCertChain };
    if count == 0 || chain.is_null() {
        return None;
    }
    // SAFETY: the chain holds `count` (at least one) elements; the first is the signing
    // certificate's.
    let certificate = unsafe { (*chain).pCert };
    if certificate.is_null() {
        return None;
    }
    let mut buffer = [0u16; 256];
    // SAFETY: a certificate context alive with the state; `buffer` holds the characters given.
    let written = unsafe {
        CertGetNameStringW(
            certificate,
            CERT_NAME_SIMPLE_DISPLAY_TYPE as u32,
            0,
            None,
            Some(PWSTR(buffer.as_mut_ptr())),
            buffer.len() as u32,
        )
    } as usize;
    // The count includes the terminating null.
    let name = String::from_utf16_lossy(buffer.get(..written.saturating_sub(1))?);
    (!name.is_empty()).then_some(name)
}

/// Whether `signer` (as `signer` read it) is `expected`, the vendor's name: letter case aside, as
/// an older DLSS DLL is signed by "Nvidia Corporation" and newer ones by "NVIDIA Corporation".
pub(crate) fn is_signer(signer: &str, expected: &str) -> bool {
    signer.trim().eq_ignore_ascii_case(expected.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unsigned_file_has_no_signer() {
        let file = std::env::temp_dir().join(format!("GM-unsigned-{}.dll", std::process::id()));
        std::fs::write(&file, b"MZ not really a DLL").unwrap();
        assert_eq!(signer(&file), None);
        std::fs::remove_file(&file).unwrap();
        assert_eq!(signer(&file), None, "a missing file");
    }

    #[test]
    fn a_signed_file_names_its_signer() {
        // The Visual C++ runtime Game Manager needs carries its own signature by Microsoft.
        let runtime = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join(r"System32\vcruntime140.dll");
        if !runtime.is_file() {
            return;
        }
        let name = signer(&runtime).unwrap();
        assert!(name.starts_with("Microsoft"), "{name}");
        assert!(reject_broken(&runtime).is_ok());

        // A byte changed in the middle of a signed PE breaks its digest: refused.
        let tampered = std::env::temp_dir().join(format!("GM-tampered-{}.dll", std::process::id()));
        let mut bytes = std::fs::read(&runtime).unwrap();
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0xFF;
        std::fs::write(&tampered, &bytes).unwrap();
        assert_eq!(verify(&tampered), Verification::Broken(TRUST_E_BAD_DIGEST));
        assert!(matches!(
            reject_broken(&tampered),
            Err(Error::BrokenSignature { .. })
        ));
        let _ = std::fs::remove_file(&tampered);
    }

    #[test]
    fn only_a_broken_signature_is_refused() {
        let file = std::env::temp_dir().join(format!("GM-no-signature-{}.dll", std::process::id()));
        std::fs::write(&file, b"MZ not really a DLL").unwrap();
        assert_eq!(verify(&file), Verification::Untrusted);
        assert!(reject_broken(&file).is_ok());
        std::fs::remove_file(&file).unwrap();

        // Answers for a signature Windows doesn't trust, though the file is as it was signed.
        const TRUST_E_NOSIGNATURE: i32 = 0x800B_0100_u32 as i32;
        const CERT_E_EXPIRED: i32 = 0x800B_0101_u32 as i32;
        // ReShade's No Addons build, signed with its own self-signed certificate.
        const CERT_E_UNTRUSTEDROOT: i32 = 0x800B_0109_u32 as i32;
        const CERT_E_CHAINING: i32 = 0x800B_010A_u32 as i32;
        for untrusted in [
            TRUST_E_NOSIGNATURE,
            CERT_E_EXPIRED,
            CERT_E_UNTRUSTEDROOT,
            CERT_E_CHAINING,
        ] {
            assert!(!is_broken(untrusted), "0x{:08X}", untrusted as u32);
        }
        for broken in [
            TRUST_E_BAD_DIGEST,
            TRUST_E_CERT_SIGNATURE,
            TRUST_E_EXPLICIT_DISTRUST,
        ] {
            assert!(is_broken(broken), "0x{:08X}", broken as u32);
        }
    }

    #[test]
    fn signers_match_their_vendor_whatever_the_case() {
        assert!(is_signer("Nvidia Corporation", "NVIDIA Corporation"));
        assert!(is_signer("NVIDIA Corporation", "NVIDIA Corporation"));
        assert!(!is_signer("NVIDIA Corporation Ltd", "NVIDIA Corporation"));
        assert!(!is_signer("Intel Corporation", "NVIDIA Corporation"));
    }
}
