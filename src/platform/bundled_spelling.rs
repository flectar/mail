//! Spelling with the Hunspell dictionaries the app bundles where the system has no spell
//! checker for apps, as on OpenHarmony. Each one is kept unmodified in
//! `resources/spelling/<id>`, with a README that pins its files and its license by their
//! SHA-256. Every platform's tests cover this module, reading those files from disk.
//!
//! Nothing touches the disk until a message is checked. `flectar_spell` indexes dictionaries
//! from files, so the first check in a process puts copies of the bundled ones in the cache,
//! once for each install or update of the app, and indexes them there as on Linux, except
//! that the indexing runs in the app's own process. Each check then maps the index and keeps
//! nothing once it returns.

use crate::spelling::{Checker, Language};
use flectar_spell::{CheckError, Dictionary, IndexCache, PersonalWords, Speller};
use std::{
    collections::HashMap,
    fs,
    io::{self, Write},
    ops::Range,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

/// How long a dictionary that couldn't be unpacked or indexed is left out before the next try.
const RETRY_AFTER: Duration = Duration::from_secs(60);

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

/// The stamp of this build's copies, worked out as the app is built.
#[cfg(target_env = "ohos")]
pub(super) const STAMP: u64 = stamp(env!("CARGO_PKG_VERSION"), BUNDLED);

/// What copies of `bundled` are written from: this version of the app, and the name and size
/// of each file. Copies with another stamp were written by another install or version, which
/// may also have indexed them differently.
pub(super) const fn stamp(version: &str, bundled: &[Bundled]) -> u64 {
    let mut hash = fnv(0xcbf2_9ce4_8422_2325, version.as_bytes());
    let mut index = 0;
    while index < bundled.len() {
        let entry = &bundled[index];
        hash = fnv(hash, entry.id.as_bytes());
        hash = fnv(hash, &(entry.aff.len() as u64).to_le_bytes());
        hash = fnv(hash, &(entry.dic.len() as u64).to_le_bytes());
        index += 1;
    }
    hash
}

/// FNV-1a, which the build can work out.
const fn fnv(mut hash: u64, bytes: &[u8]) -> u64 {
    let mut index = 0;
    while index < bytes.len() {
        hash = (hash ^ bytes[index] as u64).wrapping_mul(0x0000_0100_0000_01b3);
        index += 1;
    }
    hash
}

/// Write `bytes` to `path` whole: to a temporary file first, which reaches the disk before it
/// takes the name, so a power cut can't leave a file of the right size with other bytes.
fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".{}.tmp", std::process::id()));
    let temporary = PathBuf::from(temporary);
    fs::File::create(&temporary)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&temporary, path))
        .inspect_err(|_| {
            let _ = fs::remove_file(&temporary);
        })
}

pub(super) struct BundledSpelling {
    bundled: Vec<Bundled>,
    stamp: u64,
    /// The copies go in `bundled` there, with the stamp, and their indexes in `index`.
    cache_dir: PathBuf,
    speller: Speller,
    /// The copies of `bundled`, in the same order.
    dictionaries: Vec<Dictionary>,
    /// Whether the copies were found or put in place since the process started. Held while
    /// unpacking or indexing, so two messages don't do either twice.
    setup: Mutex<bool>,
    /// Dictionaries that couldn't be unpacked or indexed, and when to try them again.
    failed: Mutex<HashMap<String, Instant>>,
}

