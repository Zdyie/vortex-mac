use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use url::Url;
use zip::ZipArchive;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum DeployMethod {
    Clone,
    Symlink,
}

impl fmt::Display for DeployMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Clone => f.write_str("clone"),
            Self::Symlink => f.write_str("symlink"),
        }
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct State {
    pub games: BTreeMap<String, Game>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Game {
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    pub mods: Vec<ModEntry>,
    pub deployed: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModEntry {
    pub name: String,
    pub enabled: bool,
}

pub fn resolve_root(flag: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(dir) = flag {
        return Ok(dir);
    }
    if let Some(env_dir) = std::env::var_os("VORTEX_MAC_HOME")
        && !env_dir.is_empty()
    {
        return Ok(PathBuf::from(env_dir));
    }
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return Ok(PathBuf::from(home).join("Library/Application Support/vortex-mac"));
    }
    Err("cannot determine root directory: set --root or HOME".into())
}

fn validate_name(kind: &str, name: &str) -> Result<(), String> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(format!("invalid {kind} name: {name}"));
    }
    Ok(())
}

fn validate_domain(raw: &str) -> Result<String, String> {
    let lower = raw.to_ascii_lowercase();
    if lower.is_empty()
        || !lower
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(format!("invalid domain name: {raw}"));
    }
    Ok(lower)
}

fn next_tmp_seq() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

fn eq_case_insensitive(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase()
}

fn ci_key(s: &str) -> String {
    s.to_lowercase()
}

fn same_file_identity(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (fs::symlink_metadata(a), fs::symlink_metadata(b)) else {
        return false;
    };
    ma.dev() == mb.dev() && ma.ino() == mb.ino()
}

fn create_private_temp_dir(prefix: &str) -> Result<PathBuf, String> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    for _ in 0..64 {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let candidate = base.join(format!("{prefix}-{pid}-{nanos:x}-{}", next_tmp_seq()));
        match builder.create(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!(
                    "failed to create temp dir {}: {e}",
                    candidate.display()
                ));
            }
        }
    }
    Err("failed to allocate unique temp directory".into())
}

fn lock_state(root: &Path) -> Result<File, String> {
    fs::create_dir_all(root).map_err(|e| format!("failed to create {}: {e}", root.display()))?;
    let lock_path = root.join(".state.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("failed to open {}: {e}", lock_path.display()))?;
    file.lock()
        .map_err(|e| format!("failed to lock {}: {e}", lock_path.display()))?;
    Ok(file)
}

fn lock_state_shared_if_present(root: &Path) -> Result<Option<File>, String> {
    let lock_path = root.join(".state.lock");
    let file = match OpenOptions::new().read(true).open(&lock_path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("failed to open {}: {e}", lock_path.display())),
    };
    file.lock_shared()
        .map_err(|e| format!("failed to lock {}: {e}", lock_path.display()))?;
    Ok(Some(file))
}

pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let mut tmp = PathBuf::new();
    let mut file = None;
    for _ in 0..64 {
        let candidate = path.with_file_name(format!(
            ".{name}.{}.{}.tmp",
            std::process::id(),
            next_tmp_seq()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => {
                tmp = candidate;
                file = Some(f);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("failed to create {}: {e}", candidate.display())),
        }
    }
    let mut file =
        file.ok_or_else(|| format!("failed to create temp file for {}", path.display()))?;
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(format!("failed to write {}: {e}", tmp.display()));
    }
    drop(file);
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("failed to save {}: {e}", path.display())
    })
}

fn plural(count: usize, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("1 {singular}")
    } else {
        format!("{count} {plural}")
    }
}

fn state_path(root: &Path) -> PathBuf {
    root.join("state.json")
}

fn staging_dir(root: &Path, game: &str, mod_name: &str) -> PathBuf {
    root.join("staging").join(game).join(mod_name)
}

pub fn load_state(root: &Path) -> Result<State, String> {
    let path = state_path(root);
    let state: State = match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|e| format!("failed to parse {}: {e}", path.display()))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(State::default()),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    validate_state(&state)?;
    Ok(state)
}

fn validate_state(state: &State) -> Result<(), String> {
    for (game_name, game) in &state.games {
        validate_name("game", game_name)?;
        if let Some(ref dom) = game.domain {
            validate_domain(dom)?;
        }
        for m in &game.mods {
            validate_name("mod", &m.name)?;
        }
        for rel in game.deployed.keys() {
            if sanitize_archive_path(rel)?.is_none() {
                return Err(format!("invalid deployed path in state.json: {rel}"));
            }
        }
    }
    Ok(())
}

fn save_state(root: &Path, state: &State) -> Result<(), String> {
    let mut text =
        serde_json::to_string_pretty(state).map_err(|e| format!("failed to encode state: {e}"))?;
    text.push('\n');
    atomic_write_bytes(&state_path(root), text.as_bytes())
}

struct KnownGame {
    id: &'static str,
    domain: &'static str,
    steam_folder: &'static str,
    target: KnownTarget,
}

