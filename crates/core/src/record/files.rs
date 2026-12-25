//! Names, listing, clean-up and crash recovery in the recordings directory.
//!
//! Names look like `ipcam_20260101T000000Z-000042_tag.mp4`. The number counts up
//! and decides which file is oldest, because the clock of a router or an old
//! tablet may start in 1970. Files of earlier versions have no number (or a
//! short one, `-2`) and count as older than all others.
//!
//! Only files this module named itself are ever listed, served or deleted, so
//! pointing the recorder at a directory with other videos is safe.
use super::{Recording, avi, mp4};
use std::cmp::Reverse;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PREFIX: &str = "ipcam_";
/// Unfinished files are called `.<final name>.part`.
const PART: &str = ".part";
const LOCK: &str = ".ipcam.lock";
/// Digits of the sequence number, which keeps it apart from a short `-2`.
const SEQUENCE_DIGITS: usize = 6;
/// Old recordings that one write may delete when the disk is full.
const MAKE_ROOM: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    Mp4,
    Avi,
}

impl Container {
    fn ext(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Avi => "avi",
        }
    }
    fn of(name: &str) -> Option<Self> {
        match name.rsplit_once('.')?.1 {
            "mp4" => Some(Self::Mp4),
            "avi" => Some(Self::Avi),
            _ => None,
        }
    }
    /// Cuts off anything incomplete and writes the index. `false`: nothing playable.
    fn finish(self, f: &mut File) -> io::Result<bool> {
        match self {
            Self::Mp4 => mp4::finish(f),
            Self::Avi => avi::finish(f),
        }
    }
}

/// Whether `name` has exactly the form that [`create`] produces.
pub fn is_ours(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(PREFIX) else { return false };
    let stamp = rest.as_bytes();
    name.len() <= 100
        && stamp.len() > 16
        && stamp[..16].iter().enumerate().all(|(i, b)| match i {
            8 => *b == b'T',
            15 => *b == b'Z',
            _ => b.is_ascii_digit(),
        })
        && Container::of(name).is_some()
        && rest.matches('.').count() == 1
        && rest.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Keeps letters, digits, `-` and `_`; `None` if nothing useful is left.
pub fn clean_tag(tag: &str) -> Option<String> {
    let s: String =
        tag.chars().take(32).map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    let s = s.trim_matches('_');
    (!s.is_empty()).then(|| s.to_string())
}

/// Sequence number of one of our names; 0 for names without one.
fn sequence(name: &str) -> u64 {
    let Some(rest) = name.get(PREFIX.len() + 16..).and_then(|r| r.strip_prefix('-')) else { return 0 };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    // Longer ones are not from here, and counting on from them could overflow.
    if (SEQUENCE_DIGITS..=15).contains(&digits) { rest[..digits].parse().unwrap_or(0) } else { 0 }
}

fn next_sequence(dir: &Path) -> io::Result<u64> {
    let mut last = 0;
    for e in fs::read_dir(dir)?.flatten() {
        let path = e.path();
        let name = part_name(&path).or_else(|| path.file_name()?.to_str().filter(|n| is_ours(n)));
        last = last.max(name.map_or(0, sequence));
    }
    Ok(last + 1)
}

/// Keeps other processes from recording into the same directory.
pub struct DirLock {
    _file: Option<File>,
}

impl DirLock {
    /// `WouldBlock` if somebody else has the directory.
    pub fn take(dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let file = OpenOptions::new().write(true).create(true).truncate(false).open(dir.join(LOCK))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: Some(file) }),
            Err(TryLockError::WouldBlock) => {
                Err(io::Error::new(io::ErrorKind::WouldBlock, "another open-ipcam is recording there"))
            }
            // Some systems and network drives have no locks; recording matters more.
            Err(TryLockError::Error(e)) => {
                tracing::debug!("recordings directory is not locked: {e}");
                Ok(Self { _file: None })
            }
        }
    }
}

/// UTC as `YYYYMMDDTHHMMSSZ`, so that names sort by time.
fn stamp(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO).as_secs();
    let (days, s) = ((secs / 86400) as i64, secs % 86400);
    // Gregorian date from a day count, with years starting in March.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z", s / 3600, s / 60 % 60, s % 60)
}

/// A recording being written.
pub struct Part {
    file: File,
    path: PathBuf,
    name: String,
    container: Container,
}

fn disk_full(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded)
}

/// Runs `f` until it does not fail for lack of space, deleting the oldest
/// recording each time. Others may have filled the disk below our own limit.
fn with_room<T>(dir: &Path, mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..MAKE_ROOM {
        match f() {
            Err(e) if disk_full(&e) => {
                let Some(oldest) = list(dir).pop() else { return Err(e) };
                fs::remove_file(dir.join(&oldest.name))?;
                tracing::warn!("the disk is full, deleted old recording {}", oldest.name);
            }
            r => return r,
        }
    }
    f()
}

pub fn create(dir: &Path, tag: Option<&str>, container: Container) -> io::Result<Part> {
    fs::create_dir_all(dir)?;
    let stamp = stamp(SystemTime::now());
    let tag = tag.map(|t| format!("_{t}")).unwrap_or_default();
    let first = next_sequence(dir)?;
    for n in first..first + 100 {
        let name = format!("{PREFIX}{stamp}-{n:0SEQUENCE_DIGITS$}{tag}.{}", container.ext());
        if dir.join(&name).exists() {
            continue;
        }
        let path = dir.join(format!(".{name}{PART}"));
        match with_room(dir, || OpenOptions::new().read(true).write(true).create_new(true).open(&path)) {
            Ok(file) => return Ok(Part { file, path, name, container }),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "no free file name"))
}

