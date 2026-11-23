# `core/` (`gm-core`) Rules

Read [core/CLAUDE.md](./CLAUDE.md) and each edited file's leading `//!` doc comment before modifying code under `core/` (`core/CLAUDE.md` is >24 KB, so it is read on demand rather than inlined).

- **Zero UI code**: `gm-core` owns scanners, launching, configuration, graphics/PC detection, mods, save backups, and Win32/NVAPI integration only.
- **Zero hardcoded game data in Rust**: Per-game knowledge belongs in `config/*.json` (matched by binaries, never store IDs) or live open sources (PCGamingWiki, Nexus Mods, SteamGridDB, GitHub).
- **Safety & errors**: One `unsafe` operation per block with a `// SAFETY:` comment; RAII owners for all Win32 handles; no `unwrap()`/`expect()` in library code; add dedicated `gm_core::Error` variants when callers need to distinguish a failure mode.
- **Keep docs current**: Update `core/CLAUDE.md` and affected `//!` doc comments whenever modules, persisted files, error variants, or security invariants change.
