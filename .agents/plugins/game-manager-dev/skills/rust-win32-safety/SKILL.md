---
name: rust-win32-safety
description: >-
  Safety, FFI, Win32 handle RAII, DACL/junction/symlink, and elevated-helper security checklist
  for Game Manager. Use whenever writing or reviewing unsafe blocks, Win32/NVAPI calls, file
  system mutations, archive extraction, or elevated `--*-ops` code in core/ or app/.
---

# Rust & Win32 Safety Checklist (Game Manager)

Use this checklist whenever editing or auditing `unsafe`, Win32/Direct2D/NVAPI FFI, file/archive
operations, or elevated helper paths.

## 1. `unsafe` Discipline (`[workspace.lints]`)
- **Exactly one `unsafe` operation per `unsafe { ... }` block** (`multiple_unsafe_ops_per_block`).
- **Every block needs a `// SAFETY:` comment** stating the exact invariants upheld by the caller
  (`undocumented_unsafe_blocks` is denied).
- **Zero `unwrap()` / `expect()` / `todo!()` / `dbg!()`** in non-test library or app code.

## 2. Win32 Handles, COM & DLL Loading
- Wrap raw Win32 handles (`HANDLE`, `HMODULE`, `HKEY`, `HICON`, `SC_HANDLE`, `HGLOBAL`) in RAII
  `Drop` owners immediately upon acquisition so early `?` returns never leak.
- Load system DLLs (`nvapi64.dll`, `mscms.dll`, `dxva2.dll`, etc.) with
  `LOAD_LIBRARY_SEARCH_SYSTEM32` — never plain `LoadLibraryW` (DLL hijacking risk).
- Verify struct sizes and `dwSize` / `version` headers (e.g., NVAPI `NVDRS_*_VER`, `DISPLAYCONFIG_*`,
  `DEVMODEW`) with compile-time or unit-test assertions.
- Validate buffer lengths, stride/pitch overflow (`checked_mul`), and UTF-16 NUL termination before
  handing slices to Win32 or Direct2D.

## 3. Filesystem, Junctions, Archives & Elevation
- **Never trust symlinks/junctions**: check symlink/mount-point reparse tags
  (`security::reject_link_handle`, allowing CompactOS/OneDrive non-link reparse points) or
  `file_type().is_symlink()` before recursive copy, delete, zip, or restore. Remember: junctions
  inside a saves folder are skipped & excluded from 7-Zip (`save_backups.rs`), whereas a saves
  folder that is *itself* a junction is refused on restore.
- **DACL preservation**: when temporarily opening ACLs (`security::grant_with_backup`), open with
  `READ_CONTROL | WRITE_DAC | FILE_FLAG_OPEN_REPARSE_POINT` and restore the original DACL on
  failure rollback.
- **Elevated `--*-ops` vetting (`elevate.rs`, `mods/mod.rs`, `reshade_layer.rs`)**:
  - Verify every target path is a full local path without NTFS `:` streams, outside the Windows
    directory (`GetWindowsDirectoryW` + `GetLongPathNameW`, failing closed if unreadable), and
    traverses no user-made junction.
  - Re-verify SHA-256 (`SourceHashes`) of every file copied from user-writable `%LOCALAPPDATA%`
    after UAC elevation so TOCTOU swaps fail with `ERROR_DATA_CHECKSUM_ERROR` and roll back.
- **Cross-process JSON persistence**: acquire `json_file::lock` (session-scoped Windows named mutex
  under `Local\` keyed by canonical path, leaving no `.lock` files on disk) and write atomically
  via temp file + rename (`whole_file.rs`).

## 4. Typed Errors
- When callers or UI need to distinguish a failure mode (e.g., `UnsafeBackupFolder`,
  `SymlinkBackupFolder`, `BrokenSignature`), add a dedicated `gm_core::Error` variant rather than
  overloading a generic variant.