impl BundledSpelling {
    /// The checker for `bundled`, whose copies `stamp` describes, unpacked into `cache_dir`
    /// and with the words the user adds kept in `personal_dir`. Nothing touches the disk until
    /// a message is checked.
    pub(super) fn new(
        bundled: &[Bundled],
        stamp: u64,
        cache_dir: PathBuf,
        personal_dir: PathBuf,
    ) -> Self {
        let copies = cache_dir.join("bundled");
        let dictionaries = bundled
            .iter()
            .map(|entry| Dictionary {
                name: entry.id.to_owned(),
                aff: copies.join(format!("{}.aff", entry.id)),
                dic: copies.join(format!("{}.dic", entry.id)),
            })
            .collect();
        Self {
            bundled: bundled.to_vec(),
            stamp,
            speller: Speller::new(
                IndexCache::new(cache_dir.join("index")),
                Some(PersonalWords::new(personal_dir)),
            ),
            cache_dir,
            dictionaries,
            setup: Mutex::new(false),
            failed: Mutex::new(HashMap::new()),
        }
    }

    /// Put the copies in place where they aren't, and return how many files that wrote. When
    /// the stamp differs, the copies and their indexes start over. Otherwise the stamp vouches
    /// for the copies' bytes, so only a missing copy or one of another size is written again.
    fn unpack(&self) -> io::Result<usize> {
        let copies = self.cache_dir.join("bundled");
        let indexes = self.cache_dir.join("index");
        let stamp_path = copies.join("stamp");
        let stamp = format!("{:016x}\n", self.stamp);
        let current = fs::read_to_string(&stamp_path).is_ok_and(|found| found == stamp);
        if !current {
            // An earlier version may have bundled other dictionaries, or indexed differently.
            for old in [&copies, &indexes] {
                if let Err(error) = fs::remove_dir_all(old)
                    && error.kind() != io::ErrorKind::NotFound
                {
                    return Err(error);
                }
            }
        }
        fs::create_dir_all(copies)?;
        let mut written = 0;
        for (entry, dictionary) in self.bundled.iter().zip(&self.dictionaries) {
            for (path, bytes) in [(&dictionary.aff, entry.aff), (&dictionary.dic, entry.dic)] {
                let in_place = current
                    && fs::metadata(path).is_ok_and(|metadata| {
                        metadata.is_file() && metadata.len() == bytes.len() as u64
                    });
                if !in_place {
                    write_atomically(path, bytes)?;
                    written += 1;
                }
            }
        }
        if !current {
            // Last, so that the stamp only ever vouches for copies in place.
            write_atomically(&stamp_path, stamp.as_bytes())?;
        }
        Ok(written)
    }

    /// The copies for `languages`, in that order, leaving out any that failed a moment ago.
    /// The first call that wants one since the process started puts the copies in place.
    fn dictionaries(&self, languages: &[String]) -> Vec<Dictionary> {
        let wanted: Vec<Dictionary> = {
            let failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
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
        };
        if wanted.is_empty() {
            return wanted;
        }
        let mut unpacked = self.setup.lock().unwrap_or_else(PoisonError::into_inner);
        if !*unpacked {
            match self.unpack() {
                Ok(written) => {
                    *unpacked = true;
                    if written > 0 {
                        tracing::info!(written, "spelling: unpacked the bundled dictionaries");
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "spelling: could not unpack the bundled dictionaries");
                    self.back_off(&self.dictionaries);
                    return Vec::new();
                }
            }
        }
        wanted
    }

    /// Leave `dictionaries` out for a while, since they couldn't be unpacked or indexed.
    fn back_off(&self, dictionaries: &[Dictionary]) {
        let retry_at = Instant::now() + RETRY_AFTER;
        let mut failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
        for dictionary in dictionaries {
            failed.insert(dictionary.name.clone(), retry_at);
        }
    }

    fn index(&self, unindexed: &[Dictionary]) {
        let _setup = self.setup.lock().unwrap_or_else(PoisonError::into_inner);
        for dictionary in unindexed {
            // Another message may have indexed it while this one waited.
            if self.speller.is_indexed(dictionary) {
                continue;
            }
            let indexed = self.speller.cache().build(dictionary).and_then(|()| {
                if self.speller.is_indexed(dictionary) {
                    Ok(())
                } else {
                    Err(io::Error::other("the new index doesn't open"))
                }
            });
            match indexed {
                Ok(()) => {
                    self.failed
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(&dictionary.name);
                    tracing::info!(
                        dictionary = %dictionary.name,
                        "spelling: indexed a bundled dictionary"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        dictionary = %dictionary.name,
                        "spelling: could not index a bundled dictionary"
                    );
                    self.back_off(std::slice::from_ref(dictionary));
                }
            }
        }
    }

