//! Finding saved mail in what the user picks, without reading it all:
//!
//! - mbox files, with or without an extension. Thunderbird keeps a folder's
//!   subfolders in `<name>.sbd`; Flectar's exports in a folder named like
//!   the file.
//! - Apple Mail's exports: `<name>.mbox` folders holding a file `mbox`.
//! - Maildirs, whose messages are files in `cur` and `new`. Dovecot keeps
//!   subfolders as `.<name>` maildirs inside; Thunderbird in `<name>.sbd`.
//! - `.eml` files, one message each.
//! - Outlook's `.msg` files, one message each, read as the `.eml` files
//!   they stand for (#257).
//! - ZIP archives of any of these.

use super::{FolderKind, Location, MailSource, Part, SourceFolder};
use crate::migration::SourceError;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// Nested folders on disk, or path components (including the file name)
/// below the selected prefix in a ZIP archive.
const MAX_DEPTH: usize = 32;
/// Files and folders below the chosen folder or ZIP prefix.
const MAX_ENTRIES: usize = 200_000;
/// Bytes read from a file to tell what it holds.
const SNIFF_BYTES: u64 = 4096;
/// Extensions of files mail apps keep next to their mail, and of other
/// common files, which are never mail.
const NOT_MAIL: [&str; 25] = [
    "msf", "dat", "html", "htm", "json", "js", "sqlite", "plist", "log", "txt", "xml", "ini",
    "lock", "ics", "vcf", "pdf", "png", "jpg", "jpeg", "gif", "zip", "doc", "docx", "xls", "csv",
];

/// Folders of a file system itself, which only the system may read. They hold
/// no mail app's mail, so a folder in them that can't be listed is not missed.
/// A file in them that can't be opened still is.
const SYSTEM_FOLDERS: [&str; 3] = ["lost+found", "System Volume Information", "$RECYCLE.BIN"];

/// Where a source's files are read.
pub(crate) struct Tree {
    files: Files,
    /// A file that may hold mail could not be read while looking for it.
    missed: bool,
}

/// A folder on this device or a ZIP archive.
enum Files {
    Folder,
    Archive(zip::ZipArchive<io::BufReader<std::fs::File>>),
}

impl Tree {
    fn new(files: Files) -> Self {
        Self {
            files,
            missed: false,
        }
    }

    pub(crate) fn for_source(source: &MailSource) -> io::Result<Self> {
        Ok(Self::new(match &source.archive {
            Some(path) => Files::Archive(open_archive(path)?),
            None => Files::Folder,
        }))
    }

    pub(crate) fn open(&mut self, location: &Location) -> io::Result<Box<dyn Read + '_>> {
        match (&mut self.files, location) {
            (_, Location::File(path)) => Ok(Box::new(std::fs::File::open(path)?)),
            (Files::Archive(archive), Location::Entry { index, .. }) => Ok(Box::new(
                archive.by_index(*index).map_err(io::Error::other)?,
            )),
            (Files::Folder, Location::Entry { .. }) => {
                Err(io::Error::other("the archive is not open"))
            }
        }
    }

    fn head(&mut self, location: &Location) -> io::Result<Vec<u8>> {
        let mut head = Vec::new();
        let read = self
            .open(location)
            .and_then(|file| file.take(SNIFF_BYTES).read_to_end(&mut head));
        self.missed |= read.is_err();
        read.map(|_| head)
    }
}

fn open_archive(path: &Path) -> io::Result<zip::ZipArchive<io::BufReader<std::fs::File>>> {
    zip::ZipArchive::new(io::BufReader::new(std::fs::File::open(path)?)).map_err(io::Error::other)
}

/// Mail in a folder on this device: an mbox file's folder, a Thunderbird
/// store, a maildir, an export, or a folder of `.eml` files.
pub fn scan_folder(path: &Path) -> Result<MailSource, SourceError> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut listing = Listing::new(MAX_ENTRIES);
    let nodes = list_folder(path, 0, &mut listing).map_err(unreadable)?;
    let root = Node {
        name,
        kind: NodeKind::Folder(nodes),
    };
    let mut tree = Tree::new(Files::Folder);
    let folders = found_in_root(&mut tree, &root);
    source(folders, None, listing.incomplete || tree.missed)
}

/// Mail in a ZIP archive, below `prefix` (`""`, or a folder path ending in
/// `/`), named like the archive itself when it holds loose messages.
pub(crate) fn scan_archive(path: &Path, prefix: &str) -> Result<MailSource, SourceError> {
    let mut archive = open_archive(path).map_err(|error| SourceError::Malformed {
        format: "ZIP",
        reason: error.to_string(),
    })?;
    let mut listing = Listing::new(MAX_ENTRIES);
    let nodes = list_archive(&mut archive, prefix, &mut listing);
    let name = prefix
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            path.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    let root = Node {
        name,
        kind: NodeKind::Folder(nodes),
    };
    let mut tree = Tree::new(Files::Archive(archive));
    let folders = found_in_root(&mut tree, &root);
    source(
        folders,
        Some(path.to_owned()),
        listing.incomplete || tree.missed,
    )
}

/// A file the user chose, by the name they chose it as. A host may store its
/// copy of a picked file under a generated name, so the name is not taken
/// from the path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChosenFile {
    pub path: PathBuf,
    pub name: String,
}

