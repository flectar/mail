//! Spelling with the Hunspell dictionaries the app bundles where the system has no spell
//! checker for apps, as on OpenHarmony. Each one is kept unmodified in
//! `resources/spelling/<id>`, with a README that pins its files and its license by their
//! SHA-256. Every platform's tests cover this module, reading those files from disk.
//!
//! `flectar_spell` indexes dictionaries from files, so the bundled ones are unpacked into the
//! cache, where they are indexed and checked as Linux's installed ones are.

use crate::spelling::{Checker, Language};
use flectar_spell::{CheckError, Dictionary, IndexCache, PersonalWords, Speller};
use std::{
    collections::HashMap,
    fs, io,
    ops::Range,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

/// A dictionary the app carries: its name, as `flectar_spell` names dictionaries, and the
/// bytes of its two files.
#[derive(Clone, Copy)]
pub(super) struct Bundled {
    pub(super) id: &'static str,
    pub(super) aff: &'static [u8],
    pub(super) dic: &'static [u8],
}

/// The dictionaries an OpenHarmony build carries. Tests read the same files from disk, so no
/// other platform's test binary carries them.
#[cfg(target_env = "ohos")]
pub(super) const BUNDLED: &[Bundled] = &[Bundled {
    id: "en_US",
    aff: include_bytes!("../../resources/spelling/en_US/en_US.aff"),
    dic: include_bytes!("../../resources/spelling/en_US/en_US.dic"),
}];

pub(super) struct BundledSpelling {
    speller: Speller,
    dictionaries: Vec<Dictionary>,
    /// Dictionaries whose last index attempt failed, and when to retry them.
    failed: Mutex<HashMap<String, Instant>>,
    indexing: Mutex<()>,
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if fs::read(path).is_ok_and(|existing| existing == bytes) {
        return Ok(());
    }
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("tmp");
    let temporary = path.with_extension(format!("{extension}.tmp"));
    fs::write(&temporary, bytes)?;
    fs::rename(&temporary, path)
}

fn bundled_stamp(bundled: &[Bundled]) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for entry in bundled {
        for bytes in [entry.aff, entry.dic] {
            hash = (hash ^ bytes.len() as u64).wrapping_mul(0x100_0000_01b3);
            for &byte in bytes {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
            }
        }
    }
    format!("{}:{hash:016x}", env!("CARGO_PKG_VERSION"))
}

impl BundledSpelling {
    pub(super) fn new(
        bundled_dictionaries: &[Bundled],
        cache_dir: PathBuf,
        personal_dir: PathBuf,
    ) -> io::Result<Self> {
        let bundled = cache_dir.join("bundled");
        fs::create_dir_all(&bundled)?;
        let stamp_path = bundled.join("stamp");
        let expected_stamp = bundled_stamp(bundled_dictionaries);
        let stamp_matches =
            fs::read_to_string(&stamp_path).is_ok_and(|stamp| stamp.trim_end() == expected_stamp);
        let mut write_stamp = !stamp_matches;
        let mut dictionaries = Vec::new();
        for entry in bundled_dictionaries {
            let aff = bundled.join(format!("{}.aff", entry.id));
            let dic = bundled.join(format!("{}.dic", entry.id));
            // A matching stamp lets later launches skip reading the unpacked
            // dictionaries to compare them byte for byte.
            let unchanged = |path: &Path, bytes: &[u8]| {
                stamp_matches
                    && fs::metadata(path).is_ok_and(|metadata| {
                        metadata.is_file() && metadata.len() == bytes.len() as u64
                    })
            };
            if !unchanged(&aff, entry.aff) {
                write_if_changed(&aff, entry.aff)?;
                write_stamp = true;
            }
            if !unchanged(&dic, entry.dic) {
                write_if_changed(&dic, entry.dic)?;
                write_stamp = true;
            }
            dictionaries.push(Dictionary {
                name: entry.id.to_owned(),
                aff,
                dic,
            });
        }
        if write_stamp {
            fs::write(&stamp_path, &expected_stamp)?;
        }
        let speller = Speller::new(
            IndexCache::new(cache_dir.join("index")),
            Some(PersonalWords::new(personal_dir)),
        );
        Ok(Self {
            speller,
            dictionaries,
            failed: Mutex::new(HashMap::new()),
            indexing: Mutex::new(()),
        })
    }

