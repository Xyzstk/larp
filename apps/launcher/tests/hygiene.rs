// SPDX-License-Identifier: GPL-3.0-or-later
//! The launcher ships nothing that names or depicts a commercial game or its
//! publisher: what it shows of the player's game is read from the player's own
//! folder when it runs. This test keeps the source tree that way.
//!
//! The words it looks for are stored as hashes, so the guard itself does not
//! contain them. A word, or two or three neighbouring words joined, is compared.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const FORBIDDEN: [&str; 10] = [
    "77f17d47f27689dd",
    "776581edab473928",
    "861a59ab8affe8eb",
    "4d4d63946b07a62d",
    "6a27fe1e3d58fbbe",
    "0f47dd87cde8f88e",
    "a258ea5dca9b0070",
    "7626518e064a333c",
    "1d745f0d37629a93",
    "b6d5ee9d665b412e",
];

fn key(word: &str) -> String {
    Sha256::digest(word.as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if !matches!(name.as_str(), "target" | ".git") {
                files(&path, out);
            }
        } else {
            out.push(path);
        }
    }
}

fn findings(text: &str) -> Vec<String> {
    let words: Vec<String> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let mut found = Vec::new();
    for i in 0..words.len() {
        for n in 1..=3.min(words.len() - i) {
            let joined = words[i..i + n].concat();
            if FORBIDDEN.contains(&key(&joined).as_str()) {
                found.push(words[i..i + n].join(" "));
            }
        }
    }
    found
}

#[test]
fn the_guard_itself_works() {
    assert!(findings("an ordinary sentence about a launcher").is_empty());
    assert_eq!(FORBIDDEN.len(), 10);
    assert_eq!(key("example"), "50d858e0985ecc7f");
}

#[test]
fn nothing_names_a_game_or_its_publisher() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut all = Vec::new();
    files(root, &mut all);
    assert!(
        all.len() > 30,
        "the walk found the tree ({} files)",
        all.len()
    );
    let mut problems = Vec::new();
    for path in &all {
        let rel = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        for hit in findings(&rel) {
            problems.push(format!("{rel}: file name contains \"{hit}\""));
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            // The only pictures are the LarpCity badge, mark and wordmark.
            "png" => assert!(
                rel.starts_with("assets/")
                    && ["badge", "mark", "wordmark"]
                        .iter()
                        .any(|p| rel["assets/".len()..].starts_with(p)),
                "unexpected picture {rel}"
            ),
            "rs" | "toml" | "md" | "txt" | "lock" | "json" | "ini" | "env" | "cmd" | "sh"
            | "gitignore" | "" => {
                let text = std::fs::read_to_string(path).unwrap_or_default();
                for hit in findings(&text) {
                    problems.push(format!("{rel}: contains \"{hit}\""));
                }
            }
            // The only fonts are the three Inter weights, beside their licence.
            "ttf" => assert!(
                rel.starts_with("assets/fonts/Inter-") && path.with_file_name("OFL.txt").is_file(),
                "unexpected font {rel}"
            ),
            other => panic!("{rel}: a .{other} file is not expected in this tree"),
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
