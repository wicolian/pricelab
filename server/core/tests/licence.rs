// SPDX-License-Identifier: Apache-2.0
//! pricelab-core is the open part of pricelab (see LICENSING.md at the repo
//! root): the package declares Apache-2.0, ships the licence text next to its
//! manifest, and every source file names its licence on its first line, so a
//! file copied out of the repo still says what it is under. the rest of the
//! repo stays under the pricelab License.

use std::path::{Path, PathBuf};

const SPDX: &str = "// SPDX-License-Identifier: Apache-2.0";

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn the_core_package_is_apache_2_0_ships_the_text_and_every_source_file_says_so() {
    assert_eq!(env!("CARGO_PKG_LICENSE"), "Apache-2.0", "the license field in server/core/Cargo.toml");
    assert_eq!(env!("CARGO_PKG_LICENSE_FILE"), "", "license-file points at the closed pricelab License");

    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(dir.join("LICENSE-APACHE")).unwrap_or_default();
    assert!(text.trim_start().starts_with("Apache License"), "server/core/LICENSE-APACHE is missing or not the Apache text");
    assert!(text.contains("Version 2.0, January 2004") && text.contains("END OF TERMS AND CONDITIONS"));

    let mut files = Vec::new();
    rust_files(&dir.join("src"), &mut files);
    rust_files(&dir.join("tests"), &mut files);
    assert!(files.len() > 1);
    let missing: Vec<_> = files
        .iter()
        .filter(|f| std::fs::read_to_string(f).unwrap().lines().next() != Some(SPDX))
        .map(|f| f.strip_prefix(dir).unwrap().display().to_string())
        .collect();
    assert!(missing.is_empty(), "no SPDX line first in: {missing:?}");
}
