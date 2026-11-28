//! Guard ensuring the window crate (`app`) never calls GDI (`app/CLAUDE.md`).
//!
//! Leaving `Win32_Graphics_Gdi` out of `app/Cargo.toml` alone does not stop a GDI call from
//! building, because `gm-core` enables that feature on the same `windows` crate and Cargo builds
//! it once with the union of workspace features. This integration test checks both
//! `app/Cargo.toml` and every Rust file under `app/src` for `Gdi` module references and `gdi32`
//! FFI links.

use std::path::PathBuf;

/// Fails if `app/Cargo.toml` enables `Win32_Graphics_Gdi` or if any file under `app/src`
/// references the `Gdi` module identifier or `gdi32` (any case).
#[test]
fn the_window_calls_no_gdi() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut found = Vec::new();

    // Check `app/Cargo.toml` too so the feature isn't quietly re-enabled.
    let cargo_toml = manifest_dir.join("Cargo.toml");
    let feature = ["Win32_Graphics_", "Gdi"].concat();
    for (number, line) in std::fs::read_to_string(&cargo_toml)
        .unwrap()
        .lines()
        .enumerate()
    {
        let code = line.split('#').next().unwrap_or_default();
        if code.contains(&feature) {
            found.push(format!(
                "{}:{}: {}",
                cargo_toml.display(),
                number + 1,
                line.trim()
            ));
        }
    }

    let mut folders = vec![manifest_dir.join("src")];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            if path.extension().is_none_or(|extension| extension != "rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path).unwrap();
            let lines: Vec<&str> = source.lines().collect();
            for number in rust_gdi_lines(&source) {
                found.push(format!(
                    "{}:{}: {}",
                    path.display(),
                    number,
                    lines.get(number - 1).copied().unwrap_or_default().trim()
                ));
            }
        }
    }
    assert!(
        found.is_empty(),
        "the window is drawn with Direct2D only, and calls no GDI:\n{}",
        found.join("\n")
    );

    // Self-check the scanner's comment, string, identifier-boundary and FFI rules, and a
    // non-ASCII char literal (2 bytes) right before `'"'`, which must not open a string.
    let gdi_mod = ["G", "di"].concat();
    let gdi_dll = ["gdi", "32"].concat();
    assert_eq!(
        rust_gdi_lines(&format!(
            "// Win32::Graphics::{gdi_mod} and {gdi_dll}\n\
             /* nested /* {gdi_mod} */ {gdi_dll} */\n\
             let msg = \"No {gdi_mod} in UI text\";\n\
             struct NotA{gdi_mod}Call;\n\
             let quote = '\"';\n\
             let url = \"https://example.com\"; use windows::Win32::Graphics::{gdi_mod};\n\
             use windows::Win32::Graphics::{{Dwm, {gdi_mod}}};\n\
             #[link(name = \"{gdi_dll}\")]\n\
             let raw = r#\"{}.dll\"#;\n\
             let pair = ['é','\"'];\n\
             use windows::Win32::Graphics::{gdi_mod};\n",
            gdi_dll.to_ascii_uppercase()
        )),
        vec![6, 7, 8, 9, 11]
    );
}

/// 1-based line numbers in Rust `source` that reference the `Gdi` module identifier outside
/// comments/strings or `gdi32` (any case, including FFI link attributes and string literals).
fn rust_gdi_lines(source: &str) -> Vec<usize> {
    let gdi_ident = ["G", "di"].concat();
    let gdi_dll = ["gdi", "32"].concat();
    let bytes = source.as_bytes();
    let mut lines = Vec::new();
    let mut push_line = |line: usize| {
        if lines.last() != Some(&line) {
            lines.push(line);
        }
    };
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let has_dll = |slice: &[u8]| {
        slice
            .windows(gdi_dll.len())
            .any(|w| w.eq_ignore_ascii_case(gdi_dll.as_bytes()))
    };

    let mut i = 0;
    let mut line = 1usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => {
                line += 1;
                i += 1;
            }
            // Line comment: skip to end of line.
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            // Block comment (supports Rust's nested `/* ... */`).
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                let mut depth = 1usize;
                while i < bytes.len() && depth > 0 {
                    if bytes[i] == b'\n' {
                        line += 1;
                        i += 1;
                    } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                        depth += 1;
                        i += 2;
                    } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            // Normal string literal: ignore `Gdi` in text, still flag `gdi32`.
            b'"' => {
                let start_line = line;
                i += 1;
                let content_start = i;
                while i < bytes.len() {
                    match bytes[i] {
                        b'\\' => {
                            if bytes.get(i + 1) == Some(&b'\n') {
                                line += 1;
                            }
                            i = (i + 2).min(bytes.len());
                        }
                        b'"' => {
                            if has_dll(&bytes[content_start..i]) {
                                push_line(start_line);
                            }
                            i += 1;
                            break;
                        }
                        b'\n' => {
                            line += 1;
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
            }
            // Char literal (`'"'`, `'/'`, `'\''`, `'\u{...}'`, `'é'`), without consuming lifetimes.
            b'\'' => {
                if bytes.get(i + 1) == Some(&b'\\') {
                    i = (i + 3).min(bytes.len());
                    while i < bytes.len() && bytes[i] != b'\'' && bytes[i] != b'\n' {
                        i += 1;
                    }
                    if bytes.get(i) == Some(&b'\'') {
                        i += 1;
                    }
                } else if let Some(c) = source[i + 1..].chars().next()
                    && c != '\''
                    && c != '\n'
                    && bytes.get(i + 1 + c.len_utf8()) == Some(&b'\'')
                {
                    i += 2 + c.len_utf8();
                } else {
                    i += 1;
                }
            }
            // Raw string (`r"..."`, `r#"..."#`, `br#"..."#`, `cr#"..."#`) or identifier.
            b if is_ident(b) => {
                let raw_r = match b {
                    b'r' => Some(i),
                    b'b' | b'c' if bytes.get(i + 1) == Some(&b'r') => Some(i + 1),
                    _ => None,
                };
                if let Some(r_pos) = raw_r {
                    let mut j = r_pos + 1;
                    while bytes.get(j) == Some(&b'#') {
                        j += 1;
                    }
                    if bytes.get(j) == Some(&b'"') {
                        let hashes = j - (r_pos + 1);
                        let start_line = line;
                        i = j + 1;
                        let content_start = i;
                        while i < bytes.len() {
                            if bytes[i] == b'\n' {
                                line += 1;
                                i += 1;
                            } else if bytes[i] == b'"'
                                && bytes
                                    .get(i + 1..i + 1 + hashes)
                                    .is_some_and(|tail| tail.iter().all(|&c| c == b'#'))
                            {
                                if has_dll(&bytes[content_start..i]) {
                                    push_line(start_line);
                                }
                                i += 1 + hashes;
                                break;
                            } else {
                                i += 1;
                            }
                        }
                        continue;
                    }
                }
                let start = i;
                while i < bytes.len() && is_ident(bytes[i]) {
                    i += 1;
                }
                let ident = &bytes[start..i];
                if ident == gdi_ident.as_bytes() || has_dll(ident) {
                    push_line(line);
                }
            }
            _ => i += 1,
        }
    }
    lines
}