impl ChosenFile {
    /// A file chosen where it is, known by its own name.
    pub fn at(path: PathBuf) -> Self {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        Self { path, name }
    }
}

/// Files chosen one by one: each mbox file is a folder, and single
/// messages share one folder with no name, which the import names.
pub fn scan_files(files: &[ChosenFile]) -> Result<MailSource, SourceError> {
    let mut tree = Tree::new(Files::Folder);
    let mut folders = Vec::new();
    let mut loose = Found::default();
    for file in files {
        let location = Location::File(file.path.clone());
        let head = tree.head(&location).map_err(unreadable)?;
        let size = std::fs::metadata(&file.path).map_err(unreadable)?.len();
        let name = file.name.as_str();
        if is_mbox(&head) {
            folders.push(Found {
                name: strip_mbox_extension(name).to_owned(),
                parts: vec![Part::Mbox(location)],
                size,
                children: Vec::new(),
            });
        } else if has_extension(name, "eml")
            || is_message(&head)
            || is_outlook_message(&file.path, &head)
        {
            loose.parts.push(Part::Message(location));
            loose.size += size;
        } else {
            return Err(SourceError::UnknownFormat);
        }
    }
    if !loose.parts.is_empty() {
        folders.insert(0, loose);
    }
    source(folders, None, false)
}

/// Whether the file at `path`, which starts with `head`, is an Outlook
/// message, whatever its name: a picker may leave the extension out.
pub(crate) fn is_outlook_message(path: &Path, head: &[u8]) -> bool {
    crate::mime::msg::is_compound_file(head)
        && std::fs::File::open(path).is_ok_and(crate::mime::msg::holds_message)
}

/// Whether a file's first bytes are those of an mbox file.
pub(crate) fn is_mbox(head: &[u8]) -> bool {
    let start = head
        .iter()
        .position(|&byte| !matches!(byte, b'\r' | b'\n'))
        .unwrap_or(head.len());
    head[start..].starts_with(b"From ")
}

/// Whether a file's first bytes are those of a message: a header whose
/// first line is a field, which has a field every message has.
pub(crate) fn is_message(head: &[u8]) -> bool {
    const FIELDS: [&str; 9] = [
        "from",
        "date",
        "subject",
        "message-id",
        "received",
        "return-path",
        "delivered-to",
        "mime-version",
        "x-mozilla-status",
    ];
    let mut known = false;
    for (number, line) in head.split(|&byte| byte == b'\n').enumerate() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            break;
        }
        if matches!(line[0], b' ' | b'\t') && number > 0 {
            continue;
        }
        let Some(colon) = line.iter().position(|&byte| byte == b':') else {
            return false;
        };
        let name = &line[..colon];
        if name.is_empty()
            || !name
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
        {
            return false;
        }
        known |= FIELDS
            .iter()
            .any(|field| name.eq_ignore_ascii_case(field.as_bytes()));
    }
    known
}

fn unreadable(error: io::Error) -> SourceError {
    SourceError::Unreadable(error.to_string())
}

fn source(
    found: Vec<Found>,
    archive: Option<PathBuf>,
    incomplete: bool,
) -> Result<MailSource, SourceError> {
    let mut folders = Vec::new();
    flatten(found, &[], &mut folders);
    if folders.is_empty() {
        return Err(if incomplete {
            SourceError::NoMailInReach
        } else {
            SourceError::NoMail
        });
    }
    Ok(MailSource {
        folders,
        archive,
        incomplete,
    })
}

struct Node {
    name: String,
    kind: NodeKind,
}

enum NodeKind {
    Folder(Vec<Node>),
    File { location: Location, size: u64 },
}

impl Node {
    fn children(&self) -> Vec<&Node> {
        match &self.kind {
            NodeKind::Folder(children) => children.iter().collect(),
            NodeKind::File { .. } => Vec::new(),
        }
    }

    fn has_maildir_dirs(&self) -> bool {
        matches!(&self.kind, NodeKind::Folder(children) if holds_maildir_dirs(children))
    }
}

/// Whether a folder with these `nodes` in it is laid out as a maildir.
fn holds_maildir_dirs(nodes: &[Node]) -> bool {
    nodes.iter().any(|node| {
        matches!(node.kind, NodeKind::Folder(_)) && matches!(node.name.as_str(), "cur" | "new")
    })
}

/// What listing a folder or an archive may still take in, and whether it left
/// out anything that may be mail.
struct Listing {
    budget: usize,
    incomplete: bool,
}

impl Listing {
    fn new(budget: usize) -> Self {
        Self {
            budget,
            incomplete: false,
        }
    }

    /// Whether one more entry is taken in. The last allowed entry can finish
    /// a complete listing. Only another one means that something is missing.
    fn spend_entry(&mut self) -> bool {
        if self.budget == 0 {
            self.incomplete = true;
            return false;
        }
        self.budget -= 1;
        true
    }
}

/// Whether a file may be mail, going by its name.
fn may_be_mail(name: &str) -> bool {
    !name.starts_with('.') && !NOT_MAIL.iter().any(|ext| has_extension(name, ext))
}

/// Whether one of the `files` next to it is the index Thunderbird keeps for a
/// mail folder, `<name>.msf`. The folder can be called "Report.doc", so with an
/// index its content tells whether it is mail, not its name.
fn has_index(name: &str, files: &HashSet<&str>) -> bool {
    !name.starts_with('.') && files.contains(format!("{name}.msf").as_str())
}