enum KnownTarget {
    SteamRelative(&'static str),
    DocumentsRelative(&'static str),
}

const KNOWN_GAMES: &[KnownGame] = &[
    KnownGame {
        id: "baldursgate3",
        domain: "baldursgate3",
        steam_folder: "Baldurs Gate 3",
        target: KnownTarget::DocumentsRelative("Larian Studios/Baldur's Gate 3/Mods"),
    },
    KnownGame {
        id: "hollowknightsilksong",
        domain: "hollowknightsilksong",
        steam_folder: "Hollow Knight Silksong",
        target: KnownTarget::SteamRelative("Hollow Knight Silksong/BepInEx/plugins"),
    },
    KnownGame {
        id: "stardewvalley",
        domain: "stardewvalley",
        steam_folder: "Stardew Valley",
        target: KnownTarget::SteamRelative("Stardew Valley/Contents/MacOS/Mods"),
    },
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredGame {
    pub id: String,
    pub domain: String,
    pub target: PathBuf,
}

pub fn scan_games(
    steam_dir: Option<PathBuf>,
    documents_dir: Option<PathBuf>,
) -> Result<Vec<DiscoveredGame>, String> {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    let steam = match steam_dir {
        Some(dir) => dir,
        None => home
            .as_ref()
            .map(|h| h.join("Library/Application Support/Steam/steamapps/common"))
            .ok_or_else(|| {
                "cannot determine Steam directory: set --steam-dir or HOME".to_string()
            })?,
    };
    let docs = match documents_dir {
        Some(dir) => dir,
        None => home.as_ref().map(|h| h.join("Documents")).ok_or_else(|| {
            "cannot determine Documents directory: set --documents-dir or HOME".to_string()
        })?,
    };

    let mut found = Vec::new();
    for game in KNOWN_GAMES {
        if !steam.join(game.steam_folder).is_dir() {
            continue;
        }
        let target = match game.target {
            KnownTarget::SteamRelative(rel) => steam.join(rel),
            KnownTarget::DocumentsRelative(rel) => docs.join(rel),
        };
        found.push(DiscoveredGame {
            id: game.id.to_string(),
            domain: game.domain.to_string(),
            target,
        });
    }
    Ok(found)
}

pub fn game_scan(
    steam_dir: Option<PathBuf>,
    documents_dir: Option<PathBuf>,
    out: &mut impl io::Write,
) -> Result<(), String> {
    let found = scan_games(steam_dir, documents_dir)?;
    if found.is_empty() {
        return writeln!(out, "no supported games found").map_err(|e| e.to_string());
    }
    for game in found {
        writeln!(
            out,
            "{}\t{}\t{}",
            game.id,
            game.domain,
            game.target.display()
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn game_add(
    root: &Path,
    game: &str,
    target_dir: &str,
    domain: Option<&str>,
    out: &mut impl io::Write,
) -> Result<(), String> {
    validate_name("game", game)?;
    let domain = domain.map(validate_domain).transpose()?;
    let target = Path::new(target_dir);
    if !target.exists() {
        return Err(format!("target directory does not exist: {target_dir}"));
    }
    if !target.is_dir() {
        return Err(format!("target path is not a directory: {target_dir}"));
    }
    let _lock = lock_state(root)?;
    let mut state = load_state(root)?;
    if state.games.keys().any(|k| eq_case_insensitive(k, game)) {
        return Err(format!("game already exists: {game}"));
    }
    if let Some(ref dom) = domain
        && let Some((existing, _)) = state
            .games
            .iter()
            .find(|(_, g)| g.domain.as_deref() == Some(dom.as_str()))
    {
        return Err(format!(
            "domain '{dom}' is already registered to game '{existing}'"
        ));
    }
    state.games.insert(
        game.to_string(),
        Game {
            target: target_dir.to_string(),
            domain: domain.clone(),
            mods: Vec::new(),
            deployed: BTreeMap::new(),
        },
    );
    save_state(root, &state)?;
    match domain {
        Some(dom) => writeln!(out, "added game {game} -> {target_dir} (domain: {dom})")
            .map_err(|e| e.to_string()),
        None => writeln!(out, "added game {game} -> {target_dir}").map_err(|e| e.to_string()),
    }
}

pub fn game_list(root: &Path, out: &mut impl io::Write) -> Result<(), String> {
    let state = load_state(root)?;
    if state.games.is_empty() {
        return writeln!(out, "no games registered").map_err(|e| e.to_string());
    }
    for (name, game) in &state.games {
        let enabled = game.mods.iter().filter(|m| m.enabled).count();
        writeln!(
            out,
            "{name}\t{}\t{} ({enabled} enabled)",
            game.target,
            plural(game.mods.len(), "mod", "mods")
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn game_remove(root: &Path, game: &str, out: &mut impl io::Write) -> Result<(), String> {
    if !root.exists() {
        return Err(format!("game not found: {game}"));
    }
    let _lock = lock_state(root)?;
    let mut state = load_state(root)?;
    let entry = state
        .games
        .get(game)
        .ok_or_else(|| format!("game not found: {game}"))?;
    if !entry.deployed.is_empty() {
        return Err(format!("game '{game}' has deployed files; run purge first"));
    }
    state.games.remove(game);
    save_state(root, &state)?;
    let game_staging = root.join("staging").join(game);
    if game_staging.exists() {
        fs::remove_dir_all(&game_staging)
            .map_err(|e| format!("failed to remove {}: {e}", game_staging.display()))?;
    }
    let game_backups = root.join("backups").join(game);
    if game_backups.exists() {
        fs::remove_dir_all(&game_backups)
            .map_err(|e| format!("failed to remove {}: {e}", game_backups.display()))?;
    }
    writeln!(out, "removed game {game}").map_err(|e| e.to_string())
}

#[derive(Default)]
pub struct InstallOptions<'a> {
    pub name_override: Option<&'a str>,
    pub strip_root: bool,
    pub fomod_defaults: bool,
    pub fomod_select: &'a [String],
    pub fomod_selected_indices: Option<&'a [(usize, usize, usize)]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArchiveKind {
    Zip,
    SevenZ,
    Rar,
}

fn detect_archive_kind(path: &Path) -> Result<ArchiveKind, String> {
    let mut file =
        File::open(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let mut header = [0u8; 8];
    let mut n = 0usize;
    while n < header.len() {
        let read = file
            .read(&mut header[n..])
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        if read == 0 {
            break;
        }
        n += read;
    }
    let magic = &header[..n];
    if magic.starts_with(b"PK\x03\x04")
        || magic.starts_with(b"PK\x05\x06")
        || magic.starts_with(b"PK\x07\x08")
    {
        Ok(ArchiveKind::Zip)
    } else if magic.starts_with(b"7z\xbc\xaf\x27\x1c") {
        Ok(ArchiveKind::SevenZ)
    } else if magic.starts_with(b"Rar!\x1a\x07\x00") || magic.starts_with(b"Rar!\x1a\x07\x01\x00") {
        Ok(ArchiveKind::Rar)
    } else {
        Err(format!(
            "unsupported or corrupt archive: {}",
            path.display()
        ))
    }
}

pub fn mod_install(
    root: &Path,
    game: &str,
    source: &Path,
    opts: InstallOptions<'_>,
    out: &mut impl io::Write,
) -> Result<(), String> {
    let source_meta = match fs::metadata(source) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(format!("source path does not exist: {}", source.display()));
        }
        Err(e) => return Err(format!("failed to inspect {}: {e}", source.display())),
    };
    let source_is_dir = source_meta.is_dir();
    if !source_is_dir && !source_meta.is_file() {
        return Err(format!(
            "source path is not a regular file or directory: {}",
            source.display()
        ));
    }
    if !root.exists() {
        return Err(format!("game not found: {game}"));
    }
    let _lock = lock_state(root)?;
    let mut state = load_state(root)?;
    let game_entry = state
        .games
        .get_mut(game)
        .ok_or_else(|| format!("game not found: {game}"))?;

    let derived = if source_is_dir {
        source.file_name()
    } else {
        source.file_stem()
    }
    .and_then(|s| s.to_str())
    .unwrap_or("");
    let mod_name = opts.name_override.unwrap_or(derived);
    validate_name("mod", mod_name)?;

    if game_entry
        .mods
        .iter()
        .any(|m| eq_case_insensitive(&m.name, mod_name))
    {
        return Err(format!("mod already installed: {mod_name}"));
    }

    let stage = staging_dir(root, game, mod_name);
    if stage.exists() {
        fs::remove_dir_all(&stage)
            .map_err(|e| format!("failed to clear stale staging {}: {e}", stage.display()))?;
    }

    let result = if source_is_dir {
        stage_directory(source, &stage)
    } else {
        match detect_archive_kind(source) {
            Ok(ArchiveKind::Zip) => stage_zip(source, &stage),
            Ok(ArchiveKind::SevenZ) => stage_7z(source, &stage),
            Ok(ArchiveKind::Rar) => stage_rar(source, &stage),
            Err(e) => Err(e),
        }
    };

    let mut count = match result {
        Ok(0) => {
            let _ = fs::remove_dir_all(&stage);
            return Err("no installable files found in source".into());
        }
        Ok(n) => n,
        Err(e) => {
            let _ = fs::remove_dir_all(&stage);
            return Err(e);
        }
    };

    if opts.strip_root
        && let Err(e) = strip_single_root(&stage)
    {
        let _ = fs::remove_dir_all(&stage);
        return Err(e);
    }

    if opts.fomod_defaults || !opts.fomod_select.is_empty() || opts.fomod_selected_indices.is_some()
    {
        match apply_fomod_install(
            &stage,
            opts.fomod_defaults,
            opts.fomod_select,
            opts.fomod_selected_indices,
        ) {
            Ok(0) => {
                let _ = fs::remove_dir_all(&stage);
                return Err("no installable files found in source".into());
            }
            Ok(n) => count = n,
            Err(e) => {
                let _ = fs::remove_dir_all(&stage);
                return Err(e);
            }
        }
    }

    game_entry.mods.push(ModEntry {
        name: mod_name.to_string(),
        enabled: true,
    });
    if let Err(e) = save_state(root, &state) {
        let _ = fs::remove_dir_all(&stage);
        return Err(e);
    }
    writeln!(
        out,
        "installed mod {mod_name} ({})",
        plural(count, "file", "files")
    )
    .map_err(|e| e.to_string())
}

fn strip_single_root(stage: &Path) -> Result<(), String> {
    let entries: Vec<PathBuf> = fs::read_dir(stage)
        .map_err(|e| format!("failed to read {}: {e}", stage.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("failed to read {}: {e}", stage.display()))?
        .into_iter()
        .map(|e| e.path())
        .collect();
    if entries.len() != 1 {
        return Ok(());
    }
    let only = &entries[0];
    let meta = fs::symlink_metadata(only)
        .map_err(|e| format!("failed to inspect {}: {e}", only.display()))?;
    if !meta.is_dir() {
        return Ok(());
    }
    let parent = stage
        .parent()
        .ok_or_else(|| format!("invalid staging directory: {}", stage.display()))?;
    // Move single child out via sibling temp path so Foo/Foo/file never collides.
    let tmp = parent.join(format!(
        ".unwrap.{}.{}.tmp",
        std::process::id(),
        next_tmp_seq()
    ));
    fs::rename(only, &tmp).map_err(|e| format!("failed to unwrap {}: {e}", only.display()))?;
    if let Err(e) = fs::remove_dir(stage) {
        let _ = fs::rename(&tmp, only);
        return Err(format!("failed to replace {}: {e}", stage.display()));
    }
    fs::rename(&tmp, stage).map_err(|e| {
        let _ = fs::remove_dir_all(&tmp);
        format!("failed to finalize {}: {e}", stage.display())
    })
}

// Decompression & response caps to stop zip/7z/rar bombs and oversized API bodies.
const MAX_ARCHIVE_FILES: usize = 100_000;
const MAX_ARCHIVE_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const MAX_DOWNLOAD_BYTES: u64 = MAX_ARCHIVE_BYTES;
const MAX_DOWNLOAD_REDIRECTS: usize = 10;
const MAX_API_RESPONSE_BYTES: u64 = 1024 * 1024;
const MAX_XML_BYTES: u64 = 16 * 1024 * 1024;
const MAX_API_KEY_STDIN_BYTES: u64 = 4096;

struct LimitedWriter<W> {
    inner: W,
    remaining: u64,
    label: &'static str,
}

impl<W> LimitedWriter<W> {
    fn new(inner: W, limit: u64, label: &'static str) -> Self {
        Self {
            inner,
            remaining: limit,
            label,
        }
    }
}

impl<W: Write> Write for LimitedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let len = buf.len() as u64;
        if len > self.remaining {
            return Err(io::Error::other(format!(
                "{} size limit exceeded",
                self.label
            )));
        }
        let n = self.inner.write(buf)?;
        self.remaining = self.remaining.saturating_sub(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn copy_limited(reader: &mut dyn Read, dst: &mut File, remaining: &mut u64) -> io::Result<()> {
    let mut limited = LimitedWriter::new(dst, *remaining, "archive");
    let copied = io::copy(reader, &mut limited)?;
    *remaining = remaining.saturating_sub(copied);
    Ok(())
}

fn stage_7z(archive_path: &Path, stage: &Path) -> Result<usize, String> {
    let file = File::open(archive_path)
        .map_err(|e| format!("failed to open {}: {e}", archive_path.display()))?;
    let mut reader = sevenz_rust2::ArchiveReader::new(file, sevenz_rust2::Password::empty())
        .map_err(|e| format!("failed to read 7z archive {}: {e}", archive_path.display()))?;

    let mut file_entries = 0usize;
    for entry in &reader.archive().files {
        let raw_name = entry.name();
        let is_unix_symlink = entry.has_windows_attributes
            && (entry.windows_attributes & 0x8000) != 0
            && ((entry.windows_attributes >> 16) & 0o170000) == 0o120000;
        let is_reparse = entry.has_windows_attributes && (entry.windows_attributes & 0x0400) != 0;
        if is_unix_symlink || is_reparse {
            return Err(format!("unsafe symlink in archive: {raw_name}"));
        }
        if sanitize_archive_path(raw_name)?.is_some()
            && !entry.is_directory()
            && !entry.is_anti_item
        {
            file_entries += 1;
            if file_entries > MAX_ARCHIVE_FILES {
                return Err(format!(
                    "archive exceeds maximum file count ({MAX_ARCHIVE_FILES})"
                ));
            }
        }
    }

    let mut seen_ci = BTreeSet::new();
    let mut remaining_bytes = MAX_ARCHIVE_BYTES;
    reader
        .for_each_entries(|entry, data| {
            if entry.is_directory() || entry.is_anti_item {
                return Ok(true);
            }
            let Some(rel) = sanitize_archive_path(entry.name())
                .map_err(|e| sevenz_rust2::Error::Other(e.into()))?
            else {
                return Ok(true);
            };
            let dst = stage.join(&rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| sevenz_rust2::Error::Io(e, parent.display().to_string().into()))?;
            }
            let mut out_file = File::create(&dst)
                .map_err(|e| sevenz_rust2::Error::Io(e, dst.display().to_string().into()))?;
            copy_limited(data, &mut out_file, &mut remaining_bytes)
                .map_err(|e| sevenz_rust2::Error::Io(e, entry.name().to_string().into()))?;
            seen_ci.insert(ci_key(&normalize_rel(&rel)));
            Ok(true)
        })
        .map_err(|e| format!("failed to extract {}: {e}", archive_path.display()))?;
    Ok(seen_ci.len())
}

fn stage_rar(archive_path: &Path, stage: &Path) -> Result<usize, String> {
    let read_opts =
        rars::ArchiveReadOptions::default().with_max_total_output_bytes(MAX_ARCHIVE_BYTES);
    let archive = rars::ArchiveReader::read_path_with_options(archive_path, read_opts)
        .map_err(|e| format!("failed to read rar archive {}: {e}", archive_path.display()))?;

    let mut file_entries = 0usize;
    for member in archive.members() {
        let raw = std::str::from_utf8(member.meta.name_bytes())
            .map_err(|_| format!("non-UTF-8 path in archive: {}", member.meta.name_lossy()))?;
        let is_unix_symlink = matches!(member.meta.attr_source(), rars::AttrSource::Unix)
            && (member.meta.file_attr & 0o170000) == 0o120000;
        if member.meta.is_redirection || is_unix_symlink {
            return Err(format!("unsafe symlink in archive: {raw}"));
        }
        if sanitize_archive_path(raw)?.is_some() && !member.meta.is_directory {
            file_entries += 1;
            if file_entries > MAX_ARCHIVE_FILES {
                return Err(format!(
                    "archive exceeds maximum file count ({MAX_ARCHIVE_FILES})"
                ));
            }
        }
    }

    let mut seen_ci = BTreeSet::new();
    archive
        .extract_to_with_options(read_opts, |meta| -> rars::Result<Box<dyn Write>> {
            if meta.is_directory {
                return Ok(Box::new(io::sink()));
            }
            let raw = std::str::from_utf8(meta.name_bytes())
                .map_err(|_| io::Error::other("non-UTF-8 path in archive"))?;
            let Some(rel) = sanitize_archive_path(raw).map_err(io::Error::other)? else {
                return Ok(Box::new(io::sink()));
            };
            let dst = stage.join(&rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            seen_ci.insert(ci_key(&normalize_rel(&rel)));
            Ok(Box::new(File::create(&dst)?))
        })
        .map_err(|e| format!("failed to extract {}: {e}", archive_path.display()))?;
    Ok(seen_ci.len())
}

fn is_macos_junk(parts: &[&str]) -> bool {
    parts.contains(&"__MACOSX") || parts.last().is_some_and(|name| *name == ".DS_Store")
}

pub fn sanitize_archive_path(raw: &str) -> Result<Option<PathBuf>, String> {
    if raw.is_empty() || raw.contains('\0') || raw.starts_with('/') || raw.starts_with('\\') {
        return Err(format!("unsafe path in archive: {raw}"));
    }
    let parts: Vec<&str> = raw.split(['/', '\\']).collect();
    let mut clean = Vec::new();
    for part in parts {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err(format!("unsafe path in archive: {raw}"));
        }
        clean.push(part);
    }
    // Reject Windows drive prefixes (e.g. C:, ./C:) after dropping leading `.` segments.
    if clean
        .first()
        .is_some_and(|first| first.len() >= 2 && first.as_bytes()[1] == b':')
    {
        return Err(format!("unsafe path in archive: {raw}"));
    }
    if clean.is_empty() || is_macos_junk(&clean) {
        return Ok(None);
    }
    let mut rel = PathBuf::new();
    for part in clean {
        rel.push(part);
    }
    Ok(Some(rel))
}

fn stage_zip(archive_path: &Path, stage: &Path) -> Result<usize, String> {
    let file = File::open(archive_path)
        .map_err(|e| format!("failed to open {}: {e}", archive_path.display()))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|e| format!("failed to read zip archive {}: {e}", archive_path.display()))?;

    // Pre-validate every zip entry before writing any files to staging.
    let mut file_entries = 0usize;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| format!("failed to read zip entry #{i}: {e}"))?;
        let raw_name = entry
            .name()
            .map_err(|e| format!("invalid zip entry name #{i}: {e}"))?
            .into_owned();
        if entry
            .unix_mode()
            .is_some_and(|mode| (mode & 0o170000) == 0o120000)
        {
            return Err(format!("unsafe symlink in archive: {raw_name}"));
        }
        if sanitize_archive_path(&raw_name)?.is_some() && !entry.is_dir() {
            file_entries += 1;
            if file_entries > MAX_ARCHIVE_FILES {
                return Err(format!(
                    "archive exceeds maximum file count ({MAX_ARCHIVE_FILES})"
                ));
            }
        }
    }

    let mut seen_ci = BTreeSet::new();
    let mut remaining_bytes = MAX_ARCHIVE_BYTES;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("failed to read zip entry #{i}: {e}"))?;
        let raw_name = entry
            .name()
            .map_err(|e| format!("invalid zip entry name #{i}: {e}"))?
            .into_owned();
        let Some(rel) = sanitize_archive_path(&raw_name)? else {
            continue;
        };
        if entry.is_dir() {
            continue;
        }
        let dst = stage.join(&rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        let mut out_file =
            File::create(&dst).map_err(|e| format!("failed to create {}: {e}", dst.display()))?;
        copy_limited(&mut entry, &mut out_file, &mut remaining_bytes)
            .map_err(|e| format!("failed to extract {raw_name}: {e}"))?;
        seen_ci.insert(ci_key(&normalize_rel(&rel)));
    }
    Ok(seen_ci.len())
}

fn stage_directory(source: &Path, stage: &Path) -> Result<usize, String> {
    let canon_root = fs::canonicalize(source)
        .map_err(|e| format!("failed to resolve {}: {e}", source.display()))?;
    let mut count = 0usize;
    let mut remaining_bytes = MAX_ARCHIVE_BYTES;
    let mut ancestors = vec![canon_root.clone()];
    copy_dir_checked(
        &canon_root,
        source,
        Path::new(""),
        stage,
        &mut ancestors,
        &mut count,
        &mut remaining_bytes,
    )?;
    Ok(count)
}

fn copy_dir_checked(
    canon_root: &Path,
    current: &Path,
    rel_prefix: &Path,
    stage: &Path,
    ancestors: &mut Vec<PathBuf>,
    count: &mut usize,
    remaining_bytes: &mut u64,
) -> Result<(), String> {
    let mut entries: Vec<PathBuf> = fs::read_dir(current)
        .map_err(|e| format!("failed to read {}: {e}", current.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("failed to read {}: {e}", current.display()))?
        .into_iter()
        .map(|e| e.path())
        .collect();
    entries.sort();

    for path in entries {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return Err(format!("non-UTF-8 path in source: {}", path.display()));
        };
        if name == "__MACOSX" || name == ".DS_Store" {
            continue;
        }
        let rel = rel_prefix.join(name);
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("failed to inspect {}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            let resolved = fs::canonicalize(&path)
                .map_err(|_| format!("unsafe symlink in directory: {}", normalize_rel(&rel)))?;
            if !resolved.starts_with(canon_root) {
                return Err(format!(
                    "unsafe symlink in directory: {}",
                    normalize_rel(&rel)
                ));
            }
            if resolved.is_dir() {
                if ancestors.contains(&resolved) {
                    return Err(format!(
                        "symlink cycle in directory: {}",
                        normalize_rel(&rel)
                    ));
                }
                ancestors.push(resolved.clone());
                let res = copy_dir_checked(
                    canon_root,
                    &resolved,
                    &rel,
                    stage,
                    ancestors,
                    count,
                    remaining_bytes,
                );
                ancestors.pop();
                res?;
            } else if resolved.is_file() {
                if *count >= MAX_ARCHIVE_FILES {
                    return Err(format!(
                        "source exceeds maximum file count ({MAX_ARCHIVE_FILES})"
                    ));
                }
                copy_staged_file_limited(&resolved, &stage.join(&rel), remaining_bytes)?;
                *count += 1;
            }
        } else if meta.is_dir() {
            copy_dir_checked(
                canon_root,
                &path,
                &rel,
                stage,
                ancestors,
                count,
                remaining_bytes,
            )?;
        } else if meta.is_file() {
            if *count >= MAX_ARCHIVE_FILES {
                return Err(format!(
                    "source exceeds maximum file count ({MAX_ARCHIVE_FILES})"
                ));
            }
            copy_staged_file_limited(&path, &stage.join(&rel), remaining_bytes)?;
            *count += 1;
        }
    }
    Ok(())
}

fn copy_staged_file_limited(
    src: &Path,
    dst: &Path,
    remaining_bytes: &mut u64,
) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let mut reader =
        File::open(src).map_err(|e| format!("failed to open {}: {e}", src.display()))?;
    let mut writer =
        File::create(dst).map_err(|e| format!("failed to create {}: {e}", dst.display()))?;
    copy_limited(&mut reader, &mut writer, remaining_bytes)
        .map_err(|e| format!("failed to copy {}: {e}", src.display()))
}

fn copy_staged_file(src: &Path, dst: &Path) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    fs::copy(src, dst).map_err(|e| format!("failed to copy {}: {e}", src.display()))?;
    Ok(())
}

pub fn mod_list(root: &Path, game: &str, out: &mut impl io::Write) -> Result<(), String> {
    let state = load_state(root)?;
    let game_entry = state
        .games
        .get(game)
        .ok_or_else(|| format!("game not found: {game}"))?;
    if game_entry.mods.is_empty() {
        return writeln!(out, "no mods installed for {game}").map_err(|e| e.to_string());
    }
    for (idx, m) in game_entry.mods.iter().enumerate() {
        let status = if m.enabled { "enabled" } else { "disabled" };
        writeln!(out, "{}\t{status}\t{}", idx + 1, m.name).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn mod_set_enabled(
    root: &Path,
    game: &str,
    mod_name: &str,
    enabled: bool,
    out: &mut impl io::Write,
) -> Result<(), String> {
    if !root.exists() {
        return Err(format!("game not found: {game}"));
    }
    let _lock = lock_state(root)?;
    let mut state = load_state(root)?;
    let game_entry = state
        .games
        .get_mut(game)
        .ok_or_else(|| format!("game not found: {game}"))?;
    let entry = game_entry
        .mods
        .iter_mut()
        .find(|m| m.name == mod_name)
        .ok_or_else(|| format!("mod not found: {mod_name}"))?;
    entry.enabled = enabled;
    save_state(root, &state)?;
    let verb = if enabled { "enabled" } else { "disabled" };
    writeln!(out, "{verb} mod {mod_name}").map_err(|e| e.to_string())
}

pub fn mod_order(
    root: &Path,
    game: &str,
    mod_name: &str,
    priority: usize,
    out: &mut impl io::Write,
) -> Result<(), String> {
    if !root.exists() {
        return Err(format!("game not found: {game}"));
    }
    let _lock = lock_state(root)?;
    let mut state = load_state(root)?;
    let game_entry = state
        .games
        .get_mut(game)
        .ok_or_else(|| format!("game not found: {game}"))?;
    let idx = game_entry
        .mods
        .iter()
        .position(|m| m.name == mod_name)
        .ok_or_else(|| format!("mod not found: {mod_name}"))?;
    let len = game_entry.mods.len();
    if priority == 0 || priority > len {
        return Err(format!("priority {priority} out of range (1..={len})"));
    }
    let item = game_entry.mods.remove(idx);
    game_entry.mods.insert(priority - 1, item);
    save_state(root, &state)?;
    writeln!(out, "moved mod {mod_name} to priority {priority}").map_err(|e| e.to_string())
}

pub fn mod_remove(
    root: &Path,
    game: &str,
    mod_name: &str,
    out: &mut impl io::Write,
) -> Result<(), String> {
    if !root.exists() {
        return Err(format!("game not found: {game}"));
    }
    let _lock = lock_state(root)?;
    let mut state = load_state(root)?;
    let game_entry = state
        .games
        .get_mut(game)
        .ok_or_else(|| format!("game not found: {game}"))?;
    let idx = game_entry
        .mods
        .iter()
        .position(|m| m.name == mod_name)
        .ok_or_else(|| format!("mod not found: {mod_name}"))?;
    if game_entry.deployed.values().any(|owner| owner == mod_name) {
        return Err(format!(
            "mod '{mod_name}' is currently deployed; run purge or re-deploy first"
        ));
    }
    game_entry.mods.remove(idx);
    save_state(root, &state)?;
    let stage = staging_dir(root, game, mod_name);
    if stage.exists() {
        fs::remove_dir_all(&stage)
            .map_err(|e| format!("failed to remove {}: {e}", stage.display()))?;
    }
    writeln!(out, "removed mod {mod_name}").map_err(|e| e.to_string())
}

fn normalize_rel(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn walk_staged_files(root: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries: Vec<PathBuf> = fs::read_dir(&dir)
            .map_err(|e| format!("failed to read {}: {e}", dir.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("failed to read {}: {e}", dir.display()))?
            .into_iter()
            .map(|e| e.path())
            .collect();
        entries.sort();
        for path in entries {
            let meta = fs::symlink_metadata(&path)
                .map_err(|e| format!("failed to inspect {}: {e}", path.display()))?;
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                let rel = path
                    .strip_prefix(root)
                    .map_err(|e| format!("path error: {e}"))?;
                out.push((normalize_rel(rel), path));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConflictEntry {
    pub path: String,
    pub winner: String,
    pub mods: Vec<String>,
}

pub fn mod_staged_info(
    root: &Path,
    game: &str,
    mod_name: &str,
) -> Result<(Vec<String>, u64), String> {
    validate_name("game", game)?;
    validate_name("mod", mod_name)?;
    let _lock = lock_state_shared_if_present(root)?;
    let stage = staging_dir(root, game, mod_name);
    let entries = walk_staged_files(&stage)?;
    let mut files = Vec::with_capacity(entries.len());
    let mut total_bytes = 0u64;
    for (rel, full) in entries {
        if let Ok(meta) = fs::symlink_metadata(&full) {
            total_bytes = total_bytes.saturating_add(meta.len());
        }
        files.push(rel);
    }
    Ok((files, total_bytes))
}

pub fn game_pending_deploy(root: &Path, game: &str) -> Result<bool, String> {
    let _lock = lock_state_shared_if_present(root)?;
    let state = load_state(root)?;
    let game_entry = state
        .games
        .get(game)
        .ok_or_else(|| format!("game not found: {game}"))?;

    let mut desired: BTreeMap<String, String> = BTreeMap::new();
    for m in game_entry.mods.iter().filter(|m| m.enabled) {
        let stage = staging_dir(root, game, &m.name);
        for (rel, _) in walk_staged_files(&stage)? {
            desired.insert(ci_key(&rel), m.name.clone());
        }
    }

    let mut deployed_ci: BTreeMap<String, String> = BTreeMap::new();
    for (rel, owner) in &game_entry.deployed {
        deployed_ci.insert(ci_key(rel), owner.clone());
    }

    Ok(desired != deployed_ci)
}

pub fn detect_conflicts(root: &Path, game: &str) -> Result<Vec<ConflictEntry>, String> {
    let _lock = lock_state_shared_if_present(root)?;
    let state = load_state(root)?;
    let game_entry = state
        .games
        .get(game)
        .ok_or_else(|| format!("game not found: {game}"))?;

    // Group case-insensitively for macOS APFS compatibility; keep highest-priority mod's casing.
    let mut claims: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    for m in game_entry.mods.iter().filter(|m| m.enabled) {
        let stage = staging_dir(root, game, &m.name);
        for (rel, _) in walk_staged_files(&stage)? {
            let entry = claims
                .entry(ci_key(&rel))
                .or_insert_with(|| (rel.clone(), Vec::new()));
            entry.0 = rel;
            if entry.1.last().map(String::as_str) != Some(m.name.as_str()) {
                entry.1.push(m.name.clone());
            }
        }
    }

    let mut out = Vec::new();
    for (_key, (rel, owners)) in claims {
        if owners.len() < 2 {
            continue;
        }
        if let Some(winner) = owners.last().cloned() {
            out.push(ConflictEntry {
                path: rel,
                winner,
                mods: owners,
            });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

pub fn conflicts(root: &Path, game: &str, out: &mut impl io::Write) -> Result<(), String> {
    let list = detect_conflicts(root, game)?;
    if list.is_empty() {
        return writeln!(out, "no conflicts").map_err(|e| e.to_string());
    }
    for entry in list {
        writeln!(
            out,
            "{}\twinner={}\tmods={}",
            entry.path,
            entry.winner,
            entry.mods.join(",")
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn deploy(
    root: &Path,
    game: &str,
    method: DeployMethod,
    out: &mut impl io::Write,
) -> Result<(), String> {
    if !root.exists() {
        return Err(format!("game not found: {game}"));
    }
    let _lock = lock_state(root)?;
    let mut state = load_state(root)?;
    let game_entry = state
        .games
        .get_mut(game)
        .ok_or_else(|| format!("game not found: {game}"))?;

    let target = PathBuf::from(&game_entry.target);
    if !target.is_dir() {
        return Err(format!(
            "target directory does not exist: {}",
            game_entry.target
        ));
    }

    // Deduplicate desired files case-insensitively so higher-priority mods win on APFS.
    let mut desired_ci: BTreeMap<String, (String, String, PathBuf)> = BTreeMap::new();
    for m in game_entry.mods.iter().filter(|m| m.enabled) {
        let stage = staging_dir(root, game, &m.name);
        for (rel, src) in walk_staged_files(&stage)? {
            desired_ci.insert(ci_key(&rel), (rel, m.name.clone(), src));
        }
    }
    let desired: BTreeMap<String, (String, PathBuf)> = desired_ci
        .into_values()
        .map(|(rel, mod_name, src)| (rel, (mod_name, src)))
        .collect();

    let deployed_by_ci: BTreeMap<String, String> = game_entry
        .deployed
        .keys()
        .map(|k| (ci_key(k), k.clone()))
        .collect();

    // Pre-flight check: never overwrite an unmanaged file or traverse a symlinked parent dir.
    for rel in desired.keys() {
        let mut cur = target.clone();
        let parts: Vec<&str> = rel.split('/').collect();
        if parts.len() > 1 {
            for (idx, comp) in parts[..parts.len() - 1].iter().enumerate() {
                cur.push(comp);
                if let Ok(meta) = cur.symlink_metadata() {
                    let ancestor = parts[..=idx].join("/");
                    if meta.file_type().is_symlink() {
                        return Err(format!(
                            "refusing to traverse symlink directory in target: {ancestor}"
                        ));
                    }
                    if !meta.is_dir() {
                        return Err(format!("refusing to overwrite unmanaged file: {ancestor}"));
                    }
                }
            }
        }
        let dst = target.join(rel);
        if dst.symlink_metadata().is_ok() {
            let is_managed = game_entry.deployed.contains_key(rel)
                || deployed_by_ci
                    .get(&ci_key(rel))
                    .is_some_and(|old_rel| same_file_identity(&dst, &target.join(old_rel)));
            if !is_managed {
                return Err(format!("refusing to overwrite unmanaged file: {rel}"));
            }
        }
    }
    // Pre-flight BG3 metadata/XML parsing before touching <target_dir>.
    let is_bg3 = game_entry.domain.as_deref() == Some("baldursgate3");
    let bg3_plan = if is_bg3 {
        bg3_prepare_deploy(root, game, &target, &game_entry.mods)?
    } else {
        None
    };

    // Remove previously tracked files first; persist truthful remaining set if removal fails.
    let mut remaining_prev = game_entry.deployed.clone();
    for rel in game_entry.deployed.keys() {
        let dst = target.join(rel);
        match fs::remove_file(&dst) {
            Ok(()) => {
                prune_empty_parents(dst.parent(), &target);
                remaining_prev.remove(rel);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                prune_empty_parents(dst.parent(), &target);
                remaining_prev.remove(rel);
            }
            Err(e) => {
                game_entry.deployed = remaining_prev;
                let _ = save_state(root, &state);
                return Err(format!("failed to remove {}: {e}", dst.display()));
            }
        }
    }

    let mut new_deployed = BTreeMap::new();
    let deploy_step: Result<(), String> = (|| {
        for (rel, (mod_name, src)) in desired {
            let dst = target.join(&rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
            }
            match method {
                DeployMethod::Clone => {
                    reflink_copy::reflink_or_copy(&src, &dst)
                        .map_err(|e| format!("failed to deploy {rel}: {e}"))?;
                }
                DeployMethod::Symlink => {
                    let abs_src = std::path::absolute(&src)
                        .map_err(|e| format!("failed to resolve {}: {e}", src.display()))?;
                    std::os::unix::fs::symlink(&abs_src, &dst)
                        .map_err(|e| format!("failed to symlink {rel}: {e}"))?;
                }
            }
            new_deployed.insert(rel, mod_name);
        }
        if let Some(plan) = bg3_plan {
            bg3_commit_deploy(root, game, plan)?;
        }
        Ok(())
    })();

    if let Err(err) = deploy_step {
        let still_on_disk = rollback_deployed_files(&target, &new_deployed);
        if is_bg3 && still_on_disk.is_empty() {
            let _ = bg3_restore_on_purge(root, game, &target);
        }
        game_entry.deployed = still_on_disk;
        let _ = save_state(root, &state);
        return Err(err);
    }

    let deployed_count = new_deployed.len();
    let target_display = game_entry.target.clone();
    game_entry.deployed = new_deployed.clone();
    if let Err(err) = save_state(root, &state) {
        let _ = rollback_deployed_files(&target, &new_deployed);
        if is_bg3 {
            let _ = bg3_restore_on_purge(root, game, &target);
        }
        return Err(err);
    }
    writeln!(
        out,
        "deployed {} to {target_display} ({method})",
        plural(deployed_count, "file", "files")
    )
    .map_err(|e| e.to_string())
}

fn rollback_deployed_files(
    target: &Path,
    deployed: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut still_on_disk = BTreeMap::new();
    for (rel, owner) in deployed {
        let dst = target.join(rel);
        match fs::remove_file(&dst) {
            Ok(()) => prune_empty_parents(dst.parent(), target),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                prune_empty_parents(dst.parent(), target);
            }
            Err(_) => {
                still_on_disk.insert(rel.clone(), owner.clone());
            }
        }
    }
    still_on_disk
}

pub fn purge(root: &Path, game: &str, out: &mut impl io::Write) -> Result<(), String> {
    if !root.exists() {
        return Err(format!("game not found: {game}"));
    }
    let _lock = lock_state(root)?;
    let mut state = load_state(root)?;
    let game_entry = state
        .games
        .get_mut(game)
        .ok_or_else(|| format!("game not found: {game}"))?;

    let target = PathBuf::from(&game_entry.target);
    let count = game_entry.deployed.len();
    remove_tracked_files(&target, game_entry.deployed.keys())?;
    if game_entry.domain.as_deref() == Some("baldursgate3") {
        bg3_restore_on_purge(root, game, &target)?;
    }
    let target_display = game_entry.target.clone();
    game_entry.deployed.clear();
    save_state(root, &state)?;
    writeln!(
        out,
        "purged {} from {target_display}",
        plural(count, "file", "files")
    )
    .map_err(|e| e.to_string())
}

fn remove_tracked_files<'a>(
    target: &Path,
    rels: impl Iterator<Item = &'a String>,
) -> Result<(), String> {
    for rel in rels {
        let dst = target.join(rel);
        match fs::remove_file(&dst) {
            Ok(()) => prune_empty_parents(dst.parent(), target),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                prune_empty_parents(dst.parent(), target);
            }
            Err(e) => return Err(format!("failed to remove {}: {e}", dst.display())),
        }
    }
    Ok(())
}

fn prune_empty_parents(mut dir: Option<&Path>, stop_at: &Path) {
    while let Some(cur) = dir {
        if cur == stop_at {
            break;
        }
        match fs::remove_dir(cur) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => break,
        }
        dir = cur.parent();
    }
}

// --- Phase 2: Auth, NXM links, Nexus API, and Downloads watcher ---

pub const NEXUS_API_BASE: &str = "https://api.nexusmods.com";

fn auth_key_path(root: &Path) -> PathBuf {
    root.join("auth.key")
}

pub fn auth_set(
    root: &Path,
    key_arg: Option<&str>,
    out: &mut impl io::Write,
) -> Result<(), String> {
    let raw = match key_arg {
        Some(k) => k.to_string(),
        None => {
            let mut buf = String::new();
            io::stdin()
                .take(MAX_API_KEY_STDIN_BYTES + 1)
                .read_to_string(&mut buf)
                .map_err(|e| format!("failed to read api key from stdin: {e}"))?;
            if buf.len() as u64 > MAX_API_KEY_STDIN_BYTES {
                return Err("api key input exceeds maximum length".into());
            }
            buf
        }
    };
    let key = raw.trim();
    if key.is_empty() {
        return Err("api key must not be empty".into());
    }
    fs::create_dir_all(root).map_err(|e| format!("failed to create {}: {e}", root.display()))?;
    let tmp = root.join(format!(
        ".auth.key.{}.{}.tmp",
        std::process::id(),
        next_tmp_seq()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| format!("failed to create {}: {e}", tmp.display()))?;
    file.write_all(key.as_bytes())
        .and_then(|()| file.write_all(b"\n"))
        .and_then(|()| file.sync_all())
        .map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("failed to write api key: {e}")
        })?;
    drop(file);
    fs::rename(&tmp, auth_key_path(root)).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("failed to save auth.key: {e}")
    })?;
    writeln!(out, "saved nexus api key").map_err(|e| e.to_string())
}

pub fn load_api_key(root: &Path) -> Result<Option<String>, String> {
    if let Ok(env_key) = std::env::var("NEXUS_API_KEY") {
        let trimmed = env_key.trim();
        if !trimmed.is_empty() {
            return Ok(Some(trimmed.to_string()));
        }
    }
    let path = auth_key_path(root);
    match fs::read_to_string(&path) {
        Ok(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("failed to read {}: {e}", path.display())),
    }
}

pub fn auth_status(root: &Path, out: &mut impl io::Write) -> Result<(), String> {
    let status = if load_api_key(root)?.is_some() {
        "configured"
    } else {
        "not configured"
    };
    writeln!(out, "nexus api key: {status}").map_err(|e| e.to_string())
}

pub fn auth_clear(root: &Path, out: &mut impl io::Write) -> Result<(), String> {
    let path = auth_key_path(root);
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("failed to remove {}: {e}", path.display())),
    }
    writeln!(out, "cleared nexus api key").map_err(|e| e.to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NxmLink {
    pub domain: String,
    pub mod_id: u64,
    pub file_id: u64,
    pub key: Option<String>,
    pub expires: Option<u64>,
    pub user_id: Option<u64>,
}

pub fn parse_nxm_url(raw: &str) -> Result<NxmLink, String> {
    let parsed = Url::parse(raw).map_err(|e| format!("invalid nxm url: {e}"))?;
    if parsed.scheme() != "nxm" {
        return Err("invalid nxm url: scheme must be nxm".into());
    }
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "invalid nxm url: missing game domain".to_string())?;
    let domain = validate_domain(host)
        .map_err(|_| format!("invalid nxm url: invalid game domain '{host}'"))?;

    let segments: Vec<&str> = parsed
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    let [mods_kw, mod_str, files_kw, file_str] = segments.as_slice() else {
        return Err("invalid nxm url: expected /mods/<mod_id>/files/<file_id>".into());
    };
    if *mods_kw != "mods" || *files_kw != "files" {
        return Err("invalid nxm url: expected /mods/<mod_id>/files/<file_id>".into());
    }
    let mod_id: u64 = mod_str
        .parse()
        .ok()
        .filter(|&id| id > 0)
        .ok_or_else(|| format!("invalid nxm url: invalid mod_id '{mod_str}'"))?;
    let file_id: u64 = file_str
        .parse()
        .ok()
        .filter(|&id| id > 0)
        .ok_or_else(|| format!("invalid nxm url: invalid file_id '{file_str}'"))?;

    let mut key = None;
    let mut expires = None;
    let mut user_id = None;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "key" if !v.is_empty() => key = Some(v.into_owned()),
            "expires" if !v.is_empty() => {
                expires = Some(
                    v.parse()
                        .map_err(|_| format!("invalid nxm url: invalid expires '{v}'"))?,
                );
            }
            "user_id" if !v.is_empty() => {
                user_id = Some(
                    v.parse()
                        .map_err(|_| format!("invalid nxm url: invalid user_id '{v}'"))?,
                );
            }
            _ => {}
        }
    }
    Ok(NxmLink {
        domain,
        mod_id,
        file_id,
        key,
        expires,
        user_id,
    })
}

pub fn nxm_parse(raw: &str, out: &mut impl io::Write) -> Result<(), String> {
    let link = parse_nxm_url(raw)?;
    writeln!(out, "domain={}", link.domain).map_err(|e| e.to_string())?;
    writeln!(out, "mod_id={}", link.mod_id).map_err(|e| e.to_string())?;
    writeln!(out, "file_id={}", link.file_id).map_err(|e| e.to_string())?;
    if let Some(key) = link.key {
        writeln!(out, "key={key}").map_err(|e| e.to_string())?;
    }
    if let Some(expires) = link.expires {
        writeln!(out, "expires={expires}").map_err(|e| e.to_string())?;
    }
    if let Some(user_id) = link.user_id {
        writeln!(out, "user_id={user_id}").map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct NexusDownloadLink {
    #[serde(rename = "URI")]
    uri: String,
}

fn percent_decode_path_segment(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn sanitize_download_filename(uri: &str, mod_id: u64, file_id: u64) -> String {
    if let Ok(parsed) = Url::parse(uri)
        && let Some(raw_name) = parsed.path_segments().and_then(|mut s| s.next_back())
        && !raw_name.is_empty()
    {
        let decoded = percent_decode_path_segment(raw_name);
        let cleaned: String = decoded
            .chars()
            .filter(|c| !matches!(c, '/' | '\\' | '\0') && !c.is_control())
            .collect();
        let cleaned = cleaned.trim_start_matches('.');
        if !cleaned.is_empty() {
            return cleaned.to_string();
        }
    }
    format!("mod-{mod_id}-file-{file_id}.zip")
}

fn resolve_safe_redirect(
    current_url: &str,
    location: &str,
    require_https: bool,
) -> Result<String, String> {
    let base = Url::parse(current_url).map_err(|e| format!("invalid current URL: {e}"))?;
    let next = base
        .join(location)
        .map_err(|e| format!("invalid redirect URL: {e}"))?;
    let allowed = if require_https {
        next.scheme() == "https"
    } else {
        matches!(next.scheme(), "http" | "https")
    };
    if !allowed {
        return Err(format!(
            "refusing insecure redirect URL scheme: {}",
            next.scheme()
        ));
    }
    Ok(next.into())
}

fn commit_unique_download(
    downloads_dir: &Path,
    archive_tmp: &Path,
    filename: &str,
    mod_id: u64,
    file_id: u64,
) -> Result<PathBuf, String> {
    let name_path = Path::new(filename);
    let stem = name_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("mod");
    let ext = name_path.extension().and_then(|e| e.to_str());
    let format_variant = |suffix: &str| match ext {
        Some(e) if !e.is_empty() => format!("{stem}-{suffix}.{e}"),
        _ => format!("{stem}-{suffix}"),
    };

    let mut candidates = vec![
        downloads_dir.join(filename),
        downloads_dir.join(format_variant(&format!("{mod_id}-{file_id}"))),
    ];
    for _ in 0..64 {
        candidates.push(downloads_dir.join(format_variant(&format!(
            "{mod_id}-{file_id}-{}",
            next_tmp_seq()
        ))));
    }

    for candidate in candidates {
        match fs::hard_link(archive_tmp, &candidate) {
            Ok(()) => {
                let _ = fs::remove_file(archive_tmp);
                return Ok(candidate);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                if candidate.exists() {
                    continue;
                }
                fs::rename(archive_tmp, &candidate).map_err(|re| {
                    let _ = fs::remove_file(archive_tmp);
                    format!("failed to save {}: {re}", candidate.display())
                })?;
                return Ok(candidate);
            }
            Err(e) => {
                let _ = fs::remove_file(archive_tmp);
                return Err(format!("failed to save {}: {e}", candidate.display()));
            }
        }
    }
    let _ = fs::remove_file(archive_tmp);
    Err(format!(
        "failed to allocate unique download filename for {filename}"
    ))
}

fn ureq_fetch(
    api_agent: &ureq::Agent,
    download_agent: &ureq::Agent,
    url: &str,
    api_key: Option<&str>,
    require_https_redirects: bool,
    dst: &mut dyn Write,
) -> Result<u16, String> {
    let ua = format!("vortex-mac/{}", env!("CARGO_PKG_VERSION"));
    if let Some(key) = api_key {
        let mut resp = api_agent
            .get(url)
            .header("User-Agent", &ua)
            .header("apikey", key)
            .call()
            .map_err(|e| format!("HTTP request failed: {e}"))?;
        let status = resp.status().as_u16();
        if status == 200 {
            let mut reader = resp.body_mut().as_reader();
            io::copy(&mut reader, dst).map_err(|e| format!("failed to read HTTP body: {e}"))?;
        }
        return Ok(status);
    }

    let mut current = url.to_string();
    for _ in 0..=MAX_DOWNLOAD_REDIRECTS {
        let mut resp = download_agent
            .get(&current)
            .header("User-Agent", &ua)
            .call()
            .map_err(|e| format!("HTTP request failed: {e}"))?;
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let loc = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| format!("redirect response {status} missing Location header"))?;
            current = resolve_safe_redirect(&current, loc, require_https_redirects)?;
            continue;
        }
        if status == 200 {
            let mut reader = resp.body_mut().as_reader();
            io::copy(&mut reader, dst).map_err(|e| format!("failed to read HTTP body: {e}"))?;
        }
        return Ok(status);
    }
    Err("too many redirects while downloading archive".into())
}

pub fn nxm_handle_with_base(
    root: &Path,
    raw_url: &str,
    deploy_after: bool,
    strip_root: bool,
    api_base: &str,
    out: &mut impl io::Write,
) -> Result<(), String> {
    // Disable auto-redirects on both agents: API never redirects (protects apikey),
    // and downloads manually validate every redirect hop against HTTPS downgrade.
    let api_agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into();
    let download_agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(300)))
        .build()
        .into();
    let require_https = api_base.starts_with("https://");
    nxm_handle_with_fetch(
        root,
        raw_url,
        deploy_after,
        strip_root,
        api_base,
        &mut |url, key, dst| ureq_fetch(&api_agent, &download_agent, url, key, require_https, dst),
        out,
    )
}

pub fn nxm_handle_with_fetch<F>(
    root: &Path,
    raw_url: &str,
    deploy_after: bool,
    strip_root: bool,
    api_base: &str,
    fetch: &mut F,
    out: &mut impl io::Write,
) -> Result<(), String>
where
    F: FnMut(&str, Option<&str>, &mut dyn Write) -> Result<u16, String>,
{
    nxm_handle_with_fetch_capped(
        root,
        raw_url,
        deploy_after,
        strip_root,
        api_base,
        MAX_DOWNLOAD_BYTES,
        fetch,
        out,
    )
}

#[allow(clippy::too_many_arguments)]
fn nxm_handle_with_fetch_capped<F>(
    root: &Path,
    raw_url: &str,
    deploy_after: bool,
    strip_root: bool,
    api_base: &str,
    max_download_bytes: u64,
    fetch: &mut F,
    out: &mut impl io::Write,
) -> Result<(), String>
where
    F: FnMut(&str, Option<&str>, &mut dyn Write) -> Result<u16, String>,
{
    let link = parse_nxm_url(raw_url)?;
    let state = load_state(root)?;
    let (game_name, _) = state
        .games
        .iter()
        .find(|(_, g)| g.domain.as_deref() == Some(link.domain.as_str()))
        .ok_or_else(|| {
            format!(
                "no registered game for Nexus domain '{}'; run: vortex-mac game add <game> <target_dir> --domain {}",
                link.domain, link.domain
            )
        })?;
    let game_name = game_name.clone();

    let api_key = load_api_key(root)?
        .ok_or_else(|| "nexus api key not configured; run: vortex-mac auth set".to_string())?;

    let mut endpoint = Url::parse(&format!(
        "{}/v1/games/{}/mods/{}/files/{}/download_link.json",
        api_base.trim_end_matches('/'),
        link.domain,
        link.mod_id,
        link.file_id
    ))
    .map_err(|e| format!("failed to build Nexus API URL: {e}"))?;
    {
        let mut qp = endpoint.query_pairs_mut();
        if let Some(ref key) = link.key {
            qp.append_pair("key", key);
        }
        if let Some(expires) = link.expires {
            qp.append_pair("expires", &expires.to_string());
        }
    }

    let mut body_bytes = Vec::new();
    let mut limited_body = LimitedWriter::new(
        &mut body_bytes,
        MAX_API_RESPONSE_BYTES,
        "Nexus API response",
    );
    let status = fetch(endpoint.as_str(), Some(&api_key), &mut limited_body)
        .map_err(|e| format!("Nexus API request failed: {e}"))?;

    match status {
        200 => {}
        401 => {
            return Err(
                "Nexus API authentication failed (401); check your key with: vortex-mac auth set"
                    .into(),
            );
        }
        403 => {
            let browser_url = format!(
                "https://www.nexusmods.com/{}/mods/{}?tab=files&file_id={}",
                link.domain, link.mod_id, link.file_id
            );
            return Err(format!(
                "Nexus API download requires Premium (403); download manually at {browser_url} and auto-install with: vortex-mac watch {game_name}"
            ));
        }
        429 => {
            return Err("Nexus API rate limit exceeded (429); try again later".into());
        }
        status => {
            return Err(format!("Nexus API returned HTTP {status}"));
        }
    }

    let links: Vec<NexusDownloadLink> = serde_json::from_slice(&body_bytes)
        .map_err(|e| format!("failed to parse Nexus download links: {e}"))?;
    let download_uri = links
        .into_iter()
        .next()
        .map(|l| l.uri)
        .ok_or_else(|| "Nexus API returned no download mirrors".to_string())?;
    let parsed_dl = Url::parse(&download_uri)
        .map_err(|e| format!("invalid download mirror URL from Nexus API: {e}"))?;
    let allowed_scheme = if api_base.starts_with("https://") {
        parsed_dl.scheme() == "https"
    } else {
        matches!(parsed_dl.scheme(), "http" | "https")
    };
    if !allowed_scheme {
        return Err(format!(
            "refusing insecure download mirror URL scheme: {}",
            parsed_dl.scheme()
        ));
    }

    let downloads_dir = root.join("downloads");
    fs::create_dir_all(&downloads_dir)
        .map_err(|e| format!("failed to create {}: {e}", downloads_dir.display()))?;
    let filename = sanitize_download_filename(&download_uri, link.mod_id, link.file_id);
    let archive_tmp = downloads_dir.join(format!(
        ".{filename}.{}.{}.tmp",
        std::process::id(),
        next_tmp_seq()
    ));

    let mut out_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&archive_tmp)
        .map_err(|e| format!("failed to create {}: {e}", archive_tmp.display()))?;
    let mut limited_dl = LimitedWriter::new(&mut out_file, max_download_bytes, "download archive");
    let dl_status = match fetch(&download_uri, None, &mut limited_dl) {
        Ok(s) => s,
        Err(e) => {
            drop(out_file);
            let _ = fs::remove_file(&archive_tmp);
            return Err(format!("failed to download archive: {e}"));
        }
    };
    if let Err(e) = out_file.sync_all() {
        drop(out_file);
        let _ = fs::remove_file(&archive_tmp);
        return Err(format!("failed to flush {}: {e}", archive_tmp.display()));
    }
    drop(out_file);
    if dl_status != 200 {
        let _ = fs::remove_file(&archive_tmp);
        return Err(format!("download mirror returned HTTP {dl_status}"));
    }
    let archive_dst = commit_unique_download(
        &downloads_dir,
        &archive_tmp,
        &filename,
        link.mod_id,
        link.file_id,
    )?;

    mod_install(
        root,
        &game_name,
        &archive_dst,
        InstallOptions {
            name_override: None,
            strip_root,
            fomod_defaults: false,
            fomod_select: &[],
            fomod_selected_indices: None,
        },
        out,
    )?;
    if deploy_after {
        deploy(root, &game_name, DeployMethod::Clone, out)?;
    }
    Ok(())
}

fn is_archive_filename(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(ext.to_ascii_lowercase().as_str(), "zip" | "7z" | "rar")
}

pub fn nxm_queue_dir(root: &Path) -> PathBuf {
    root.join("nxm-queue")
}

/// Enqueue a validated nxm:// URL atomically with 0600 permissions for the running GUI.
pub fn enqueue_nxm_url(root: &Path, raw_url: &str) -> Result<(), String> {
    parse_nxm_url(raw_url)?;
    let dir = nxm_queue_dir(root);
    fs::create_dir_all(&dir).map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = next_tmp_seq();
    let name = format!("{stamp:020}-{}-{seq}.nxm", std::process::id());
    let tmp = dir.join(format!(".{name}.tmp"));
    let dst = dir.join(name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| format!("failed to create {}: {e}", tmp.display()))?;
    file.write_all(raw_url.as_bytes())
        .and_then(|()| file.write_all(b"\n"))
        .map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("failed to write nxm queue entry: {e}")
        })?;
    drop(file);
    fs::rename(&tmp, &dst).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("failed to enqueue nxm URL: {e}")
    })
}