    fn dictionaries_for(&self, languages: &[String]) -> Vec<Dictionary> {
        let failed = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        languages
            .iter()
            .filter_map(|id| {
                self.dictionaries
                    .iter()
                    .find(|dictionary| &dictionary.name == id)
            })
            .filter(|dictionary| {
                failed
                    .get(&dictionary.name)
                    .is_none_or(|retry_at| *retry_at <= now)
            })
            .cloned()
            .collect()
    }

    fn index(&self, unindexed: &[Dictionary]) {
        let _indexing = self.indexing.lock().unwrap_or_else(|e| e.into_inner());
        for dictionary in unindexed {
            if self.speller.cache().is_built(dictionary) {
                continue;
            }
            match self.speller.cache().build(dictionary) {
                Ok(()) => {
                    self.failed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&dictionary.name);
                    tracing::info!(
                        dictionary = %dictionary.name,
                        "spelling: indexed bundled dictionary"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        dictionary = %dictionary.name,
                        "spelling: bundled dictionary unusable"
                    );
                    self.failed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(
                            dictionary.name.clone(),
                            Instant::now() + Duration::from_secs(60),
                        );
                }
            }
        }
    }

    fn with_dictionaries<T>(
        &self,
        languages: &[String],
        checked: impl Fn(&[Dictionary]) -> Result<T, CheckError>,
    ) -> Result<T, String> {
        let dictionaries = self.dictionaries_for(languages);
        if dictionaries.is_empty() {
            return Err("No usable spelling dictionary is available.".into());
        }
        match checked(&dictionaries) {
            Err(CheckError::Unindexed(unindexed)) => {
                self.index(&unindexed);
                let dictionaries = self.dictionaries_for(languages);
                if dictionaries.is_empty() {
                    return Err("No usable spelling dictionary is available.".into());
                }
                checked(&dictionaries).map_err(|error| error.to_string())
            }
            result => result.map_err(|error| error.to_string()),
        }
    }
}

impl Checker for BundledSpelling {
    fn languages(&self) -> Vec<Language> {
        self.dictionaries
            .iter()
            .map(|dictionary| Language {
                id: dictionary.name.clone(),
                name: crate::spelling::names::display_name(&dictionary.name),
            })
            .collect()
    }

    fn check(
        &self,
        text: &str,
        languages: &[String],
        skip: &[Range<usize>],
        ignored: &[String],
    ) -> Result<Vec<Range<usize>>, String> {
        if languages.is_empty() {
            return Ok(Vec::new());
        }
        self.with_dictionaries(languages, |dictionaries| {
            self.speller.check(text, dictionaries, skip, |word| {
                ignored.iter().any(|ignored| ignored == word)
            })
        })
    }

    fn suggest(&self, word: &str, languages: &[String]) -> Result<Vec<String>, String> {
        self.with_dictionaries(languages, |dictionaries| {
            self.speller.suggest(word, dictionaries)
        })
    }