/// Whether a hidden folder's name is one KDE's maildirs use: the subfolders of
/// `inbox` are in `.inbox.directory` next to it. Such a folder has no messages
/// itself. One with a `cur` or `new` is Dovecot's, called "directory".
fn holds_subfolders(name: &str) -> bool {
    name.strip_prefix('.')
        .and_then(|name| name.strip_suffix(".directory"))
        .is_some_and(|name| !name.is_empty())
}

/// Whether a hidden folder that is left out has mail in it, going by the
/// folders mail apps make. One that can't be looked into is no reason to
/// think so.
fn hides_mail(name: &str, path: &Path) -> bool {
    let holds_entries = |path: &Path| {
        // Not through a link, which could lead to a network place.
        std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
            && std::fs::read_dir(path).map_or(true, |mut entries| entries.next().is_some())
    };
    (holds_subfolders(name) && holds_entries(path))
        || ["cur", "new"]
            .iter()
            .any(|messages| holds_entries(&path.join(messages)))
}

/// Lists a folder on this device. Links are left out, without a mark: a link
/// could lead anywhere, including back into the folder, and what it leads to
/// stays where it is. Hidden folders are left out too, except next to a
/// maildir's `cur` and `new`, where they can be Dovecot's.
fn list_folder(path: &Path, depth: usize, listing: &mut Listing) -> io::Result<Vec<Node>> {
    let mut nodes = Vec::new();
    let mut hidden = Vec::new();
    for entry in std::fs::read_dir(path)? {
        let Ok(entry) = entry else {
            listing.incomplete = true;
            break;
        };
        if !listing.spend_entry() {
            break;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(kind) = entry.file_type() else {
            listing.incomplete |= may_be_mail(&name);
            continue;
        };
        if kind.is_dir() {
            if name.starts_with('.') {
                hidden.push((name, entry.path()));
            } else {
                nodes.push(list_subfolder(name, &entry.path(), depth, listing));
            }
        } else if kind.is_file() {
            let Ok(metadata) = entry.metadata() else {
                listing.incomplete |= may_be_mail(&name);
                continue;
            };
            nodes.push(Node {
                name,
                kind: NodeKind::File {
                    location: Location::File(entry.path()),
                    size: metadata.len(),
                },
            });
        }
    }
    let in_maildir = holds_maildir_dirs(&nodes);
    for (name, path) in hidden {
        let is_maildir = || {
            ["cur", "new"].iter().any(|messages| {
                std::fs::symlink_metadata(path.join(messages))
                    .is_ok_and(|metadata| metadata.is_dir())
            })
        };
        if in_maildir && (!holds_subfolders(&name) || is_maildir()) {
            nodes.push(list_subfolder(name, &path, depth, listing));
        } else {
            listing.incomplete |= hides_mail(&name, &path);
        }
    }
    Ok(nodes)
}

/// Lists a folder found at `depth`. One that can't be read, or is too deep,
/// leaves out only itself.
fn list_subfolder(name: String, path: &Path, depth: usize, listing: &mut Listing) -> Node {
    let missing_before = listing.incomplete;
    let children = if depth < MAX_DEPTH {
        list_folder(path, depth + 1, listing).unwrap_or_else(|_| {
            listing.incomplete = true;
            Vec::new()
        })
    } else {
        // An empty folder has no mail to miss.
        listing.incomplete |=
            std::fs::read_dir(path).map_or(true, |mut entries| entries.next().is_some());
        Vec::new()
    };
    if SYSTEM_FOLDERS
        .iter()
        .any(|system| name.eq_ignore_ascii_case(system))
    {
        listing.incomplete = missing_before;
    }
    Node {
        name,
        kind: NodeKind::Folder(children),
    }
}

/// The folders and the file name of an archive's entry below `prefix`, or
/// `None` for one that isn't there or names a place outside it.
fn entry_path<'a>(name: &'a str, prefix: &str) -> Option<Vec<&'a str>> {
    let path = name
        .strip_prefix(prefix)?
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect::<Vec<_>>();
    (!path.is_empty() && !path.contains(&"..")).then_some(path)
}

/// Stands for a folder of an archive. An archive can name far more and longer
/// paths than it has bytes, so they are not kept themselves.
fn folder_key(folders: &[&str]) -> u64 {
    let mut hasher = std::hash::DefaultHasher::new();
    folders.hash(&mut hasher);
    hasher.finish()
}

/// The [`folder_key`]s of an archive's folders below `prefix` that hold a
/// `cur` or `new`, no deeper than [`MAX_DEPTH`].
fn maildirs_in_archive(
    archive: &zip::ZipArchive<io::BufReader<std::fs::File>>,
    prefix: &str,
) -> HashSet<u64> {
    let mut maildirs = HashSet::new();
    for name in archive.file_names().flatten() {
        let name = name.replace('\\', "/");
        let Some(path) = entry_path(&name, prefix) else {
            continue;
        };
        let folders = &path[..path.len() - 1];
        for (index, folder) in folders.iter().take(MAX_DEPTH).enumerate() {
            if matches!(*folder, "cur" | "new") {
                maildirs.insert(folder_key(&folders[..index]));
            }
        }
    }
    maildirs
}