impl Write for Part {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }
    /// Makes room on a full disk. Writes everything or, as far as possible, nothing.
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        let start = self.file.stream_position()?;
        let dir = self.path.parent().unwrap_or(Path::new("."));
        let file = &mut self.file;
        with_room(dir, || {
            file.write_all(buf).inspect_err(|_| {
                let _ = file.set_len(start).and_then(|()| file.seek(SeekFrom::Start(start)));
            })
        })
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Part {
    /// Repairs, syncs and renames the file. Returns its name, or `None` if it
    /// held nothing playable and was removed.
    pub fn finish(mut self) -> io::Result<Option<String>> {
        if !self.container.finish(&mut self.file)? {
            fs::remove_file(&self.path)?;
            return Ok(None);
        }
        self.file.sync_all()?;
        fs::rename(&self.path, self.path.with_file_name(&self.name))?;
        Ok(Some(self.name))
    }
}

/// Unfinished files that a crash left behind.
pub fn leftovers(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    entries.flatten().map(|e| e.path()).filter(|p| part_name(p).is_some()).collect()
}

fn part_name(path: &Path) -> Option<&str> {
    path.file_name()?.to_str()?.strip_prefix('.')?.strip_suffix(PART).filter(|n| is_ours(n))
}

pub fn recover(path: PathBuf) {
    let Some((name, container)) = part_name(&path).and_then(|n| Some((n.to_string(), Container::of(n)?)))
    else {
        return;
    };
    let result = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .and_then(|file| Part { file, path, name, container }.finish());
    match result {
        Ok(Some(name)) => tracing::info!("recovered recording {name}"),
        Ok(None) => {}
        Err(e) => tracing::warn!("cannot recover a recording: {e}"),
    }
}

/// Finished recordings, newest first: by number, then by time for old names.
pub fn list(dir: &Path) -> Vec<Recording> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut all: Vec<Recording> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok().filter(|n| is_ours(n))?;
            let meta = e.metadata().ok().filter(|m| m.is_file())?;
            let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
            Some(Recording { name, bytes: meta.len(), modified_unix: modified.unwrap_or_default().as_secs() })
        })
        .collect();
    all.sort_by_cached_key(|r| Reverse((sequence(&r.name), r.modified_unix, r.name.clone())));
    all
}

pub fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    if !is_ours(name) {
        return None;
    }
    let path = dir.join(name);
    // Not following links: a link could lead anywhere.
    fs::symlink_metadata(&path).ok().filter(|m| m.is_file()).map(|_| path)
}

/// Deletes the oldest recordings until they and `current` more bytes fit in `max`.
/// The one just finished, `keep`, stays even if it alone is too large.
pub fn prune(dir: &Path, max: u64, current: u64, keep: Option<&str>) {
    let mut all = list(dir);
    let mut total = all.iter().map(|r| r.bytes).fold(current, u64::saturating_add);
    while total > max
        && let Some(r) = all.pop()
    {
        if keep == Some(r.name.as_str()) {
            continue;
        }
        match fs::remove_file(dir.join(&r.name)) {
            Ok(()) => {
                tracing::info!("deleted old recording {}", r.name);
                total -= r.bytes;
            }
            Err(e) => tracing::warn!("cannot delete old recording {}: {e}", r.name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps() {
        let at = |s| stamp(UNIX_EPOCH + Duration::from_secs(s));
        assert_eq!(at(0), "19700101T000000Z");
        assert_eq!(at(951_782_399), "20000228T235959Z");
        assert_eq!(at(951_782_400), "20000229T000000Z");
        assert_eq!(at(1_798_761_599), "20261231T235959Z");
    }

    #[test]
    fn names() {
        for good in ["ipcam_20260101T000000Z.mp4", "ipcam_20260101T000000Z_front-door-2.avi"] {
            assert!(is_ours(good), "{good}");
        }
        for bad in [
            "",
            "holiday.mp4",
            "ipcam_20260101T000000Z.mkv",
            "ipcam_20260101T000000Z",
            "ipcam_20260101T000000Z_../x.mp4",
            "ipcam_20260101T000000Z_a/b.mp4",
            "ipcam_20260101T000000Z_a\\b.mp4",
            "../ipcam_20260101T000000Z.mp4",
            ".ipcam_20260101T000000Z.mp4.part",
            "ipcam_2026010éT00000Z.mp4",
            "ipcam_20260101T000000Z_\0.mp4",
        ] {
            assert!(!is_ours(bad), "{bad}");
        }
        for (name, n) in [
            ("ipcam_20260101T000000Z-000042_a.mp4", 42),
            ("ipcam_20260101T000000Z-1000000.avi", 1_000_000),
            ("ipcam_20260101T000000Z-2.mp4", 0),
            ("ipcam_20260101T000000Z_000042.mp4", 0),
            ("ipcam_20260101T000000Z-99999999999999999999.mp4", 0),
        ] {
            assert!(is_ours(name) && sequence(name) == n, "{name}");
        }
        assert_eq!(clean_tag("../../etc/passwd").as_deref(), Some("etc_passwd"));
        assert_eq!(clean_tag("Tür 1").as_deref(), Some("T_r_1"));
        assert_eq!(clean_tag("/.."), None);
        assert_eq!(clean_tag(&"x".repeat(999)).unwrap().len(), 32);
    }
}
