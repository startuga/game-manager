# Game Manager Dev Harness (Antigravity Plugin)

Workspace-scoped Antigravity plugin providing deterministic guardrails, skills, specialist subagents, a typed UI Automation MCP server + side-pane visual-diff MCP App, and a parallel pre-release audit workflow.

## Contents

- **Skills (`skills/`)**:
  - `verify-and-release`: full fmt → clippy → test/nextest → audit → bloat → live `gm.ps1` smoke verification checklist.
  - `rust-win32-safety`: `// SAFETY:` single-op blocks, RAII handles, DACL/junction/symlink checks, and `elevate` SHA-256 vetting.
- **Specialist Subagents (`agents/`)**:
  - `unsafe-win32-auditor`: read-only Win32/FFI/unsafe/security auditor.
  - `doc-sync-reviewer`: cross-checks `git diff` against `CLAUDE.md`, `app/CLAUDE.md`, `core/CLAUDE.md`, and `//!` headers.
  - `ui-pixel-verifier`: builds `target/agent`, runs `gm.ps1` / UIA tools, checks rendered pixels and `%APPDATA%` diff.
- **MCP Server + MCP App (`mcp_config.json`, `mcp/server.mjs`, `mcp/ui/inspector.html`)**:
  - Server `uia` (namespaced `game-manager-dev_uia`): typed tools wrapping `gm.ps1` (`gm_status`, `gm_start`, `gm_stop`, `gm_tree`, `gm_select_game`, `gm_capture`, `gm_settings_diff`) plus `gm_open_inspector` opening a side-pane pixel-diff & UIA inspector (`ui://game-manager/inspector.html`).
- **Saved Workflow (`workflows/pre_release_audit.py`)**:
  - Runs 4 parallel review agents (`unsafe/Win32`, `concurrency/state`, `UI/Direct2D/DPI`, `docs/tests`) via `run_workflow` and aggregates a ranked report.

*(Always-on workspace guardrails — `guard-user-window`, `rustfmt-edited`, `session-context`, and `stop-verify` — live in `.agents/hooks.json` so they remain active even if this plugin is toggled off.)*
