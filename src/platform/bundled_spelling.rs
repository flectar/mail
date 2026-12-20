//! The Hunspell dictionaries the app bundles where the system has no spell checker for apps,
//! as on OpenHarmony. Each one is kept unmodified in `resources/spelling/<id>`, with a README
//! that pins its files and its license by their SHA-256.

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::path::Path;

    /// The files a dictionary's README pins, each with its SHA-256: the rows of its table,
    /// with paths from the repository root.
    fn pins(readme: &str) -> Vec<(String, String)> {
        readme
            .lines()
            .filter_map(|line| {
                let cells: Vec<&str> = line.split('|').map(str::trim).collect();
                let ["", path, hash, ""] = cells[..] else {
                    return None;
                };
                let path = path.strip_prefix('`')?.strip_suffix('`')?;
                let hash = hash.strip_prefix('`')?.strip_suffix('`')?;
                (hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
                    .then(|| (path.to_owned(), hash.to_owned()))
            })
            .collect()
    }

    #[test]
    fn bundled_files_match_the_hashes_their_readmes_pin() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut dictionaries = 0;
        for entry in fs::read_dir(root.join("resources/spelling")).unwrap() {
            let dir = entry.unwrap().path();
            if !dir.is_dir() {
                continue;
            }
            let id = dir.file_name().unwrap().to_str().unwrap().to_owned();
            let pins = pins(&fs::read_to_string(dir.join("README.md")).unwrap());
            for extension in ["aff", "dic"] {
                let file = format!("resources/spelling/{id}/{id}.{extension}");
                assert!(
                    pins.iter().any(|(path, _)| *path == file),
                    "{file} isn't pinned"
                );
            }
            assert!(
                pins.iter().any(|(path, _)| path.starts_with("LICENSES/")),
                "{id}'s license isn't pinned"
            );
            for (path, hash) in &pins {
                let digest = Sha256::digest(fs::read(root.join(path)).unwrap());
                let found: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
                assert_eq!(&found, hash, "{path} isn't the file its README pins");
            }
            dictionaries += 1;
        }
        assert!(dictionaries > 0, "no bundled dictionary found");
    }
}
