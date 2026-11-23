@[CLAUDE.md](./CLAUDE.md)

## Antigravity Notes

- **Crate architecture docs**: [app/CLAUDE.md](./app/CLAUDE.md) and [core/CLAUDE.md](./core/CLAUDE.md) exceed Antigravity's 24 KB per-file rule inline cap, so they are intentionally referenced rather than inlined. Read the relevant file before changing `app/` or `core/` architecture, and keep it plus module `//!` doc comments current.
- **Agent build target**: Always pass `--target-dir target/agent` (or `CARGO_TARGET_DIR=target/agent`) for `cargo check`, `cargo build`, `cargo clippy`, and `cargo test`. Never overwrite the user's live `target/release/app.exe` unless explicitly asked.
- **Live UI verification (`check-app` skill)**: Registered automatically from `.claude/skills` via `.agents/skills.json`. Inspect `Save-GmScreen` and `Save-GmDrawing` PNGs directly with `read_file`.
- **Terminal sandbox**: `cargo check --all-targets --target-dir target/agent` and `cargo build -p app --target-dir target/agent` run inside the sandbox. `cargo fmt`, `cargo clippy`, and full `cargo test` (the `gm-core` tests that need `mklink /J`, HKCU registry writes, or `CARGO_MANIFEST_DIR` canonicalization) hit `os error 5` in the sandbox and require host execution.
- **Dev toolchain & MCP**: `rg`, `fd`, `cargo nextest`, `cargo audit`, `cargo bloat`, and `gh` are installed locally. When the `rust-analyzer` MCP server is active, prefer its semantic tools (`rust_analyzer_set_workspace`, `hover`, `definition`, `references`, `symbols`, `diagnostics`) over raw text grep for cross-crate Rust navigation, and use `context7` for up-to-date crate docs.
- **Git hygiene**: Do not commit, amend, or push unless explicitly asked.