    /// Run `checked` on the copies for `languages`, first putting back any that were deleted
    /// and indexing those that need it. Where no copy is usable, `checked` gets none, so
    /// nothing is misspelled, as on Linux.
    fn with_dictionaries<T>(
        &self,
        languages: &[String],
        checked: impl Fn(&[Dictionary]) -> Result<T, CheckError>,
    ) -> Result<T, String> {
        let result = match checked(&self.dictionaries(languages)) {
            // The system cleared the cache while the app ran.
            Err(CheckError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                *self.setup.lock().unwrap_or_else(PoisonError::into_inner) = false;
                checked(&self.dictionaries(languages))
            }
            result => result,
        };
        let result = match result {
            Err(CheckError::Unindexed(unindexed)) => {
                self.index(&unindexed);
                checked(&self.dictionaries(languages))
            }
            result => result,
        };
        result.map_err(|error| error.to_string())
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

    /// The same dictionary as another build of the app changes it.
    const UPDATED: Bundled = Bundled {
        id: "eo",
        aff: SMALL.aff,
        dic: b"3\nsaluton\nmondo\nkato\n",
    };

    /// The checker as `version` of the app starts it, with its cache and data in `root`.
    fn start(root: &Path, bundled: Bundled, version: &str) -> BundledSpelling {
        BundledSpelling::new(
            &[bundled],
            stamp(version, &[bundled]),
            root.join("cache"),
            root.join("data"),
        )
    }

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
        let checker = start(root.path(), english(), "1");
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
        let restarted = start(root.path(), english(), "1");
        assert!(misspelled(&restarted, "Flectar", "en_US").is_empty());
        assert_eq!(
            fs::read_to_string(root.path().join("data/en_US.dic")).unwrap(),
            "Flectar\n"
        );
    }

    #[test]
    fn nothing_is_written_until_a_message_is_checked() {
        let root = tempfile::tempdir().unwrap();
        let checker = start(root.path(), SMALL, "1");
        assert_eq!(checker.languages().len(), 1);
        assert!(misspelled(&checker, "saluton kato", "xx_XX").is_empty());
        assert!(!root.path().join("cache").exists());

        assert_eq!(misspelled(&checker, "saluton kato", "eo"), ["kato"]);
        assert!(root.path().join("cache/bundled/stamp").is_file());
    }

    #[test]
    fn an_index_that_does_not_open_is_made_again() {
        let root = tempfile::tempdir().unwrap();
        let checker = start(root.path(), SMALL, "1");
        assert_eq!(misspelled(&checker, "saluton kato", "eo"), ["kato"]);
        let mut indexes = 0;
        for (path, _) in listing(&root.path().join("cache")) {
            if path.extension().is_some_and(|extension| extension == "idx") {
                fs::remove_file(&path).unwrap();
                fs::write(&path, b"another format").unwrap();
                indexes += 1;
            }
        }
        assert_eq!(indexes, 1);
        assert_eq!(misspelled(&checker, "saluton kato", "eo"), ["kato"]);
    }

    #[test]
    fn a_second_start_rewrites_nothing() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("cache");
        let first = start(root.path(), SMALL, "1");
        assert_eq!(misspelled(&first, "saluton kato", "eo"), ["kato"]);
        // The index names the copies' times, so it's indexed again once they're dated back.
        backdate(&cache);
        assert_eq!(misspelled(&first, "saluton kato", "eo"), ["kato"]);
        backdate(&cache);
        let before = listing(&cache);