/// Drain all queued nxm:// URLs written by the macOS openURL handler.
pub fn drain_nxm_queue(root: &Path) -> Result<Vec<String>, String> {
    let dir = nxm_queue_dir(root);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut paths: Vec<PathBuf> = fs::read_dir(&dir)
        .map_err(|e| format!("failed to read {}: {e}", dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("failed to read {}: {e}", dir.display()))?
        .into_iter()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("nxm"))
        .collect();
    paths.sort();

    let mut urls = Vec::new();
    for path in paths {
        let content = fs::read_to_string(&path);
        let _ = fs::remove_file(&path);
        if let Ok(text) = content {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                urls.push(trimmed.to_string());
            }
        }
    }
    Ok(urls)
}

pub fn snapshot_dir_names(dir: &Path) -> Result<BTreeSet<PathBuf>, String> {
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(dir).map_err(|e| format!("failed to read {}: {e}", dir.display()))? {
        let entry = entry.map_err(|e| format!("failed to read {}: {e}", dir.display()))?;
        names.insert(entry.path());
    }
    Ok(names)
}

#[derive(Default)]
pub struct WatchState {
    pub seen: BTreeSet<PathBuf>,
    pub pending: HashMap<PathBuf, (u64, SystemTime)>,
}

pub fn watch_poll_once(
    root: &Path,
    game: &str,
    dir: &Path,
    deploy_after: bool,
    strip_root: bool,
    watch: &mut WatchState,
    out: &mut impl io::Write,
) -> Result<usize, String> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("failed to read {}: {e}", dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("failed to read {}: {e}", dir.display()))?
        .into_iter()
        .map(|e| e.path())
        .collect();
    entries.sort();

    let mut installed = 0usize;
    for path in entries {
        if watch.seen.contains(&path) || !is_archive_filename(&path) {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 {
            continue;
        }
        let sig = (
            meta.len(),
            meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        );
        // Wait until file size & mtime stay stable across two consecutive polls.
        if watch.pending.get(&path) != Some(&sig) {
            watch.pending.insert(path, sig);
            continue;
        }
        watch.pending.remove(&path);
        watch.seen.insert(path.clone());
        match mod_install(
            root,
            game,
            &path,
            InstallOptions {
                name_override: None,
                strip_root,
                fomod_defaults: false,
                fomod_select: &[],
                fomod_selected_indices: None,
            },
            out,
        ) {
            Ok(()) => {
                installed += 1;
                if deploy_after && let Err(e) = deploy(root, game, DeployMethod::Clone, out) {
                    eprintln!(
                        "warning: deploy failed after installing {}: {e}",
                        path.display()
                    );
                }
            }
            Err(e) => {
                eprintln!("warning: skipped {}: {e}", path.display());
            }
        }
    }
    Ok(installed)
}