/// Lists the files of an archive below `prefix` as a tree, without the hidden
/// folders [`list_folder`] leaves out. Entry names are only used as folder
/// names, so no name is ever resolved on disk.
fn list_archive(
    archive: &mut zip::ZipArchive<io::BufReader<std::fs::File>>,
    prefix: &str,
    listing: &mut Listing,
) -> Vec<Node> {
    let mut root = Vec::new();
    let maildirs = maildirs_in_archive(archive, prefix);
    'entries: for index in 0..archive.len() {
        // The name comes from the archive's directory, so only the entries
        // below the prefix are read.
        let Some(Ok(name)) = archive.name_for_index(index) else {
            continue;
        };
        let name = name.replace('\\', "/");
        if name.ends_with('/') {
            continue;
        }
        let Some(parts) = entry_path(&name, prefix) else {
            continue;
        };
        let (file_name, folders) = parts.split_last().expect("an entry has a name");
        let is_maildir = |folders: &[&str]| maildirs.contains(&folder_key(folders));
        let hidden = (0..folders.len().min(MAX_DEPTH)).find(|&depth| {
            folders[depth].starts_with('.')
                && (!is_maildir(&folders[..depth])
                    || holds_subfolders(folders[depth]) && !is_maildir(&folders[..=depth]))
        });
        if let Some(depth) = hidden {
            listing.incomplete |= may_be_mail(file_name)
                && (holds_subfolders(folders[depth]) || is_maildir(&folders[..=depth]));
            continue;
        }
        if parts.len() > MAX_DEPTH {
            listing.incomplete |= may_be_mail(file_name);
            continue;
        }
        let Ok(entry) = archive.by_index(index) else {
            listing.incomplete |= may_be_mail(file_name);
            continue;
        };
        if !entry.is_file() {
            continue;
        }
        if !listing.spend_entry() {
            break;
        }
        let size = entry.size();
        let mut level = &mut root;
        for folder in folders {
            let position = match level.iter().position(|node: &Node| {
                node.name == *folder && matches!(node.kind, NodeKind::Folder(_))
            }) {
                Some(position) => position,
                None => {
                    if !listing.spend_entry() {
                        break 'entries;
                    }
                    level.push(Node {
                        name: (*folder).to_owned(),
                        kind: NodeKind::Folder(Vec::new()),
                    });
                    level.len() - 1
                }
            };
            let NodeKind::Folder(children) = &mut level[position].kind else {
                unreachable!("only folders are matched");
            };
            level = children;
        }
        level.push(Node {
            name: (*file_name).to_owned(),
            kind: NodeKind::File {
                location: Location::Entry {
                    index,
                    name: (*file_name).to_owned(),
                },
                size,
            },
        });
    }
    root
}

/// A folder found, before folders without mail are dropped.
#[derive(Default)]
struct Found {
    name: String,
    parts: Vec<Part>,
    /// The size of `parts`.
    size: u64,
    children: Vec<Found>,
}

impl Found {
    fn has_mail(&self) -> bool {
        !self.parts.is_empty() || self.children.iter().any(Found::has_mail)
    }
}

/// The folders found in a chosen folder. When it is a maildir itself, or
/// holds messages of its own, it is a folder too.
fn found_in_root(tree: &mut Tree, root: &Node) -> Vec<Found> {
    let Level {
        mut folders,
        mut own,
        ..
    } = find(tree, root.children(), 0, Scan::Folder);
    if own.has_mail() {
        own.name = root.name.clone();
        folders.insert(0, own);
    }
    folders
}

#[derive(Default)]
struct Level {
    folders: Vec<Found>,
    is_maildir: bool,
    /// Loose messages, Maildir deliveries and Dovecot subfolders belong
    /// to the folder itself, even at the root of a mixed export.
    own: Found,
}

impl Level {
    fn into_folder(mut self, name: &str) -> Found {
        self.own.name = name.to_owned();
        self.own.children.extend(self.folders);
        self.own
    }
}

/// A Maildir's cur and new hold individual deliveries, but an export
/// can use the same names for folders of mailboxes. Keep those and
/// nested folders in the ordinary scan, even alongside deliveries.
/// An empty file is no delivery. It can be the mailbox of a folder without
/// messages, so without the name of a delivery it stays in the scan too.
fn take_deliveries(tree: &mut Tree, directory: &str, nodes: &mut Vec<&Node>, parent: &mut Found) {
    nodes.retain(|child| {
        let NodeKind::File { location, size } = &child.kind else {
            return true;
        };
        if child.name.starts_with('.') {
            return false;
        }
        let loose = has_extension(&child.name, "eml") || has_extension(&child.name, "msg");
        let named = loose || delivery_name(&child.name);
        if *size == 0 {
            return !named;
        }
        if !named && tree.head(location).is_ok_and(|head| is_mbox(&head)) {
            return true;
        }
        parent.parts.push(if directory == "new" && !loose {
            Part::NewDelivery(location.clone())
        } else {
            Part::Message(location.clone())
        });
        parent.size += size;
        false
    });
}

/// Avoid opening each message in a Maildir. Thunderbird uses timestamps;
/// other stores use a timestamp, a unique part and the host, or add flags.
fn delivery_name(name: &str) -> bool {
    if strip_mbox_extension(name) != name {
        return false;
    }
    let timestamp = name.split('.').next().unwrap_or_default();
    (timestamp.len() >= 10 && timestamp.bytes().all(|byte| byte.is_ascii_digit()))
        || [":2,", "!2,", ";2,"]
            .iter()
            .any(|marker| name.contains(marker))
}