        let second = start(root.path(), SMALL, "1");
        assert_eq!(misspelled(&second, "saluton kato", "eo"), ["kato"]);
        assert_eq!(listing(&cache), before);
    }

    #[test]
    fn a_changed_short_or_missing_file_is_written_again_and_indexed() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("cache");
        let small = start(root.path(), SMALL, "1");
        assert_eq!(misspelled(&small, "saluton kato", "eo"), ["kato"]);
        // A build that changes the dictionary.
        let updated = start(root.path(), UPDATED, "1");
        assert!(misspelled(&updated, "saluton kato", "eo").is_empty());

        // A copy cut short, as by a full disk, and a deleted one.
        let dic = cache.join("bundled/eo.dic");
        fs::write(&dic, b"1\nsaluton\n").unwrap();
        let restarted = start(root.path(), UPDATED, "1");
        assert!(misspelled(&restarted, "saluton kato", "eo").is_empty());
        assert_eq!(fs::read(dic).unwrap(), UPDATED.dic);
        let aff = cache.join("bundled/eo.aff");
        fs::remove_file(&aff).unwrap();
        let restarted = start(root.path(), UPDATED, "1");
        assert!(misspelled(&restarted, "saluton kato", "eo").is_empty());
        assert_eq!(fs::read(aff).unwrap(), UPDATED.aff);
    }

    #[test]
    fn a_cleared_cache_is_unpacked_again() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("cache");
        let checker = start(root.path(), SMALL, "1");
        assert_eq!(misspelled(&checker, "saluton kato", "eo"), ["kato"]);
        // The system clears the app's cache while it runs: all of it, or the copies alone.
        for cleared in [cache.clone(), cache.join("bundled")] {
            fs::remove_dir_all(cleared).unwrap();
            assert_eq!(misspelled(&checker, "saluton kato", "eo"), ["kato"]);
            assert!(cache.join("bundled/eo.dic").is_file());
        }
    }

    #[test]
    fn an_update_leaves_nothing_of_the_version_before() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("cache");
        let before = start(root.path(), SMALL, "1");
        assert_eq!(misspelled(&before, "saluton kato", "eo"), ["kato"]);
        // What the version before left: a dictionary it bundled and this one doesn't, and
        // indexes in a format this one can't read.
        fs::write(cache.join("bundled/fr_FR.dic"), b"1\nbonjour\n").unwrap();
        fs::write(cache.join("index/fr_FR-0123456789abcdef.idx"), b"old").unwrap();
        for (path, _) in listing(&cache.join("index")) {
            fs::write(path, b"another format").unwrap();
        }

        let updated = start(root.path(), SMALL, "2");
        assert_eq!(misspelled(&updated, "saluton kato", "eo"), ["kato"]);
        assert!(!cache.join("bundled/fr_FR.dic").exists());
        assert!(!cache.join("index/fr_FR-0123456789abcdef.idx").exists());
    }

    #[test]
    fn no_usable_dictionary_checks_nothing() {
        let root = tempfile::tempdir().unwrap();
        // A language that isn't bundled.
        let checker = start(root.path(), SMALL, "1");
        assert!(misspelled(&checker, "saluton kato", "xx_XX").is_empty());
        let unknown = ["xx_XX".to_owned()];
        assert!(checker.suggest("kato", &unknown).unwrap().is_empty());

        // A dictionary that can't be indexed, also when asked again.
        let broken = Bundled {
            id: "eo",
            aff: b"SET ISCII-DEVANAGARI\n",
            dic: SMALL.dic,
        };
        let checker = start(&root.path().join("broken"), broken, "1");
        for _ in 0..2 {
            assert!(misspelled(&checker, "saluton kato", "eo").is_empty());
        }

        // A cache that can't be written to.
        let file = root.path().join("file");
        fs::write(&file, b"").unwrap();
        let checker = start(&file, SMALL, "1");
        assert!(misspelled(&checker, "saluton kato", "eo").is_empty());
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
