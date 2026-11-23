# `app/` Rules

Read [app/CLAUDE.md](./CLAUDE.md) and each edited file's leading `//!` doc comment before modifying code under `app/` (`app/CLAUDE.md` is >24 KB, so it is read on demand rather than inlined).

- **Pure Direct2D + DirectWrite + DirectComposition**: No GDI, no child windows, no WinUI/XAML, no WebView.
- **Responsive UI thread**: Never run disk, registry, process, or network work synchronously on the UI thread; dispatch background work with generation/staleness guards (`AsyncMap` / `AsyncSlot` in `app/src/async_cache.rs`).
- **Scaling & accessibility**: Keep layout crisp at 100%–225% DPI (`HIGH_QUALITY_CUBIC` covers in rounded layers), keep UI Automation names/roles accurate, and preserve keyboard + gamepad navigation and Escape priority.
- **Keep docs current**: Update `app/CLAUDE.md` and affected `//!` doc comments whenever modules, dialogs, keybindings, `Message` layout, or rendering/caching behavior change.