#[derive(PartialEq, Eq)]
enum Scan {
    Folder,
    /// Files left after taking Maildir deliveries have passed the mbox header check.
    Mboxes,
    /// In a Maildir's sibling .sbd, cur and new are ordinary subfolder names.
    ThunderbirdSubfolders,
}

fn find(tree: &mut Tree, mut nodes: Vec<&Node>, depth: usize, scan: Scan) -> Level {
    let mut level = Level::default();
    if depth > MAX_DEPTH {
        return level;
    }
    nodes.sort_by(|left, right| {
        (left.name.to_lowercase(), &left.name).cmp(&(right.name.to_lowercase(), &right.name))
    });
    let folders = nodes
        .iter()
        .filter(|node| matches!(node.kind, NodeKind::Folder(_)))
        .map(|node| (node.name.as_str(), *node))
        .collect::<HashMap<_, _>>();
    let files = nodes
        .iter()
        .filter(|node| matches!(node.kind, NodeKind::File { .. }))
        .map(|node| node.name.as_str())
        .collect::<HashSet<_>>();
    let mut claimed = HashSet::new();
    // Resolve cur and new before their siblings. Only a Maildir owns
    // tmp, which can contain unfinished deliveries at any depth.
    let mut scanned = HashMap::new();
    for name in ["cur", "new"] {
        if scan != Scan::ThunderbirdSubfolders
            && let Some(folder) = folders.get(name)
        {
            let mut children = folder.children();
            take_deliveries(tree, name, &mut children, &mut level.own);
            scanned.insert(name, children);
        }
    }
    level.is_maildir =
        !scanned.is_empty() && (!level.own.parts.is_empty() || scanned.values().all(Vec::is_empty));
    if level.is_maildir {
        claimed.insert("tmp".to_owned());
    }
    // Dovecot's subfolders count beside any cur or new. An empty file with a
    // name of its own there must not hide them.
    let has_maildir_dirs = !scanned.is_empty();
    let mut descend = |tree: &mut Tree, folder: &Node| match scanned.remove(folder.name.as_str()) {
        Some(children) => find(tree, children, depth + 1, Scan::Mboxes),
        None => find(tree, folder.children(), depth + 1, Scan::Folder),
    };

    for node in &nodes {
        let NodeKind::File { location, size } = &node.kind else {
            continue;
        };
        if scan != Scan::Mboxes {
            if !may_be_mail(&node.name) && !has_index(&node.name, &files) {
                continue;
            }
            if has_extension(&node.name, "eml") || has_extension(&node.name, "msg") {
                level.own.parts.push(Part::Message(location.clone()));
                level.own.size += size;
                continue;
            }
            let Ok(head) = tree.head(location) else {
                continue;
            };
            // An empty mbox file is a Thunderbird folder without messages.
            if !is_mbox(&head)
                && !(head.is_empty() && folders.contains_key(sbd(&node.name).as_str()))
            {
                continue;
            }
        }
        let name = strip_mbox_extension(&node.name).to_owned();
        let mut found = Found {
            name: name.clone(),
            parts: if *size == 0 {
                Vec::new()
            } else {
                vec![Part::Mbox(location.clone())]
            },
            size: *size,
            children: Vec::new(),
        };
        for subfolders in [sbd(&node.name), name] {
            if let Some(folder) = folders.get(subfolders.as_str())
                && claimed.insert(subfolders.clone())
            {
                let below = descend(tree, folder);
                found.children.extend(below.folders);
                found.children.extend(below.own.children);
                found.parts.extend(below.own.parts);
                found.size += below.own.size;
            }
        }
        level.folders.push(found);
    }

    for node in &nodes {
        let NodeKind::Folder(_) = &node.kind else {
            continue;
        };
        if claimed.contains(&node.name) {
            continue;
        }
        if node.name.starts_with('.') {
            if has_maildir_dirs && node.has_maildir_dirs() {
                let below = descend(tree, node);
                dovecot(&mut level.own, &node.name, below);
            }
            continue;
        }
        let mut contents = if let Some(name) = strip_extension(&node.name, "mbox") {
            // Apple Mail's export: the messages are in the file mbox.
            let mut children = node.children();
            let mailbox = children
                .iter()
                .position(|child| {
                    child.name == "mbox" && matches!(child.kind, NodeKind::File { .. })
                })
                .map(|index| children.remove(index));
            let mut contents = find(tree, children, depth + 1, Scan::Folder);
            if let Some(Node {
                kind: NodeKind::File { location, size },
                ..
            }) = mailbox
            {
                contents.own.parts.insert(0, Part::Mbox(location.clone()));
                contents.own.size += size;
            }
            if !contents.is_maildir {
                level.folders.push(contents.into_folder(name));
                continue;
            }
            contents
        } else {
            descend(tree, node)
        };
        // A Maildir's name is literal, even if it ends in .mbox or .sbd.
        let name = if contents.is_maildir {
            if let Some(subfolders) = folders.get(sbd(&node.name).as_str())
                && claimed.insert(subfolders.name.clone())
            {
                let below = find(
                    tree,
                    subfolders.children(),
                    depth + 1,
                    Scan::ThunderbirdSubfolders,
                );
                contents.folders.extend(below.folders);
            }
            &node.name
        } else {
            // A Thunderbird folder's own file may be missing, leaving its .sbd.
            node.name.strip_suffix(".sbd").unwrap_or(&node.name)
        };
        let found = contents.into_folder(name);
        level.folders.push(found);
    }
    level
}