pub fn watch_downloads(
    root: &Path,
    game: &str,
    dir_override: Option<PathBuf>,
    deploy_after: bool,
    strip_root: bool,
    out: &mut impl io::Write,
) -> Result<(), String> {
    let state = load_state(root)?;
    if !state.games.contains_key(game) {
        return Err(format!("game not found: {game}"));
    }
    let dir = match dir_override {
        Some(d) => d,
        None => std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join("Downloads"))
            .ok_or_else(|| "cannot determine Downloads directory: set --dir or HOME".to_string())?,
    };
    if !dir.is_dir() {
        return Err(format!("watch directory does not exist: {}", dir.display()));
    }
    let mut watch = WatchState {
        seen: snapshot_dir_names(&dir)?,
        pending: HashMap::new(),
    };
    writeln!(out, "watching {} for game {game}...", dir.display()).map_err(|e| e.to_string())?;
    let _ = out.flush();
    // shortcut: 1s polling loop without OS kqueue/notify crate, stops on Ctrl-C.
    loop {
        std::thread::sleep(Duration::from_secs(1));
        watch_poll_once(root, game, &dir, deploy_after, strip_root, &mut watch, out)?;
        let _ = out.flush();
    }
}

// --- Phase 3: Baldur's Gate 3 modsettings.lsx adapter ---