    fn add_word(&self, word: &str, language: &str) -> Result<(), String> {
        let dictionary = self
            .dictionaries
            .iter()
            .find(|dictionary| dictionary.name == language)
            .ok_or_else(|| format!("no {language} dictionary is bundled"))?;
        self.speller
            .add_word(word, dictionary)
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::sync::OnceLock;
    use std::time::SystemTime;

    /// The American English dictionary OpenHarmony builds bundle, read from disk.
    fn english() -> Bundled {
        static FILES: OnceLock<(Vec<u8>, Vec<u8>)> = OnceLock::new();
        let (aff, dic) = FILES.get_or_init(|| {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/spelling/en_US");
            (
                fs::read(dir.join("en_US.aff")).unwrap(),
                fs::read(dir.join("en_US.dic")).unwrap(),
            )
        });
        Bundled {
            id: "en_US",
            aff: aff.as_slice(),
            dic: dic.as_slice(),
        }
    }

    /// A dictionary of two words, quick to index.
    const SMALL: Bundled = Bundled {
        id: "eo",
        aff: b"SET UTF-8\nTRY aeioulnmkrst\n",
        dic: b"2\nsaluton\nmondo\n",
    };

    /// The same dictionary as an update of the app changes it.
    const UPDATED: Bundled = Bundled {
        id: "eo",
        aff: SMALL.aff,
        dic: b"3\nsaluton\nmondo\nkato\n",
    };

    fn misspelled(checker: &BundledSpelling, text: &str, language: &str) -> Vec<String> {
        checker
            .check(text, &[language.to_owned()], &[], &[])
            .unwrap()
            .into_iter()
            .map(|range| text[range].to_owned())
            .collect()
    }

    /// Every file under `dir` with when it was last written, in order.
    fn listing(dir: &Path) -> Vec<(PathBuf, SystemTime)> {
        let mut found = Vec::new();
        let mut dirs = vec![dir.to_owned()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    let written = fs::metadata(&path).unwrap().modified().unwrap();
                    found.push((path, written));
                }
            }
        }
        found.sort();
        found
    }

    /// Date every file under `dir` back to 2001, so that writing one again shows whatever the
    /// resolution of the file system's clock.
    fn backdate(dir: &Path) {
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        for (path, _) in listing(dir) {
            let file = fs::File::options().write(true).open(path).unwrap();
            file.set_modified(old).unwrap();
        }
    }

    #[test]
    fn the_bundled_english_dictionary_checks_suggests_and_keeps_added_words() {
        let root = tempfile::tempdir().unwrap();
        let start = || {
            BundledSpelling::new(
                &[english()],
                root.path().join("cache"),
                root.path().join("data"),
            )
            .unwrap()
        };
        let checker = start();
        let ids: Vec<String> = checker
            .languages()
            .into_iter()
            .map(|language| language.id)
            .collect();
        assert_eq!(ids, ["en_US"]);
        assert_eq!(
            misspelled(
                &checker,
                "Teh cat sat on teh mat. Don’t ask, it's fine.",
                "en_US"
            ),
            ["Teh", "teh"]
        );
        let suggestions = checker.suggest("teh", &["en_US".to_owned()]).unwrap();
        assert!(
            suggestions.iter().any(|word| word == "the"),
            "{suggestions:?}"
        );

        checker.add_word("Flectar", "en_US").unwrap();
        assert!(misspelled(&checker, "Flectar", "en_US").is_empty());
        // The word stays added when the app starts again.
        assert!(misspelled(&start(), "Flectar", "en_US").is_empty());
        assert_eq!(
            fs::read_to_string(root.path().join("data/en_US.dic")).unwrap(),
            "Flectar\n"
        );
    }

    #[test]
    fn a_second_start_rewrites_nothing() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("cache");
        let start =
            || BundledSpelling::new(&[SMALL], cache.clone(), root.path().join("data")).unwrap();
        let first = start();
        assert_eq!(misspelled(&first, "saluton kato", "eo"), ["kato"]);
        // The index names the dictionary's time, so it's indexed again once dated back.
        backdate(&cache);
        assert_eq!(misspelled(&first, "saluton kato", "eo"), ["kato"]);
        backdate(&cache);
        let before = listing(&cache);

        let second = start();
        assert_eq!(misspelled(&second, "saluton kato", "eo"), ["kato"]);
        assert_eq!(listing(&cache), before);
    }

    #[test]
    fn a_changed_short_or_missing_file_is_written_again_and_indexed() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("cache");
        let start = |bundled: Bundled| {
            BundledSpelling::new(&[bundled], cache.clone(), root.path().join("data")).unwrap()
        };
        assert_eq!(misspelled(&start(SMALL), "saluton kato", "eo"), ["kato"]);
        // An update of the app that changes the dictionary.
        assert!(misspelled(&start(UPDATED), "saluton kato", "eo").is_empty());

        // A copy cut short, as by a full disk, and a deleted one.
        let dic = cache.join("bundled/eo.dic");
        fs::write(&dic, b"1\nsaluton\n").unwrap();
        assert!(misspelled(&start(UPDATED), "saluton kato", "eo").is_empty());
        assert_eq!(fs::read(&dic).unwrap(), UPDATED.dic);
        let aff = cache.join("bundled/eo.aff");
        fs::remove_file(&aff).unwrap();
        assert!(misspelled(&start(UPDATED), "saluton kato", "eo").is_empty());
        assert_eq!(fs::read(&aff).unwrap(), UPDATED.aff);
    }

    #[test]
    fn unknown_spelling_languages_are_refused() {
        let root = tempfile::tempdir().unwrap();
        let checker = BundledSpelling::new(
            &[SMALL],
            root.path().join("cache"),
            root.path().join("data"),
        )
        .unwrap();
        let error = checker
            .check("hello", &["xx_XX".to_owned()], &[], &[])
            .unwrap_err();
        assert!(error.contains("No usable spelling dictionary"), "{error}");
    }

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