/// Dovecot keeps subfolders as .<name> maildirs, with dots separating
/// the levels of the name.
fn dovecot(found: &mut Found, name: &str, below: Level) {
    let mut path = name.split('.').filter(|part| !part.is_empty());
    let Some(leaf) = path.next_back() else {
        return;
    };
    let mut level = &mut found.children;
    for name in path {
        let position = match level.iter().position(|folder| folder.name == name) {
            Some(position) => position,
            None => {
                level.push(Found {
                    name: name.to_owned(),
                    ..Found::default()
                });
                level.len() - 1
            }
        };
        level = &mut level[position].children;
    }
    level.push(below.into_folder(leaf));
}

fn flatten(found: Vec<Found>, path: &[String], folders: &mut Vec<SourceFolder>) {
    let mut found = found
        .into_iter()
        .filter(Found::has_mail)
        .collect::<Vec<_>>();
    found.sort_by(|left, right| {
        (left.name.to_lowercase(), &left.name).cmp(&(right.name.to_lowercase(), &right.name))
    });
    for folder in found {
        let mut folder_path = path.to_vec();
        if !folder.name.is_empty() || !path.is_empty() {
            folder_path.push(folder.name);
        }
        folders.push(SourceFolder {
            kind: if folder_path.len() == 1 {
                FolderKind::of(&folder_path[0])
            } else {
                FolderKind::Other
            },
            path: folder_path.clone(),
            size: folder.size,
            parts: folder.parts,
        });
        flatten(folder.children, &folder_path, folders);
    }
}

fn sbd(name: &str) -> String {
    format!("{name}.sbd")
}

fn has_extension(name: &str, extension: &str) -> bool {
    strip_extension(name, extension).is_some()
}

/// `name` without the extension, compared without regard to case.
fn strip_extension<'a>(name: &'a str, extension: &str) -> Option<&'a str> {
    let (stem, found) = name.rsplit_once('.')?;
    (!stem.is_empty() && found.eq_ignore_ascii_case(extension)).then_some(stem)
}