#[derive(Clone, Debug, PartialEq, Eq)]
struct Bg3Module {
    folder: String,
    md5: String,
    name: String,
    uuid: String,
    version64: String,
}

#[derive(Deserialize)]
struct Bg3InfoFile {
    #[serde(rename = "Mods", default)]
    mods: Vec<Bg3InfoMod>,
}

#[derive(Deserialize)]
struct Bg3InfoMod {
    #[serde(rename = "Folder")]
    folder: String,
    #[serde(rename = "MD5", default)]
    md5: Option<String>,
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "UUID")]
    uuid: String,
    #[serde(rename = "Version", alias = "Version64", default)]
    version: Option<serde_json::Value>,
}

fn bg3_modsettings_path(target: &Path) -> Option<PathBuf> {
    target
        .parent()
        .map(|p| p.join("PlayerProfiles/Public/modsettings.lsx"))
}

fn bg3_backup_path(root: &Path, game: &str) -> PathBuf {
    root.join("backups").join(game).join("modsettings.lsx")
}

fn bg3_created_marker_path(root: &Path, game: &str) -> PathBuf {
    root.join("backups")
        .join(game)
        .join("modsettings.lsx.created")
}

fn parse_bg3_modsettings(xml: &str) -> Result<Vec<Bg3Module>, String> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|e| format!("failed to parse modsettings.lsx: {e}"))?;
    let mut modules = Vec::new();
    for node in doc
        .descendants()
        .filter(|n| n.has_tag_name("node") && n.attribute("id") == Some("ModuleShortDesc"))
    {
        let attr = |id: &str| -> String {
            node.children()
                .find(|c| c.has_tag_name("attribute") && c.attribute("id") == Some(id))
                .and_then(|c| c.attribute("value"))
                .unwrap_or("")
                .to_string()
        };
        let uuid = attr("UUID");
        if uuid.is_empty() {
            continue;
        }
        modules.push(Bg3Module {
            folder: attr("Folder"),
            md5: attr("MD5"),
            name: attr("Name"),
            uuid,
            version64: attr("Version64"),
        });
    }
    Ok(modules)
}

fn read_bg3_info_modules(stage: &Path) -> Result<Vec<Bg3Module>, String> {
    let mut found = Vec::new();
    for (rel, path) in walk_staged_files(stage)? {
        if !rel
            .rsplit('/')
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("info.json"))
        {
            continue;
        }
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let parsed: Bg3InfoFile = serde_json::from_str(&text)
            .map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
        for m in parsed.mods {
            let version64 = match m.version {
                Some(serde_json::Value::String(s)) if !s.is_empty() => s,
                Some(serde_json::Value::Number(n)) => n.to_string(),
                _ => "36028797018963968".to_string(),
            };
            found.push(Bg3Module {
                folder: m.folder,
                md5: m.md5.unwrap_or_default(),
                name: m.name,
                uuid: m.uuid,
                version64,
            });
        }
    }
    Ok(found)
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
    out
}

fn render_bg3_modsettings(modules: &[Bg3Module]) -> String {
    let mut out = String::from(concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        "<save>\n",
        "  <version major=\"4\" minor=\"3\" revision=\"0\" build=\"0\"/>\n",
        "  <region id=\"ModuleSettings\">\n",
        "    <node id=\"root\">\n",
        "      <children>\n",
        "        <node id=\"ModOrder\">\n",
        "          <children>\n",
    ));
    for m in modules {
        out.push_str(&format!(
            concat!(
                "            <node id=\"Module\">\n",
                "              <attribute id=\"UUID\" type=\"FixedString\" value=\"{}\"/>\n",
                "            </node>\n",
            ),
            xml_escape(&m.uuid)
        ));
    }
    out.push_str(concat!(
        "          </children>\n",
        "        </node>\n",
        "        <node id=\"Mods\">\n",
        "          <children>\n",
    ));
    for m in modules {
        out.push_str(&format!(
            concat!(
                "            <node id=\"ModuleShortDesc\">\n",
                "              <attribute id=\"Folder\" type=\"LSString\" value=\"{}\"/>\n",
                "              <attribute id=\"MD5\" type=\"LSString\" value=\"{}\"/>\n",
                "              <attribute id=\"Name\" type=\"LSString\" value=\"{}\"/>\n",
                "              <attribute id=\"UUID\" type=\"FixedString\" value=\"{}\"/>\n",
                "              <attribute id=\"Version64\" type=\"int64\" value=\"{}\"/>\n",
                "            </node>\n",
            ),
            xml_escape(&m.folder),
            xml_escape(&m.md5),
            xml_escape(&m.name),
            xml_escape(&m.uuid),
            xml_escape(&m.version64),
        ));
    }
    out.push_str(concat!(
        "          </children>\n",
        "        </node>\n",
        "      </children>\n",
        "    </node>\n",
        "  </region>\n",
        "</save>\n",
    ));
    out
}

struct Bg3DeployPlan {
    settings_path: PathBuf,
    backup_bytes: Option<Vec<u8>>,
    needs_created_marker: bool,
    rendered_xml: String,
}

fn bg3_prepare_deploy(
    root: &Path,
    game: &str,
    target: &Path,
    mods: &[ModEntry],
) -> Result<Option<Bg3DeployPlan>, String> {
    let Some(settings_path) = bg3_modsettings_path(target) else {
        return Ok(None);
    };
    let mut mod_modules = Vec::new();
    for m in mods.iter().filter(|m| m.enabled) {
        let stage = staging_dir(root, game, &m.name);
        mod_modules.extend(read_bg3_info_modules(&stage)?);
    }

    let backup_path = bg3_backup_path(root, game);
    let marker_path = bg3_created_marker_path(root, game);
    // Do not touch vanilla modsettings.lsx if no enabled mod provides info.json and none was managed.
    if mod_modules.is_empty() && !backup_path.exists() && !marker_path.exists() {
        return Ok(None);
    }

    let mut backup_bytes = None;
    let mut needs_created_marker = false;
    let mut merged = if backup_path.exists() {
        let orig = read_file_capped(&backup_path, MAX_XML_BYTES, "modsettings.lsx")?;
        let orig_xml = decode_xml_bytes(&orig)?;
        parse_bg3_modsettings(&orig_xml)?
    } else if !marker_path.exists() && settings_path.exists() {
        let orig = read_file_capped(&settings_path, MAX_XML_BYTES, "modsettings.lsx")?;
        let orig_xml = decode_xml_bytes(&orig)?;
        let parsed = parse_bg3_modsettings(&orig_xml)?;
        backup_bytes = Some(orig);
        parsed
    } else {
        needs_created_marker = !marker_path.exists();
        vec![Bg3Module {
            folder: "GustavDev".into(),
            md5: String::new(),
            name: "GustavDev".into(),
            uuid: "28ac9ce2-2aba-8cda-b3b5-6e922f71b6b8".into(),
            version64: "144115207403509056".into(),
        }]
    };

    for m in mod_modules {
        if let Some(pos) = merged.iter().position(|existing| existing.uuid == m.uuid) {
            merged.remove(pos);
        }
        merged.push(m);
    }
    Ok(Some(Bg3DeployPlan {
        settings_path,
        backup_bytes,
        needs_created_marker,
        rendered_xml: render_bg3_modsettings(&merged),
    }))
}

fn bg3_commit_deploy(root: &Path, game: &str, plan: Bg3DeployPlan) -> Result<(), String> {
    if let Some(orig) = plan.backup_bytes {
        atomic_write_bytes(&bg3_backup_path(root, game), &orig)?;
    } else if plan.needs_created_marker {
        atomic_write_bytes(&bg3_created_marker_path(root, game), b"")?;
    }
    atomic_write_bytes(&plan.settings_path, plan.rendered_xml.as_bytes())
}

fn bg3_restore_on_purge(root: &Path, game: &str, target: &Path) -> Result<(), String> {
    let Some(settings_path) = bg3_modsettings_path(target) else {
        return Ok(());
    };
    let backup_path = bg3_backup_path(root, game);
    let marker_path = bg3_created_marker_path(root, game);
    if backup_path.exists() {
        let orig = fs::read(&backup_path)
            .map_err(|e| format!("failed to read {}: {e}", backup_path.display()))?;
        atomic_write_bytes(&settings_path, &orig)?;
        fs::remove_file(&backup_path)
            .map_err(|e| format!("failed to remove {}: {e}", backup_path.display()))?;
        prune_empty_parents(backup_path.parent(), root);
    } else if marker_path.exists() {
        match fs::remove_file(&settings_path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("failed to remove {}: {e}", settings_path.display())),
        }
        let _ = fs::remove_file(&marker_path);
        prune_empty_parents(marker_path.parent(), root);
    }
    Ok(())
}

// --- Phase 3: FOMOD XML installer (fomod/ModuleConfig.xml) ---

