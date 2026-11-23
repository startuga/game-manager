---
name: verify-and-release
description: >-
  Canonical build, lint, test, security audit, binary-size check, and live release smoke-test
  runbook for Game Manager. Use before finishing any Rust code change, preparing a release build,
  or checking regressions in target/agent.
---

# Verify & Release Runbook (Game Manager)

Always build and test into `target/agent` (`--target-dir target/agent`) so the user's live
`target/release/app.exe` is never touched.

## 1. Fast Static Checks

```powershell
cargo fmt --check
cargo clippy --all-targets --target-dir target/agent -- -D warnings
```

- Expect **0 warnings** and **0 errors**.
- Inside Antigravity's terminal sandbox, `cargo fmt` and `cargo clippy` may fail with `os error 5`
  on `CARGO_MANIFEST_DIR`; rerun on the host when that occurs.

## 2. Unit Tests

- Fast inner loop for `app` (runs cleanly inside the sandbox too):
  ```powershell
  cargo nextest run -p app --target-dir target/agent
  ```
- Full workspace suite (13 `gm-core` tests need `mklink /J`, HKCU writes, or path canonicalization
  and require host execution):
  ```powershell
  cargo test --target-dir target/agent
  ```

## 3. Supply-Chain & Binary-Size Checks (Pre-Release)

```powershell
cmd /c "cargo audit"
cargo build -p app --release --target-dir target/agent
(Get-Item target\agent\release\app.exe).Length / 1MB
cargo bloat -p app --release --target-dir target/agent --crates -n 15
```

- Confirm **0 security advisories** in `Cargo.lock`.
- Compare `app.exe` size against the `4.08 MB` baseline in `CLAUDE.md`.

## 4. Live Window Smoke Test

Use the `check-app` skill (`.claude/skills/check-app/scripts/gm.ps1`) or the `game-manager-dev_uia`
MCP server tools (`gm_settings_diff`, `gm_start`, `gm_tree`, `gm_capture`, `gm_stop`):

1. Back up `%APPDATA%\Game Manager` first (`Backup-GmSettings` and `settings-real.sh backup`).
2. Start only `target\agent\debug\app.exe` (or `target\agent\release\app.exe` with
   `GAME_MANAGER_CAPTURE` set).
3. Verify the window renders cleanly (`Save-GmScreen` / `Save-GmDrawing` inspected via `read_file`),
   responds to `WM_CLOSE` promptly, and leaves `crash.log` absent.
4. Compare `%APPDATA%\Game Manager` before/after and confirm only expected changes (or none) occurred.

## 5. Doc Sync Gate

Before concluding, verify that any changed behavior, modules, persisted files, error variants, or UI shortcuts are reflected in:
- Leading `//!` doc comments of modified `.rs` files
- `CLAUDE.md`, `app/CLAUDE.md`, and `core/CLAUDE.md`