fn strip_mbox_extension(name: &str) -> &str {
    strip_extension(name, "mbox")
        .or_else(|| strip_extension(name, "mbx"))
        .unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migration;
    use std::io::Write as _;

    const MAIL: &str = "From - Mon Jan  1 10:00:00 2001\r\nSubject: Saved\r\n\r\nHello.\r\n";

    fn archive(path: &Path, entries: &[(&str, &str)]) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        for &(name, data) in entries {
            if name.ends_with('/') {
                zip.add_directory(name, options).unwrap();
            } else {
                zip.start_file(name, options).unwrap();
                zip.write_all(data.as_bytes()).unwrap();
            }
        }
        zip.finish().unwrap();
    }

    fn has(source: &MailSource, path: &[&str]) -> bool {
        source
            .folders
            .iter()
            .any(|folder| folder.path == path && folder.has_messages())
    }

    fn file(path: PathBuf) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, MAIL).unwrap();
    }

    /// Runs `check` while nobody may read `path`. Returns false where that
    /// can't be arranged, as for a test run with every right.
    #[cfg(unix)]
    fn while_unreadable(path: &Path, check: impl FnOnce()) -> bool {
        use std::os::unix::fs::PermissionsExt;

        let permissions = path.metadata().unwrap().permissions();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = std::fs::File::open(path).is_err();
        if unreadable {
            check();
        }
        std::fs::set_permissions(path, permissions).unwrap();
        unreadable
    }

    #[test]
    fn folder_depth_limit_keeps_the_shallow_mail_and_marks_it_incomplete() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Top"), MAIL).unwrap();
        for depth in [MAX_DEPTH - 1, MAX_DEPTH, MAX_DEPTH + 1] {
            let nested = dir.path().join("sub/".repeat(depth));
            std::fs::create_dir_all(&nested).unwrap();
            // An empty folder below the limit has nothing to miss.
            assert!(!scan_folder(dir.path()).unwrap().incomplete);
            std::fs::write(nested.join("Bottom"), MAIL).unwrap();
            let source = scan_folder(dir.path()).unwrap();
            assert!(has(&source, &["Top"]));
            let deepest = source.folders.iter().map(|folder| folder.path.len()).max();
            assert_eq!(source.incomplete, depth > MAX_DEPTH);
            assert_eq!(deepest, Some(depth.min(MAX_DEPTH) + 1));
        }
    }

    #[test]
    fn archive_depth_limit_counts_components_below_the_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail.zip");
        for depth in [MAX_DEPTH - 1, MAX_DEPTH, MAX_DEPTH + 1] {
            let nested = format!("Store/{}Bottom", "sub/".repeat(depth - 1));
            archive(&path, &[("Store/Top", MAIL), (&nested, MAIL)]);
            let source = scan_archive(&path, "Store/").unwrap();
            assert!(has(&source, &["Top"]));
            assert_eq!(source.incomplete, depth > MAX_DEPTH);
            assert_eq!(
                source
                    .folders
                    .iter()
                    .any(|folder| folder.path.len() == depth),
                depth <= MAX_DEPTH
            );
        }
        // A picture that deep is not missed.
        let picture = format!("Store/{}photo.png", "sub/".repeat(MAX_DEPTH));
        archive(&path, &[("Store/Top", MAIL), (&picture, "")]);
        assert!(!scan_archive(&path, "Store/").unwrap().incomplete);
    }

    #[test]
    fn folder_entry_budget_is_shared_across_siblings() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["First", "Second"] {
            file(dir.path().join(name).join("Inbox"));
        }
        // Two directories and two files, regardless of iteration order.
        for budget in [5, 4] {
            let mut listing = Listing::new(budget);
            let nodes = list_folder(dir.path(), 0, &mut listing).unwrap();
            assert_eq!((nodes.len(), listing.incomplete), (2, false));
        }
        // What was found until then stays.
        let mut listing = Listing::new(3);
        let nodes = list_folder(dir.path(), 0, &mut listing).unwrap();
        assert!(!nodes[0].children().is_empty());
        assert!(listing.incomplete);
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_folder_or_file_leaves_out_only_itself() {
        let dir = tempfile::tempdir().unwrap();
        file(dir.path().join("Top"));
        for name in ["nested/Inbox", "Locked", "lost+found/Inbox", "notes.txt"] {
            file(dir.path().join(name));
        }
        // The system's own folder and a text file hold no mail to miss.
        for (name, missed) in [
            ("nested", true),
            ("Locked", true),
            ("lost+found", false),
            ("notes.txt", false),
        ] {
            while_unreadable(&dir.path().join(name), || {
                let source = scan_folder(dir.path()).unwrap();
                assert!(has(&source, &["Top"]));
                assert_eq!(source.incomplete, missed, "{name}");
            });
        }
        let source = scan_folder(dir.path()).unwrap();
        assert!(has(&source, &["nested", "Inbox"]) && !source.incomplete);

        // Nothing found is not the same as nothing there.
        let only = dir.path().join("nested");
        while_unreadable(&only.join("Inbox"), || {
            assert_eq!(scan_folder(&only), Err(SourceError::NoMailInReach));
        });
    }

    #[test]
    fn hidden_folders_are_only_listed_next_to_a_maildirs_own() {
        let dir = tempfile::tempdir().unwrap();
        let deep = "sub/".repeat(MAX_DEPTH);
        let names = [
            "Mail/cur/1:2,S".to_owned(),
            "Mail/.Sent/cur/2:2,S".to_owned(),
            "Mail/.Work.directory/cur/3:2,S".to_owned(),
            ".cache/one".to_owned(),
            "Other/.git/two".to_owned(),
            format!("Other/.git/{deep}three"),
            "Other/Inbox".to_owned(),
        ];
        for name in &names {
            file(dir.path().join(name));
        }
        let path = dir.path().join("mail.zip");
        let entries = names
            .iter()
            .map(|name| (name.as_str(), MAIL))
            .collect::<Vec<_>>();
        archive(&path, &entries);

        let from_folder = scan_folder(dir.path()).unwrap();
        let from_archive = scan_archive(&path, "").unwrap();
        for source in [from_folder, from_archive] {
            assert!(has(&source, &["Mail"]) && has(&source, &["Mail", "Sent"]));
            assert!(has(&source, &["Mail", "Work", "directory"]));
            assert!(has(&source, &["Other", "Inbox"]));
            assert!(!source.incomplete);
        }
        // Four files and seven folders, without the hidden ones that are no
        // maildir's.
        let mut zip = open_archive(&path).unwrap();
        for (budget, incomplete) in [(11, false), (10, true)] {
            let mut listing = Listing::new(budget);
            list_archive(&mut zip, "", &mut listing);
            assert_eq!(listing.incomplete, incomplete);
        }
    }

    #[test]
    fn mail_in_a_hidden_folder_left_out_is_marked() {
        for (hidden, missed) in [
            // KDE's subfolders of `inbox`, also next to a maildir's own.
            ("Mail/.inbox.directory/Work/cur/2:2,S", true),
            ("Mail/inbox/.Sent.directory/Work/cur/2:2,S", true),
            // Dovecot's, without a `cur` or `new` in the chosen folder.
            ("Mail/.Sent/cur/2:2,S", true),
            ("Mail/.Sent/new/2", true),
            ("Mail/.git/objects/two", false),
            ("Mail/.directory/two", false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let names = ["Mail/inbox/cur/1:2,S", hidden];
            for name in names {
                file(dir.path().join("files").join(name));
            }
            let path = dir.path().join("mail.zip");
            archive(&path, &names.map(|name| (name, MAIL)));
            for source in [
                scan_folder(&dir.path().join("files")).unwrap(),
                scan_archive(&path, "").unwrap(),
            ] {
                assert!(has(&source, &["Mail", "inbox"]));
                assert_eq!(source.folders.len(), 2, "{hidden}");
                assert_eq!(source.incomplete, missed, "{hidden}");
            }
        }

        // Empty ones have nothing to miss.
        let dir = tempfile::tempdir().unwrap();
        file(dir.path().join("inbox/cur/1:2,S"));
        for name in [".inbox.directory", ".Sent/cur", ".Sent/new"] {
            std::fs::create_dir_all(dir.path().join(name)).unwrap();
        }
        assert!(!scan_folder(dir.path()).unwrap().incomplete);
    }

    #[test]
    fn a_long_name_in_an_archive_takes_little_memory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail.zip");
        let long = format!("{}one", "cur/".repeat(16_000));
        archive(&path, &[("Top", MAIL), (&long, MAIL)]);
        let zip = open_archive(&path).unwrap();
        assert_eq!(maildirs_in_archive(&zip, "").len(), MAX_DEPTH);
        let source = scan_archive(&path, "").unwrap();
        assert!(has(&source, &["Top"]) && source.incomplete);
    }

    #[test]
    fn archive_entry_budget_counts_only_the_selected_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail.zip");
        let unsafe_path = format!("Store/../{}Inbox", "sub/".repeat(MAX_DEPTH));
        archive(
            &path,
            &[
                ("Store/First/Inbox", MAIL),
                ("Store/Second/Inbox", MAIL),
                ("Other/Inbox", MAIL),
                ("Store/Empty/", ""),
                (&unsafe_path, MAIL),
            ],
        );
        let mut zip = open_archive(&path).unwrap();
        for (budget, found, incomplete) in [(5, 2, false), (4, 2, false), (3, 1, true)] {
            let mut listing = Listing::new(budget);
            let nodes = list_archive(&mut zip, "Store/", &mut listing);
            assert_eq!((nodes.len(), listing.incomplete), (found, incomplete));
        }
    }

    #[test]
    fn folders_count_alike_on_disk_and_in_an_archive() {
        let dir = tempfile::tempdir().unwrap();
        let name = "Work/2023/May/Inbox";
        file(dir.path().join("files").join(name));
        let path = dir.path().join("mail.zip");
        archive(&path, &[(name, MAIL)]);
        let mut zip = open_archive(&path).unwrap();
        for (budget, incomplete) in [(4, false), (3, true)] {
            let mut on_disk = Listing::new(budget);
            list_folder(&dir.path().join("files"), 0, &mut on_disk).unwrap();
            let mut in_archive = Listing::new(budget);
            list_archive(&mut zip, "", &mut in_archive);
            assert_eq!(on_disk.incomplete, incomplete);
            assert_eq!(in_archive.incomplete, incomplete);
        }
    }

    #[test]
    fn an_archive_entry_that_cannot_be_read_leaves_out_only_itself() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail.zip");
        for (name, missed) in [("Broken", true), ("Broken.txt", false)] {
            archive(&path, &[("Top", MAIL), (name, MAIL)]);
            // An unknown compression method in the last entry of the
            // archive's directory.
            let mut bytes = std::fs::read(&path).unwrap();
            let entry = bytes
                .windows(4)
                .rposition(|window| window == b"PK\x01\x02")
                .unwrap();
            bytes[entry + 10] = 77;
            std::fs::write(&path, bytes).unwrap();
            let source = scan_archive(&path, "").unwrap();
            assert!(has(&source, &["Top"]));
            assert_eq!(source.folders.len(), 1);
            assert_eq!(source.incomplete, missed, "{name}");
        }
    }

    const PROFILE: &str = r#"user_pref("mail.accountmanager.accounts", "account1,account2");
        user_pref("mail.account.account1.server", "server1");
        user_pref("mail.server.server1.directory-rel", "[ProfD]Mail/Local");
        user_pref("mail.server.server1.type", "none");
        user_pref("mail.account.account2.server", "server2");
        user_pref("mail.server.server2.directory-rel", "[ProfD]Mail/pop.example.com");
        user_pref("mail.server.server2.hostname", "pop.example.com");
        user_pref("mail.server.server2.userName", "jane");
        user_pref("mail.server.server2.type", "pop3");"#;

    fn profile(path: &Path) -> migration::ImportInventory {
        match migration::open(path).unwrap() {
            migration::Source::Accounts(inventory) => inventory,
            other => panic!("not a profile: {other:?}"),
        }
    }

    #[test]
    fn a_profile_keeps_its_accounts_and_marks_only_the_store_that_misses_mail() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("prefs.js"), PROFILE).unwrap();
        file(dir.path().join("Mail/pop.example.com/Inbox"));
        // An empty store is still left out.
        std::fs::create_dir_all(dir.path().join("Mail/Local")).unwrap();
        assert_eq!(profile(dir.path()).mail.len(), 1);

        let nested = format!("Mail/Local/{}Bottom", "sub/".repeat(MAX_DEPTH + 1));
        file(dir.path().join(&nested));
        let path = dir.path().join("profile.zip");
        archive(
            &path,
            &[
                ("prefs.js", PROFILE),
                ("Mail/pop.example.com/Inbox", MAIL),
                (&nested, MAIL),
            ],
        );
        for source in [dir.path(), &path] {
            let inventory = profile(source);
            assert_eq!(inventory.accounts.len(), 1);
            let stores = inventory
                .mail
                .iter()
                .map(|store| {
                    let account = store.account.as_deref();
                    (account, store.mail.folders.len(), store.mail.incomplete)
                })
                .collect::<Vec<_>>();
            assert_eq!(stores, [(None, 0, true), (Some("account2"), 1, false)]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_profiles_unreadable_store_costs_it_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("prefs.js"), PROFILE).unwrap();
        file(dir.path().join("Mail/pop.example.com/Inbox"));
        file(dir.path().join("Mail/Local/Inbox"));
        while_unreadable(&dir.path().join("Mail/Local"), || {
            let inventory = profile(dir.path());
            assert_eq!((inventory.accounts.len(), inventory.mail.len()), (1, 2));
            assert_eq!(inventory.mail[0].mail, MailSource::out_of_reach());
            assert!(!inventory.mail[1].mail.incomplete);
        });
    }
}