#[derive(Clone, Debug, Serialize)]
pub struct FomodConfig {
    pub required: Vec<FomodMapping>,
    pub steps: Vec<FomodStep>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FomodStep {
    pub name: String,
    pub groups: Vec<FomodGroup>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FomodGroup {
    pub name: String,
    pub kind: String,
    pub plugins: Vec<FomodPlugin>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FomodPlugin {
    pub name: String,
    pub description: String,
    pub recommended: bool,
    pub files: Vec<FomodMapping>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FomodMapping {
    pub source: String,
    pub destination: String,
    pub is_folder: bool,
}

fn read_file_capped(path: &Path, limit: u64, label: &'static str) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    if bytes.len() as u64 > limit {
        return Err(format!("{label} exceeds maximum size ({limit} bytes)"));
    }
    Ok(bytes)
}

fn decode_xml_bytes(bytes: &[u8]) -> Result<String, String> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (chunks, rem) = rest.as_chunks::<2>();
        if !rem.is_empty() {
            return Err("invalid UTF-16LE XML".into());
        }
        let units: Vec<u16> = chunks.iter().map(|c| u16::from_le_bytes(*c)).collect();
        String::from_utf16(&units).map_err(|e| format!("invalid UTF-16LE XML: {e}"))
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (chunks, rem) = rest.as_chunks::<2>();
        if !rem.is_empty() {
            return Err("invalid UTF-16BE XML".into());
        }
        let units: Vec<u16> = chunks.iter().map(|c| u16::from_be_bytes(*c)).collect();
        String::from_utf16(&units).map_err(|e| format!("invalid UTF-16BE XML: {e}"))
    } else {
        let rest = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        String::from_utf8(rest.to_vec()).map_err(|e| format!("invalid UTF-8 XML: {e}"))
    }
}

fn parse_fomod_mappings(node: roxmltree::Node<'_, '_>) -> Vec<FomodMapping> {
    let mut out = Vec::new();
    for child in node.children().filter(|n| n.is_element()) {
        let is_folder = match child.tag_name().name() {
            "folder" => true,
            "file" => false,
            _ => continue,
        };
        if let Some(source) = child.attribute("source") {
            out.push(FomodMapping {
                source: source.to_string(),
                destination: child.attribute("destination").unwrap_or("").to_string(),
                is_folder,
            });
        }
    }
    out
}

fn parse_fomod_config(xml: &str) -> Result<FomodConfig, String> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|e| format!("failed to parse fomod/ModuleConfig.xml: {e}"))?;
    let root = doc.root_element();

    let mut required = Vec::new();
    if let Some(req) = root
        .children()
        .find(|n| n.has_tag_name("requiredInstallFiles"))
    {
        required.extend(parse_fomod_mappings(req));
    }

    let mut steps = Vec::new();
    if let Some(steps_node) = root.children().find(|n| n.has_tag_name("installSteps")) {
        for step_node in steps_node
            .children()
            .filter(|n| n.has_tag_name("installStep"))
        {
            let step_name = step_node.attribute("name").unwrap_or("Options").to_string();
            let mut groups = Vec::new();
            if let Some(groups_node) = step_node
                .children()
                .find(|n| n.has_tag_name("optionalFileGroups"))
            {
                for group_node in groups_node.children().filter(|n| n.has_tag_name("group")) {
                    let group_name = group_node.attribute("name").unwrap_or("Group").to_string();
                    let kind = group_node
                        .attribute("type")
                        .unwrap_or("SelectAny")
                        .to_string();
                    let mut plugins = Vec::new();
                    if let Some(plugins_node) =
                        group_node.children().find(|n| n.has_tag_name("plugins"))
                    {
                        for pnode in plugins_node.children().filter(|n| n.has_tag_name("plugin")) {
                            let name = pnode.attribute("name").unwrap_or("").to_string();
                            let description = pnode
                                .children()
                                .find(|n| n.has_tag_name("description"))
                                .and_then(|n| n.text())
                                .unwrap_or("")
                                .trim()
                                .to_string();
                            let recommended = pnode
                                .descendants()
                                .find(|n| n.has_tag_name("type"))
                                .and_then(|n| n.attribute("name"))
                                .is_some_and(|t| t.eq_ignore_ascii_case("Recommended"));
                            let files = pnode
                                .children()
                                .find(|n| n.has_tag_name("files"))
                                .map(parse_fomod_mappings)
                                .unwrap_or_default();
                            plugins.push(FomodPlugin {
                                name,
                                description,
                                recommended,
                                files,
                            });
                        }
                    }
                    groups.push(FomodGroup {
                        name: group_name,
                        kind,
                        plugins,
                    });
                }
            }
            steps.push(FomodStep {
                name: step_name,
                groups,
            });
        }
    }

    Ok(FomodConfig { required, steps })
}

fn resolve_ci_path(base: &Path, rel: &Path) -> Option<PathBuf> {
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        let Component::Normal(want) = comp else {
            return None;
        };
        let want_str = want.to_str()?;
        let mut matched = None;
        for entry in fs::read_dir(&cur).ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name();
            if name
                .to_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(want_str))
            {
                matched = Some(entry.path());
                break;
            }
        }
        cur = matched?;
    }
    Some(cur)
}

fn sanitize_fomod_dest(raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() || raw == "." || raw == "/" || raw == "\\" {
        return Ok(PathBuf::new());
    }
    Ok(sanitize_archive_path(raw)?.unwrap_or_default())
}

fn copy_fomod_tree(src: &Path, dst: &Path) -> Result<(), String> {
    let mut entries: Vec<PathBuf> = fs::read_dir(src)
        .map_err(|e| format!("failed to read {}: {e}", src.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("failed to read {}: {e}", src.display()))?
        .into_iter()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for path in entries {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return Err(format!(
                "non-UTF-8 path in FOMOD source: {}",
                path.display()
            ));
        };
        if name == "__MACOSX" || name == ".DS_Store" {
            continue;
        }
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("failed to inspect {}: {e}", path.display()))?;
        let target = dst.join(name);
        if meta.is_dir() {
            copy_fomod_tree(&path, &target)?;
        } else if meta.is_file() {
            copy_staged_file(&path, &target)?;
        }
    }
    Ok(())
}

fn resolve_ci_path_within(base: &Path, rel: &Path) -> Result<Option<PathBuf>, String> {
    let canon_root =
        fs::canonicalize(base).map_err(|e| format!("failed to resolve {}: {e}", base.display()))?;
    let mut cur = base.to_path_buf();
    let mut walked = PathBuf::new();
    for comp in rel.components() {
        let Component::Normal(want) = comp else {
            return Ok(None);
        };
        let Some(want_str) = want.to_str() else {
            return Ok(None);
        };
        let mut matched = None;
        let Ok(rd) = fs::read_dir(&cur) else {
            return Ok(None);
        };
        for entry in rd {
            let Ok(entry) = entry else {
                continue;
            };
            let name = entry.file_name();
            if name
                .to_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(want_str))
            {
                matched = Some(entry.path());
                break;
            }
        }
        let Some(next) = matched else {
            return Ok(None);
        };
        walked.push(want_str);
        let meta = fs::symlink_metadata(&next)
            .map_err(|e| format!("failed to inspect {}: {e}", next.display()))?;
        if meta.file_type().is_symlink() {
            let resolved = fs::canonicalize(&next)
                .map_err(|_| format!("unsafe symlink in directory: {}", normalize_rel(&walked)))?;
            if !resolved.starts_with(&canon_root) {
                return Err(format!(
                    "unsafe symlink in directory: {}",
                    normalize_rel(&walked)
                ));
            }
            cur = resolved;
        } else {
            cur = next;
        }
    }
    let final_meta =
        fs::metadata(&cur).map_err(|e| format!("failed to inspect {}: {e}", cur.display()))?;
    if !final_meta.is_file() {
        return Err(format!("expected regular file: {}", cur.display()));
    }
    let resolved = fs::canonicalize(&cur)
        .map_err(|_| format!("unsafe symlink in directory: {}", normalize_rel(rel)))?;
    if !resolved.starts_with(&canon_root) {
        return Err(format!(
            "unsafe symlink in directory: {}",
            normalize_rel(rel)
        ));
    }
    Ok(Some(resolved))
}

fn apply_fomod_install(
    stage: &Path,
    fomod_defaults: bool,
    fomod_select: &[String],
    fomod_selected_indices: Option<&[(usize, usize, usize)]>,
) -> Result<usize, String> {
    let xml_path = resolve_ci_path_within(stage, Path::new("fomod/ModuleConfig.xml"))?
        .ok_or_else(|| "no fomod/ModuleConfig.xml found in mod source".to_string())?;
    let xml_bytes = read_file_capped(&xml_path, MAX_XML_BYTES, "fomod/ModuleConfig.xml")?;
    let xml = decode_xml_bytes(&xml_bytes)?;
    let config = parse_fomod_config(&xml)?;

    let mut mappings: Vec<FomodMapping> = config.required;
    if let Some(indices) = fomod_selected_indices {
        let index_set: BTreeSet<(usize, usize, usize)> = indices.iter().copied().collect();
        for &(si, gi, pi) in &index_set {
            let valid = config
                .steps
                .get(si)
                .and_then(|s| s.groups.get(gi))
                .and_then(|g| g.plugins.get(pi))
                .is_some();
            if !valid {
                return Err(format!(
                    "fomod option index out of range: ({si}, {gi}, {pi})"
                ));
            }
        }
        for (si, step) in config.steps.iter().enumerate() {
            for (gi, group) in step.groups.iter().enumerate() {
                for (pi, plugin) in group.plugins.iter().enumerate() {
                    if index_set.contains(&(si, gi, pi)) {
                        mappings.extend(plugin.files.iter().cloned());
                    }
                }
            }
        }
    } else {
        let mut matched_selects = BTreeSet::new();

        for step in &config.steps {
            for group in &step.groups {
                let mut picked_any = false;
                for plugin in &group.plugins {
                    if let Some(sel) = fomod_select
                        .iter()
                        .find(|s| s.eq_ignore_ascii_case(&plugin.name))
                    {
                        matched_selects.insert(sel.to_ascii_lowercase());
                        mappings.extend(plugin.files.iter().cloned());
                        picked_any = true;
                    }
                }
                if !picked_any && fomod_defaults {
                    match group.kind.as_str() {
                        "SelectAll" => {
                            for plugin in &group.plugins {
                                mappings.extend(plugin.files.iter().cloned());
                            }
                        }
                        "SelectExactlyOne" | "SelectAtLeastOne" => {
                            if let Some(plugin) = group
                                .plugins
                                .iter()
                                .find(|p| p.recommended)
                                .or_else(|| group.plugins.first())
                            {
                                mappings.extend(plugin.files.iter().cloned());
                            }
                        }
                        "SelectAtMostOne" => {
                            if let Some(plugin) = group.plugins.iter().find(|p| p.recommended) {
                                mappings.extend(plugin.files.iter().cloned());
                            }
                        }
                        _ => {
                            for plugin in group.plugins.iter().filter(|p| p.recommended) {
                                mappings.extend(plugin.files.iter().cloned());
                            }
                        }
                    }
                }
            }
        }

        for sel in fomod_select {
            if !matched_selects.contains(&sel.to_ascii_lowercase()) {
                return Err(format!("fomod option not found: {sel}"));
            }
        }
    }

    let parent = stage
        .parent()
        .ok_or_else(|| format!("invalid staging directory: {}", stage.display()))?;
    let assembled = parent.join(format!(
        ".fomod.{}.{}.tmp",
        std::process::id(),
        next_tmp_seq()
    ));
    fs::create_dir_all(&assembled)
        .map_err(|e| format!("failed to create {}: {e}", assembled.display()))?;

    let copy_res: Result<(), String> = (|| {
        for mapping in mappings {
            let src_rel = sanitize_archive_path(&mapping.source)?
                .ok_or_else(|| format!("invalid fomod source path: {}", mapping.source))?;
            let src_path = resolve_ci_path(stage, &src_rel)
                .ok_or_else(|| format!("fomod source path not found: {}", mapping.source))?;
            let dst_rel = sanitize_fomod_dest(&mapping.destination)?;
            if mapping.is_folder || src_path.is_dir() {
                copy_fomod_tree(&src_path, &assembled.join(&dst_rel))?;
            } else {
                let dst_path = if dst_rel.as_os_str().is_empty() {
                    let fname = src_path
                        .file_name()
                        .ok_or_else(|| format!("invalid fomod source: {}", mapping.source))?;
                    assembled.join(fname)
                } else {
                    assembled.join(&dst_rel)
                };
                copy_staged_file(&src_path, &dst_path)?;
            }
        }
        Ok(())
    })();

    if let Err(e) = copy_res {
        let _ = fs::remove_dir_all(&assembled);
        return Err(e);
    }
    let unique_count = walk_staged_files(&assembled)?.len();

    fs::remove_dir_all(stage).map_err(|e| format!("failed to replace {}: {e}", stage.display()))?;
    fs::rename(&assembled, stage).map_err(|e| {
        let _ = fs::remove_dir_all(&assembled);
        format!("failed to finalize {}: {e}", stage.display())
    })?;
    Ok(unique_count)
}

/// Inspect a mod source (archive or directory) for an embedded fomod/ModuleConfig.xml.
pub fn inspect_fomod(source: &Path, strip_root: bool) -> Result<Option<FomodConfig>, String> {
    let meta = match fs::metadata(source) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(format!("source path does not exist: {}", source.display()));
        }
        Err(e) => return Err(format!("failed to inspect {}: {e}", source.display())),
    };
    if meta.is_dir() {
        if let Some(xml_path) = resolve_ci_path_within(source, Path::new("fomod/ModuleConfig.xml"))?
        {
            let bytes = read_file_capped(&xml_path, MAX_XML_BYTES, "fomod/ModuleConfig.xml")?;
            let xml = decode_xml_bytes(&bytes)?;
            return Ok(Some(parse_fomod_config(&xml)?));
        }
        return Ok(None);
    }
    if !meta.is_file() {
        return Err(format!(
            "source path is not a regular file or directory: {}",
            source.display()
        ));
    }
    let outer = create_private_temp_dir("vortex-mac-fomod-inspect")?;
    let tmp = outer.join("stage");
    if let Err(e) = fs::create_dir(&tmp) {
        let _ = fs::remove_dir_all(&outer);
        return Err(format!("failed to create {}: {e}", tmp.display()));
    }
    let result = (|| {
        let count = match detect_archive_kind(source)? {
            ArchiveKind::Zip => stage_zip(source, &tmp)?,
            ArchiveKind::SevenZ => stage_7z(source, &tmp)?,
            ArchiveKind::Rar => stage_rar(source, &tmp)?,
        };
        if count == 0 {
            return Ok(None);
        }
        if strip_root {
            strip_single_root(&tmp)?;
        }
        let Some(xml_path) = resolve_ci_path_within(&tmp, Path::new("fomod/ModuleConfig.xml"))?
        else {
            return Ok(None);
        };
        let bytes = read_file_capped(&xml_path, MAX_XML_BYTES, "fomod/ModuleConfig.xml")?;
        let xml = decode_xml_bytes(&bytes)?;
        Ok(Some(parse_fomod_config(&xml)?))
    })();
    let _ = fs::remove_dir_all(&outer);
    result
}

#[cfg(test)]
mod lib_tests {
    use super::*;

    #[test]
    fn nxm_queue_enqueue_and_drain_roundtrip() {
        let dir = std::env::temp_dir().join(format!("vortex-mac-q-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let url = "nxm://baldursgate3/mods/100/files/200?key=abc&expires=999";
        enqueue_nxm_url(&dir, url).unwrap();
        assert!(enqueue_nxm_url(&dir, "https://not-nxm.example").is_err());

        let drained = drain_nxm_queue(&dir).unwrap();
        assert_eq!(drained, vec![url.to_string()]);
        assert!(drain_nxm_queue(&dir).unwrap().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    fn test_scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "vortex-mac-lib-{tag}-{}-{}",
            std::process::id(),
            next_tmp_seq()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn concurrent_state_lock_prevents_lost_updates() {
        use std::sync::{Arc, Barrier};

        let dir = test_scratch("lock");
        let root = dir.join("state");
        let game_dir = dir.join("game");
        fs::create_dir_all(&game_dir).unwrap();
        game_add(
            &root,
            "g",
            game_dir.to_str().unwrap(),
            None,
            &mut Vec::new(),
        )
        .unwrap();

        let n = 8usize;
        let mut sources = Vec::new();
        for i in 0..n {
            let src = dir.join(format!("mod_{i}"));
            fs::create_dir_all(&src).unwrap();
            fs::write(src.join(format!("file_{i}.txt")), format!("v{i}")).unwrap();
            sources.push(src);
        }

        let barrier = Arc::new(Barrier::new(n));
        let mut handles = Vec::new();
        for src in sources {
            let r = root.clone();
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                mod_install(&r, "g", &src, InstallOptions::default(), &mut Vec::new())
            }));
        }
        for h in handles {
            h.join().unwrap().unwrap();
        }

        let st = load_state(&root).unwrap();
        assert_eq!(st.games["g"].mods.len(), n);
        assert!(root.join(".state.lock").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deploy_rollback_leaves_no_unmanaged_files_on_mid_deploy_failure() {
        use std::os::unix::fs::PermissionsExt;

        let dir = test_scratch("rollback");
        let root = dir.join("state");
        let target = dir.join("game");
        let mod_src = dir.join("m1");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(mod_src.join("sub")).unwrap();
        fs::write(mod_src.join("sub/a_first.txt"), "first").unwrap();
        fs::write(mod_src.join("z_second.txt"), "second").unwrap();

        game_add(&root, "g", target.to_str().unwrap(), None, &mut Vec::new()).unwrap();
        mod_install(
            &root,
            "g",
            &mod_src,
            InstallOptions::default(),
            &mut Vec::new(),
        )
        .unwrap();

        // Make second staged file unreadable so copy fails mid-deploy after sub/a_first.txt is written.
        let staged_second = root.join("staging/g/m1/z_second.txt");
        fs::set_permissions(&staged_second, fs::Permissions::from_mode(0o000)).unwrap();
        let err = deploy(&root, "g", DeployMethod::Clone, &mut Vec::new()).unwrap_err();
        fs::set_permissions(&staged_second, fs::Permissions::from_mode(0o644)).unwrap();

        assert!(err.contains("failed to deploy z_second.txt"));
        assert!(!target.join("sub/a_first.txt").exists());
        assert!(!target.join("sub").exists());
        assert!(load_state(&root).unwrap().games["g"].deployed.is_empty());

        // Recovery deploy succeeds immediately with zero orphaned unmanaged files.
        deploy(&root, "g", DeployMethod::Clone, &mut Vec::new()).unwrap();
        assert_eq!(
            fs::read_to_string(target.join("sub/a_first.txt")).unwrap(),
            "first"
        );
        assert_eq!(
            fs::read_to_string(target.join("z_second.txt")).unwrap(),
            "second"
        );

        // Manually deleting a tracked file before purge still prunes its empty subdirectory (#12).
        fs::remove_file(target.join("sub/a_first.txt")).unwrap();
        purge(&root, "g", &mut Vec::new()).unwrap();
        assert!(!target.join("sub").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn case_insensitive_names_conflicts_and_redeploy() {
        let dir = test_scratch("ci");
        let root = dir.join("state");
        let target = dir.join("game");
        fs::create_dir_all(&target).unwrap();

        game_add(
            &root,
            "Skyrim",
            target.to_str().unwrap(),
            None,
            &mut Vec::new(),
        )
        .unwrap();
        let dup_game = game_add(
            &root,
            "skyrim",
            target.to_str().unwrap(),
            None,
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(dup_game.contains("game already exists"));

        let mod_a = dir.join("MyMod");
        fs::create_dir_all(mod_a.join("textures")).unwrap();
        fs::write(mod_a.join("textures/sky.dds"), "low").unwrap();
        mod_install(
            &root,
            "Skyrim",
            &mod_a,
            InstallOptions::default(),
            &mut Vec::new(),
        )
        .unwrap();

        // Case-colliding mod name must be rejected without wiping MyMod's staged files.
        let mod_dup = dir.join("other");
        fs::create_dir_all(&mod_dup).unwrap();
        fs::write(mod_dup.join("x.txt"), "x").unwrap();
        let dup_mod = mod_install(
            &root,
            "Skyrim",
            &mod_dup,
            InstallOptions {
                name_override: Some("mymod"),
                ..InstallOptions::default()
            },
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(dup_mod.contains("mod already installed"));
        assert_eq!(
            fs::read_to_string(root.join("staging/Skyrim/MyMod/textures/sky.dds")).unwrap(),
            "low"
        );

        // Deploy lowercase path first, then add case-variant override mod and re-deploy.
        deploy(&root, "Skyrim", DeployMethod::Clone, &mut Vec::new()).unwrap();

        let mod_b = dir.join("OverrideMod");
        fs::create_dir_all(mod_b.join("Textures")).unwrap();
        fs::write(mod_b.join("Textures/Sky.dds"), "high").unwrap();
        mod_install(
            &root,
            "Skyrim",
            &mod_b,
            InstallOptions::default(),
            &mut Vec::new(),
        )
        .unwrap();

        let confs = detect_conflicts(&root, "Skyrim").unwrap();
        assert_eq!(confs.len(), 1);
        assert_eq!(confs[0].path, "Textures/Sky.dds");
        assert_eq!(confs[0].winner, "OverrideMod");
        assert_eq!(confs[0].mods, vec!["MyMod", "OverrideMod"]);

        deploy(&root, "Skyrim", DeployMethod::Clone, &mut Vec::new()).unwrap();
        let st = load_state(&root).unwrap();
        assert_eq!(st.games["Skyrim"].deployed.len(), 1);
        assert_eq!(
            st.games["Skyrim"]
                .deployed
                .get("Textures/Sky.dds")
                .map(String::as_str),
            Some("OverrideMod")
        );
        assert_eq!(
            fs::read_to_string(target.join("Textures/Sky.dds")).unwrap(),
            "high"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn download_size_cap_redirect_downgrade_and_unique_filenames() {
        // 1. HTTPS -> HTTP redirect downgrade is refused.
        let downgrade = resolve_safe_redirect(
            "https://cdn.nexusmods.com/file.zip",
            "http://evil.example/file.zip",
            true,
        )
        .unwrap_err();
        assert!(downgrade.contains("insecure redirect"));
        assert_eq!(
            resolve_safe_redirect("https://cdn.nexusmods.com/a/file.zip", "/b/file.zip", true)
                .unwrap(),
            "https://cdn.nexusmods.com/b/file.zip"
        );

        let dir = test_scratch("dl-cap");
        let root = dir.join("state");
        let game = dir.join("game");
        fs::create_dir_all(&game).unwrap();
        game_add(
            &root,
            "stardew",
            game.to_str().unwrap(),
            Some("stardewvalley"),
            &mut Vec::new(),
        )
        .unwrap();
        auth_set(&root, Some("k"), &mut Vec::new()).unwrap();

        // 2. Oversized download stream is rejected by LimitedWriter and leaves no temp file.
        let base = "https://mock.nexus.local";
        let mut oversized_fetch =
            |url: &str, key: Option<&str>, dst: &mut dyn Write| -> Result<u16, String> {
                if key.is_some() {
                    dst.write_all(format!("[{{\"URI\":\"{base}/Main.zip\"}}]").as_bytes())
                        .map_err(|e| e.to_string())?;
                } else {
                    assert_eq!(url, format!("{base}/Main.zip"));
                    dst.write_all(&[b'Z'; 1024]).map_err(|e| e.to_string())?;
                }
                Ok(200)
            };
        let cap_err = nxm_handle_with_fetch_capped(
            &root,
            "nxm://stardewvalley/mods/1/files/2",
            false,
            false,
            base,
            512,
            &mut oversized_fetch,
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(cap_err.contains("size limit exceeded"));
        let leftover: Vec<_> = fs::read_dir(root.join("downloads"))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(leftover.is_empty());

        // 3. Two distinct mods sharing mirror basename Main.zip do not clobber each other (#6).
        let make_zip = |fname: &str| {
            let mut buf = Vec::new();
            let mut z = zip::ZipWriter::new(io::Cursor::new(&mut buf));
            z.start_file(fname, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(b"ok").unwrap();
            z.finish().unwrap();
            buf
        };
        let z1 = make_zip("one.txt");
        let z2 = make_zip("two.txt");
        let mut call_num = 0usize;
        let mut dup_fetch =
            |_url: &str, key: Option<&str>, dst: &mut dyn Write| -> Result<u16, String> {
                if key.is_some() {
                    dst.write_all(format!("[{{\"URI\":\"{base}/Main.zip\"}}]").as_bytes())
                        .map_err(|e| e.to_string())?;
                } else {
                    call_num += 1;
                    let bytes = if call_num == 1 { &z1 } else { &z2 };
                    dst.write_all(bytes).map_err(|e| e.to_string())?;
                }
                Ok(200)
            };
        nxm_handle_with_fetch(
            &root,
            "nxm://stardewvalley/mods/10/files/20",
            false,
            false,
            base,
            &mut dup_fetch,
            &mut Vec::new(),
        )
        .unwrap();
        nxm_handle_with_fetch(
            &root,
            "nxm://stardewvalley/mods/11/files/22",
            false,
            false,
            base,
            &mut dup_fetch,
            &mut Vec::new(),
        )
        .unwrap();
        assert!(root.join("downloads/Main.zip").exists());
        assert!(root.join("downloads/Main-11-22.zip").exists());
        assert_eq!(load_state(&root).unwrap().games["stardew"].mods.len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_fomod_rejects_escaping_symlink_and_supports_group_scoped_indices() {
        let dir = test_scratch("fomod-sec");
        let outside = dir.join("outside.xml");
        fs::write(&outside, "<config/>").unwrap();

        // Escaping file symlink inside fomod/ must be rejected.
        let evil_file = dir.join("evil-file");
        fs::create_dir_all(evil_file.join("fomod")).unwrap();
        std::os::unix::fs::symlink(&outside, evil_file.join("fomod/ModuleConfig.xml")).unwrap();
        let err1 = inspect_fomod(&evil_file, false).unwrap_err();
        assert!(err1.contains("unsafe symlink"));

        // Escaping directory symlink at fomod/ must also be rejected.
        let outside_dir = dir.join("outside-fomod");
        fs::create_dir_all(&outside_dir).unwrap();
        fs::write(outside_dir.join("ModuleConfig.xml"), "<config/>").unwrap();
        let evil_dir = dir.join("evil-dir");
        fs::create_dir_all(&evil_dir).unwrap();
        std::os::unix::fs::symlink(&outside_dir, evil_dir.join("fomod")).unwrap();
        let err2 = inspect_fomod(&evil_dir, false).unwrap_err();
        assert!(err2.contains("unsafe symlink"));

        // Duplicate option name ("Default") across two groups: group-scoped index selects only group 0.
        let root = dir.join("state");
        let target = dir.join("game");
        fs::create_dir_all(&target).unwrap();
        game_add(&root, "g", target.to_str().unwrap(), None, &mut Vec::new()).unwrap();

        let scoped = dir.join("scoped-fomod");
        fs::create_dir_all(scoped.join("fomod")).unwrap();
        fs::write(scoped.join("g0.txt"), "0").unwrap();
        fs::write(scoped.join("g1.txt"), "1").unwrap();
        fs::write(
            scoped.join("fomod/ModuleConfig.xml"),
            concat!(
                r#"<config><installSteps><installStep name="S"><optionalFileGroups>"#,
                r#"<group name="G0" type="SelectExactlyOne"><plugins><plugin name="Default"><files><file source="g0.txt" destination="g0.txt"/></files></plugin></plugins></group>"#,
                r#"<group name="G1" type="SelectAtMostOne"><plugins><plugin name="Default"><files><file source="g1.txt" destination="g1.txt"/></files></plugin></plugins></group>"#,
                r#"</optionalFileGroups></installStep></installSteps></config>"#,
            ),
        )
        .unwrap();
        mod_install(
            &root,
            "g",
            &scoped,
            InstallOptions {
                fomod_selected_indices: Some(&[(0, 0, 0)]),
                ..InstallOptions::default()
            },
            &mut Vec::new(),
        )
        .unwrap();
        assert!(root.join("staging/g/scoped-fomod/g0.txt").exists());
        assert!(!root.join("staging/g/scoped-fomod/g1.txt").exists());

        // BG3 adapter handles UTF-8 BOM modsettings.lsx and prunes empty backups/<game> on purge (#10).
        let larian = dir.join("larian");
        let mods_dir = larian.join("Mods");
        let profile = larian.join("PlayerProfiles/Public");
        fs::create_dir_all(&mods_dir).unwrap();
        fs::create_dir_all(&profile).unwrap();
        let mut bom_xml = vec![0xEF, 0xBB, 0xBF];
        bom_xml.extend_from_slice(br#"<?xml version="1.0" encoding="UTF-8"?><save><region id="ModuleSettings"><node id="root"><children><node id="Mods"><children><node id="ModuleShortDesc"><attribute id="Folder" type="LSString" value="GustavDev"/><attribute id="MD5" type="LSString" value=""/><attribute id="Name" type="LSString" value="GustavDev"/><attribute id="UUID" type="FixedString" value="28ac9ce2-2aba-8cda-b3b5-6e922f71b6b8"/><attribute id="Version64" type="int64" value="144115207403509056"/></node></children></node></children></node></region></save>"#);
        let lsx = profile.join("modsettings.lsx");
        fs::write(&lsx, &bom_xml).unwrap();
        let bg3_mod = dir.join("bg3mod");
        fs::create_dir_all(&bg3_mod).unwrap();
        fs::write(bg3_mod.join("M.pak"), "pak").unwrap();
        fs::write(
            bg3_mod.join("info.json"),
            r#"{"Mods":[{"Name":"M","Folder":"M","UUID":"cccc-3333"}]}"#,
        )
        .unwrap();
        game_add(
            &root,
            "bg3",
            mods_dir.to_str().unwrap(),
            Some("baldursgate3"),
            &mut Vec::new(),
        )
        .unwrap();
        mod_install(
            &root,
            "bg3",
            &bg3_mod,
            InstallOptions::default(),
            &mut Vec::new(),
        )
        .unwrap();
        deploy(&root, "bg3", DeployMethod::Clone, &mut Vec::new()).unwrap();
        assert!(fs::read_to_string(&lsx).unwrap().contains("cccc-3333"));
        purge(&root, "bg3", &mut Vec::new()).unwrap();
        assert_eq!(fs::read(&lsx).unwrap(), bom_xml);
        assert!(!root.join("backups/bg3").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deploy_handles_missing_and_unremovable_previous_tracked_files() {
        use std::os::unix::fs::PermissionsExt;

        let dir = test_scratch("redeploy-rm");
        let root = dir.join("state");
        let target = dir.join("game");
        let mod_src = dir.join("m1");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(mod_src.join("old_dir")).unwrap();
        fs::write(mod_src.join("old_dir/gone.txt"), "v1").unwrap();
        fs::write(mod_src.join("keep.txt"), "k1").unwrap();

        game_add(&root, "g", target.to_str().unwrap(), None, &mut Vec::new()).unwrap();
        mod_install(
            &root,
            "g",
            &mod_src,
            InstallOptions::default(),
            &mut Vec::new(),
        )
        .unwrap();
        deploy(&root, "g", DeployMethod::Clone, &mut Vec::new()).unwrap();

        // 1. Manually deleting a previously tracked file before re-deploy must still succeed.
        fs::remove_file(target.join("old_dir/gone.txt")).unwrap();
        deploy(&root, "g", DeployMethod::Clone, &mut Vec::new()).unwrap();
        assert!(target.join("old_dir/gone.txt").exists());

        // 2. Non-NotFound removal error (read-only parent dir) must fail loudly and keep state truthful.
        let ro_dir = target.join("old_dir");
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let err = deploy(&root, "g", DeployMethod::Clone, &mut Vec::new()).unwrap_err();
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(err.contains("failed to remove"));
        assert!(
            load_state(&root).unwrap().games["g"]
                .deployed
                .contains_key("old_dir/gone.txt")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bg3_created_marker_and_disable_all_lifecycle() {
        use std::os::unix::fs::PermissionsExt;

        let dir = test_scratch("bg3-marker");
        let root = dir.join("state");
        let larian = dir.join("larian");
        let mods_dir = larian.join("Mods");
        let profile = larian.join("PlayerProfiles/Public");
        fs::create_dir_all(&mods_dir).unwrap();
        fs::create_dir_all(&profile).unwrap();
        let lsx = profile.join("modsettings.lsx");

        let mod_a = dir.join("mod_a");
        fs::create_dir_all(&mod_a).unwrap();
        fs::write(mod_a.join("A.pak"), "A").unwrap();
        fs::write(
            mod_a.join("info.json"),
            r#"{"Mods":[{"Name":"Mod A","Folder":"ModA","UUID":"aaaa-1111"}]}"#,
        )
        .unwrap();

        game_add(
            &root,
            "bg3",
            mods_dir.to_str().unwrap(),
            Some("baldursgate3"),
            &mut Vec::new(),
        )
        .unwrap();
        mod_install(
            &root,
            "bg3",
            &mod_a,
            InstallOptions::default(),
            &mut Vec::new(),
        )
        .unwrap();

        // 1. First deploy with NO pre-existing modsettings.lsx creates file + created marker (not backup).
        deploy(&root, "bg3", DeployMethod::Clone, &mut Vec::new()).unwrap();
        assert!(lsx.exists());
        assert!(fs::read_to_string(&lsx).unwrap().contains("aaaa-1111"));
        assert!(bg3_created_marker_path(&root, "bg3").exists());
        assert!(!bg3_backup_path(&root, "bg3").exists());

        // 2. Re-deploying while marker exists must NOT treat generated modsettings.lsx as vanilla backup.
        deploy(&root, "bg3", DeployMethod::Clone, &mut Vec::new()).unwrap();
        assert!(!bg3_backup_path(&root, "bg3").exists());
        assert!(bg3_created_marker_path(&root, "bg3").exists());

        // 3. Disabling all mods and re-deploying while marker exists must strip disabled UUID from modsettings.lsx.
        mod_set_enabled(&root, "bg3", "mod_a", false, &mut Vec::new()).unwrap();
        deploy(&root, "bg3", DeployMethod::Clone, &mut Vec::new()).unwrap();
        let cleared = fs::read_to_string(&lsx).unwrap();
        assert!(!cleared.contains("aaaa-1111"));
        assert!(cleared.contains("GustavDev"));

        // 4. Purge error when generated modsettings.lsx cannot be removed (EACCES) must fail loudly.
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o555)).unwrap();
        let err = purge(&root, "bg3", &mut Vec::new()).unwrap_err();
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(err.contains("failed to remove"));
        assert!(bg3_created_marker_path(&root, "bg3").exists());

        // 5. Purge when generated modsettings.lsx was manually deleted (NotFound) succeeds and cleans marker.
        fs::remove_file(&lsx).unwrap();
        purge(&root, "bg3", &mut Vec::new()).unwrap();
        assert!(!bg3_created_marker_path(&root, "bg3").exists());
        assert!(!root.join("backups/bg3").exists());

        // 6. With a vanilla backup, disabling all mods and re-deploying still clears mod UUID from modsettings.lsx.
        let vanilla = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<save><region id=\"ModuleSettings\"><node id=\"root\"><children><node id=\"Mods\"><children><node id=\"ModuleShortDesc\"><attribute id=\"Folder\" type=\"LSString\" value=\"GustavDev\"/><attribute id=\"MD5\" type=\"LSString\" value=\"\"/><attribute id=\"Name\" type=\"LSString\" value=\"GustavDev\"/><attribute id=\"UUID\" type=\"FixedString\" value=\"28ac9ce2-2aba-8cda-b3b5-6e922f71b6b8\"/><attribute id=\"Version64\" type=\"int64\" value=\"144115207403509056\"/></node></children></node></children></node></region></save>\n";
        fs::write(&lsx, vanilla).unwrap();
        mod_set_enabled(&root, "bg3", "mod_a", true, &mut Vec::new()).unwrap();
        deploy(&root, "bg3", DeployMethod::Clone, &mut Vec::new()).unwrap();
        assert!(bg3_backup_path(&root, "bg3").exists());
        assert!(fs::read_to_string(&lsx).unwrap().contains("aaaa-1111"));

        mod_set_enabled(&root, "bg3", "mod_a", false, &mut Vec::new()).unwrap();
        deploy(&root, "bg3", DeployMethod::Clone, &mut Vec::new()).unwrap();
        assert!(!fs::read_to_string(&lsx).unwrap().contains("aaaa-1111"));

        purge(&root, "bg3", &mut Vec::new()).unwrap();
        assert_eq!(fs::read_to_string(&lsx).unwrap(), vanilla);

        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod prop_tests {
    use super::*;
    use proptest::prelude::*;

    fn hostile_path_strategy() -> impl Strategy<Value = String> {
        let seg = prop_oneof![
            Just("..".to_string()),
            Just(".".to_string()),
            Just("".to_string()),
            Just("__MACOSX".to_string()),
            Just(".DS_Store".to_string()),
            Just("C:".to_string()),
            Just("d:".to_string()),
            Just("a\0b".to_string()),
            any::<String>(),
        ];
        let sep = prop_oneof![Just("/"), Just("\\")];
        (
            prop_oneof![
                Just(""),
                Just("./"),
                Just("/"),
                Just("\\"),
                Just("C:\\"),
                Just("../"),
            ],
            prop::collection::vec((seg, sep), 0..8),
        )
            .prop_map(|(prefix, parts)| {
                let mut s = prefix.to_string();
                for (p, sp) in parts {
                    s.push_str(&p);
                    s.push_str(sp);
                }
                s
            })
    }

    fn assert_safe_rel(rel: &Path) -> Result<(), TestCaseError> {
        prop_assert!(!rel.is_absolute());
        let comps: Vec<_> = rel.components().collect();
        prop_assert!(!comps.is_empty());
        for c in &comps {
            match c {
                Component::Normal(os) => {
                    let s = os.to_str().unwrap();
                    prop_assert!(!s.is_empty());
                    prop_assert!(s != "." && s != "..");
                    prop_assert!(!s.contains('/') && !s.contains('\\') && !s.contains('\0'));
                    prop_assert!(s != "__MACOSX");
                }
                other => prop_assert!(false, "unexpected component: {other:?}"),
            }
        }
        if let Some(Component::Normal(last)) = comps.last() {
            prop_assert_ne!(last.to_str(), Some(".DS_Store"));
        }
        if let Some(Component::Normal(first)) = comps.first() {
            let b = first.to_str().unwrap().as_bytes();
            prop_assert!(!(b.len() >= 2 && b[1] == b':'));
        }
        Ok(())
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        #[test]
        fn sanitize_archive_path_never_panics_or_escapes_arbitrary(raw in any::<String>()) {
            if let Ok(Some(rel)) = sanitize_archive_path(&raw) {
                assert_safe_rel(&rel)?;
            }
        }

        #[test]
        fn sanitize_archive_path_blocks_hostile_traversal(raw in hostile_path_strategy()) {
            let res = sanitize_archive_path(&raw);
            let has_traversal_seg = raw.split(['/', '\\']).any(|p| p == "..");
            let has_leading_slash = raw.starts_with('/') || raw.starts_with('\\');
            let has_nul = raw.contains('\0');
            let first_non_dot = raw
                .split(['/', '\\'])
                .find(|p| !p.is_empty() && *p != ".");
            let has_drive = first_non_dot
                .is_some_and(|first| first.len() >= 2 && first.as_bytes()[1] == b':');
            if raw.is_empty() || has_nul || has_leading_slash || has_drive || has_traversal_seg {
                prop_assert!(res.is_err(), "expected Err for hostile path: {raw:?}, got {res:?}");
            } else if let Ok(Some(rel)) = res {
                assert_safe_rel(&rel)?;
            }
        }

        #[test]
        fn sanitize_download_filename_is_always_safe_single_component(
            raw_uri in any::<String>(),
            hostile_seg in any::<String>(),
            mod_id in any::<u64>(),
            file_id in any::<u64>(),
        ) {
            for candidate in [
                raw_uri,
                format!("https://cdn.example/{hostile_seg}"),
                format!("https://cdn.example/%2e%2e/%2f%5c%00{hostile_seg}"),
            ] {
                let name = sanitize_download_filename(&candidate, mod_id, file_id);
                prop_assert!(!name.is_empty());
                prop_assert!(!name.starts_with('.'));
                prop_assert!(name != "." && name != "..");
                prop_assert!(!name.chars().any(|c| matches!(c, '/' | '\\' | '\0') || c.is_control()));
                let comps: Vec<_> = Path::new(&name).components().collect();
                prop_assert_eq!(comps.len(), 1);
                prop_assert!(matches!(comps[0], Component::Normal(_)));
                prop_assert!(validate_name("mod", &name).is_ok());
            }
        }

        #[test]
        fn parse_nxm_url_never_panics_and_enforces_invariants(
            raw in any::<String>(),
            domain in any::<String>(),
            mod_id in any::<u64>(),
            file_id in any::<u64>(),
            q in any::<String>(),
        ) {
            for input in [
                raw,
                format!("nxm://{domain}/mods/{mod_id}/files/{file_id}?{q}"),
            ] {
                if let Ok(link) = parse_nxm_url(&input) {
                    prop_assert!(!link.domain.is_empty());
                    prop_assert!(
                        link.domain
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
                    );
                    if let Some(ref k) = link.key {
                        prop_assert!(!k.is_empty());
                    }
                }
            }
        }

        #[test]
        fn parse_fomod_config_and_decode_xml_never_panic(
            raw_str in any::<String>(),
            raw_bytes in prop::collection::vec(any::<u8>(), 0..256),
            src_attr in hostile_path_strategy(),
            dst_attr in hostile_path_strategy(),
            opt_name in any::<String>(),
        ) {
            let _ = parse_fomod_config(&raw_str);
            if let Ok(decoded) = decode_xml_bytes(&raw_bytes) {
                let _ = parse_fomod_config(&decoded);
            }
            let xml = format!(
                concat!(
                    r#"<config><requiredInstallFiles><file source="{}" destination="{}"/></requiredInstallFiles>"#,
                    r#"<installSteps><installStep name="S"><optionalFileGroups>"#,
                    r#"<group name="G" type="SelectAny"><plugins><plugin name="{}">"#,
                    r#"<files><folder source="{}" destination="{}"/></files>"#,
                    r#"</plugin></plugins></group></optionalFileGroups></installStep></installSteps></config>"#,
                ),
                xml_escape(&src_attr),
                xml_escape(&dst_attr),
                xml_escape(&opt_name),
                xml_escape(&src_attr),
                xml_escape(&dst_attr),
            );
            if let Ok(cfg) = parse_fomod_config(&xml) {
                for m in cfg
                    .required
                    .iter()
                    .chain(
                        cfg.steps
                            .iter()
                            .flat_map(|s| s.groups.iter())
                            .flat_map(|g| g.plugins.iter())
                            .flat_map(|p| p.files.iter()),
                    )
                {
                    if let Ok(Some(p)) = sanitize_archive_path(&m.source) {
                        prop_assert!(!p.is_absolute());
                        prop_assert!(p.components().all(|c| matches!(c, Component::Normal(_))));
                    }
                    if let Ok(p) = sanitize_fomod_dest(&m.destination) {
                        prop_assert!(!p.is_absolute());
                        prop_assert!(p.components().all(|c| matches!(c, Component::Normal(_))));
                    }
                }
            }
        }

        #[test]
        fn parse_bg3_modsettings_never_panics_and_roundtrips_safe_xml(
            raw in any::<String>(),
            folder in "[^\\x00-\\x1f\\x7f]{0,32}",
            name in "[^\\x00-\\x1f\\x7f]{0,32}",
            uuid in "[^\\x00-\\x1f\\x7f]{1,36}",
            version64 in "[0-9]{0,20}",
        ) {
            let _ = parse_bg3_modsettings(&raw);
            let module = Bg3Module {
                folder,
                md5: String::new(),
                name,
                uuid,
                version64,
            };
            let rendered = render_bg3_modsettings(std::slice::from_ref(&module));
            let parsed = parse_bg3_modsettings(&rendered);
            prop_assert!(parsed.is_ok(), "roundtrip parse failed: {parsed:?}");
            let parsed = parsed.unwrap();
            prop_assert_eq!(parsed.len(), 1);
            prop_assert_eq!(&parsed[0].folder, &module.folder);
            prop_assert_eq!(&parsed[0].name, &module.name);
            prop_assert_eq!(&parsed[0].uuid, &module.uuid);
            prop_assert_eq!(&parsed[0].version64, &module.version64);
        }
    }
}
