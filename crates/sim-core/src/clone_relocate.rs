//! An iOS clone's data directory made to refer to itself instead of its template (#3278).
//!
//! A booted simulator's data directory records absolute paths that contain its own UDID: the
//! LaunchServices store (`var/db/lsd/*.csstore`, every system app's data container), symlinks
//! (`Library/Logs`, MobileAsset locks, Photos), and preference and state databases. CoreSimulator's
//! clone (`simctl clone`) copies those bytes verbatim, so a booted clone of a booted-once template
//! runs Safari and other system apps against the template's directory: a page opened in a clone
//! lands in the template's Safari caches, and every clone shares them.
//!
//! [`relocate`] rewrites the template's UDID to the clone's in place, after the clone and before
//! any boot. Both are UDIDs, so every occurrence keeps its length and every file its layout. It
//! covers regular files and symlink targets, except the unified-log archives under
//! [`SKIP_DIRS`] (history only). A SQLite write-ahead log is checkpointed into its database
//! first (the caller's `checkpoint`), because WAL frames carry checksums over their bytes; the
//! database is then rewritten instead. Only the changed bytes are written, so an APFS clone
//! keeps sharing every other block with its template. AutoMobile's `SimulatorCloneRelocator`
//! (AutoMobile #15327) measured the same leak and fix.

use crate::hostfs::FileExt;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Directories under the data root that are left alone: unified-log archives only describe
/// history, and rewriting them would buy nothing.
pub const SKIP_DIRS: &[&str] = &["var/db/diagnostics"];

const WAL_SUFFIX: &str = "-wal";
const CHUNK: usize = 1 << 20;

/// Whether `s` is a UDID: `8-4-4-4-12` hex digits, either case.
pub fn is_udid(s: &str) -> bool {
    let groups: Vec<&str> = s.split('-').collect();
    groups.len() == 5 && groups.iter().zip([8, 4, 4, 4, 12]).all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The template's UDID and the clone's, in every spelling a data directory stores: ASCII and
/// UTF-16LE, upper and lower case. Each pair has one length, so a rewrite moves no byte.
#[derive(Debug)]
pub struct Relocation {
    template: String,
    clone: String,
    pairs: Vec<(Vec<u8>, Vec<u8>)>,
    finder: regex::bytes::Regex,
}

impl Relocation {
    /// Refuses anything but two different UDIDs.
    pub fn new(template: &str, clone: &str) -> Result<Relocation, String> {
        if !is_udid(template) || !is_udid(clone) {
            return Err(format!("can't relocate clone {clone} from template {template}: both must be simulator UDIDs"));
        }
        if template.eq_ignore_ascii_case(clone) {
            return Err(format!("can't relocate {clone} from itself"));
        }
        let utf16 = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        let (t, c) = (template.to_ascii_uppercase(), clone.to_ascii_uppercase());
        let (tl, cl) = (template.to_ascii_lowercase(), clone.to_ascii_lowercase());
        let pairs = vec![
            (t.clone().into_bytes(), c.clone().into_bytes()),
            (tl.clone().into_bytes(), cl.clone().into_bytes()),
            (utf16(&t), utf16(&c)),
            (utf16(&tl), utf16(&cl)),
        ];
        let alternation: Vec<String> = pairs.iter().map(|(from, _)| from.iter().map(|b| format!("\\x{b:02X}")).collect()).collect();
        let finder = regex::bytes::Regex::new(&format!("(?-u){}", alternation.join("|"))).map_err(|e| e.to_string())?;
        Ok(Relocation { template: t, clone: c, pairs, finder })
    }

    /// The template's UDID, upper case.
    pub fn template(&self) -> &str {
        &self.template
    }

    /// The clone's UDID, upper case.
    pub fn clone_udid(&self) -> &str {
        &self.clone
    }

    /// The longest spelling, in bytes: how much of a chunk the next one must overlap.
    fn longest(&self) -> usize {
        self.pairs.iter().map(|(from, _)| from.len()).max().unwrap_or(0)
    }

    /// Each occurrence of the template's UDID in `buf`: its offset and the replacement for it.
    pub fn find<'a>(&'a self, buf: &'a [u8]) -> impl Iterator<Item = (usize, &'a [u8])> + 'a {
        self.finder.find_iter(buf).filter_map(|m| {
            let to = self.pairs.iter().find(|(from, _)| from.as_slice() == m.as_bytes()).map(|(_, to)| to.as_slice())?;
            Some((m.start(), to))
        })
    }

    /// Rewrites every occurrence in `buf`; how many there were.
    pub fn rewrite(&self, buf: &mut [u8]) -> usize {
        let found: Vec<(usize, Vec<u8>)> = self.find(buf).map(|(at, to)| (at, to.to_vec())).collect();
        for (at, to) in &found {
            buf[*at..*at + to.len()].copy_from_slice(to);
        }
        found.len()
    }

    /// A symlink target with the template's UDID replaced, or `None` when it has none.
    pub fn retarget(&self, target: &str) -> Option<String> {
        let rewritten =
            target.replace(&self.template, &self.clone).replace(&self.template.to_ascii_lowercase(), &self.clone.to_ascii_lowercase());
        (rewritten != target).then_some(rewritten)
    }
}

/// What [`relocate`] changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Regular files rewritten.
    pub files: usize,
    /// Symlinks retargeted.
    pub links: usize,
    /// Databases whose write-ahead log was checkpointed before the rewrite.
    pub checkpointed: usize,
    /// Databases whose checkpoint failed, and why: their log was rewritten as it was, so SQLite
    /// drops its frames from the first rewritten one on (uncheckpointed rows lost, the database
    /// consistent, the clone still isolated).
    pub checkpoint_failed: Vec<String>,
}

/// Rewrites the template's UDID to the clone's under `root` (the clone's data directory, shut
/// down): files that contain it, symlinks that point through it, write-ahead logs first folded
/// into their databases by `checkpoint` (given the database's path). An I/O error stops it; the
/// caller discards the half-relocated clone.
pub fn relocate(root: &Path, r: &Relocation, checkpoint: &mut dyn FnMut(&Path) -> Result<(), String>) -> Result<Report, String> {
    let (files, links) = scan(root, r)?;
    let mut report = Report::default();
    let mut rewrite: Vec<PathBuf> = files.clone();
    for wal in files.iter().filter(|f| f.to_string_lossy().ends_with(WAL_SUFFIX)) {
        let name = wal.to_string_lossy();
        let db = PathBuf::from(&name[..name.len() - WAL_SUFFIX.len()]);
        if !db.is_file() {
            continue;
        }
        match checkpoint(&db) {
            Ok(()) => {
                report.checkpointed += 1;
                // Closing the last connection deletes a folded-in log: nothing left to rewrite.
                if !wal.exists() {
                    rewrite.retain(|f| f != wal);
                }
                if !rewrite.contains(&db) {
                    rewrite.push(db);
                }
            }
            Err(e) => report.checkpoint_failed.push(format!("{}: {e}", db.display())),
        }
    }
    for file in &rewrite {
        if patch(file, r).map_err(|e| format!("rewriting {}: {e}", file.display()))? > 0 {
            report.files += 1;
        }
    }
    for link in &links {
        retarget_link(link, r).map_err(|e| format!("retargeting {}: {e}", link.display()))?;
        report.links += 1;
    }
    Ok(report)
}

/// The regular files under `root` that contain the template's UDID and the symlinks whose target
/// does, in path order, without following links or entering [`SKIP_DIRS`].
fn scan(root: &Path, r: &Relocation) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
    let skipped: Vec<PathBuf> = SKIP_DIRS.iter().map(|d| root.join(d)).collect();
    let (mut files, mut links) = (Vec::new(), Vec::new());
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let entries = std::fs::read_dir(&dir).map_err(|e| format!("reading {}: {e}", dir.display()))?;
        let mut entries: Vec<_> = entries.collect::<Result<_, _>>().map_err(|e| format!("reading {}: {e}", dir.display()))?;
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries.into_iter().rev() {
            let path = entry.path();
            let kind = entry.file_type().map_err(|e| format!("reading {}: {e}", path.display()))?;
            if kind.is_symlink() {
                let target = std::fs::read_link(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
                if r.retarget(&target.to_string_lossy()).is_some() {
                    links.push(path);
                }
            } else if kind.is_dir() {
                if !skipped.contains(&path) {
                    dirs.push(path);
                }
            } else if kind.is_file() && !offsets(&path, r).map_err(|e| format!("reading {}: {e}", path.display()))?.is_empty() {
                files.push(path);
            }
        }
    }
    files.sort();
    links.sort();
    Ok((files, links))
}

/// Each occurrence in the file at `path` and its replacement, read a chunk at a time with chunks
/// overlapping by the longest spelling, so a file of any size takes bounded memory.
fn offsets(path: &Path, r: &Relocation) -> std::io::Result<Vec<(u64, Vec<u8>)>> {
    let mut file = File::open(path)?;
    let keep = r.longest().saturating_sub(1);
    let mut buf: Vec<u8> = Vec::with_capacity(CHUNK + keep);
    let mut base = 0u64;
    let mut found = Vec::new();
    loop {
        let carried = buf.len();
        buf.resize(carried + CHUNK, 0);
        let mut read = 0;
        while read < CHUNK {
            match file.read(&mut buf[carried + read..])? {
                0 => break,
                n => read += n,
            }
        }
        buf.truncate(carried + read);
        // A match that ends inside the carried bytes was found in the previous chunk.
        found.extend(r.find(&buf).filter(|(at, to)| at + to.len() > carried).map(|(at, to)| (base + at as u64, to.to_vec())));
        if read < CHUNK {
            return Ok(found);
        }
        let drop = buf.len() - keep.min(buf.len());
        buf.drain(..drop);
        base += drop as u64;
    }
}

/// Writes each replacement at its occurrence's offset, leaving every other byte (and block)
/// untouched; how many it wrote.
fn patch(path: &Path, r: &Relocation) -> std::io::Result<usize> {
    let found = offsets(path, r)?;
    if found.is_empty() {
        return Ok(0);
    }
    let file = std::fs::OpenOptions::new().write(true).open(path)?;
    for (at, to) in &found {
        file.write_all_at(to, *at)?;
    }
    Ok(found.len())
}

fn retarget_link(link: &Path, r: &Relocation) -> std::io::Result<()> {
    let target = std::fs::read_link(link)?;
    let Some(new) = r.retarget(&target.to_string_lossy()) else { return Ok(()) };
    std::fs::remove_file(link)?;
    crate::hostfs::symlink(Path::new(&new), link)
}

/// Runs `relocate` on a device `made` by a clone and returns it with the report; when relocation
/// fails, the half-relocated device is `discard`ed (deleted) and the error says so, so a caller
/// never gets a clone that still runs against its template.
pub fn relocate_or_discard<T, R>(
    made: T,
    relocate: impl FnOnce(&T) -> Result<R, String>,
    discard: impl FnOnce(T) -> Result<(), String>,
) -> Result<(T, R), String> {
    match relocate(&made) {
        Ok(report) => Ok((made, report)),
        Err(e) => match discard(made) {
            Ok(()) => Err(format!("{e}; the clone was deleted")),
            Err(d) => Err(format!("{e}; deleting the clone failed too: {d}")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    const T: &str = "1020C43E-2BEA-4A56-A238-49C26ACA1F4A";
    const C: &str = "B578DF4D-9D4C-418A-AC07-3959D3C67EC4";

    fn reloc() -> Relocation {
        Relocation::new(T, C).expect("two UDIDs")
    }

    fn write(root: &Path, rel: &str, bytes: &[u8]) -> PathBuf {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, bytes).expect("write");
        path
    }

    fn utf16(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn udids_are_validated_and_must_differ() {
        assert!(is_udid(T) && is_udid(&T.to_lowercase()));
        assert!(!is_udid("1020C43E-2BEA-4A56-A238-49C26ACA1F4") && !is_udid("1020C43E2BEA4A56A23849C26ACA1F4A0000"));
        assert!(!is_udid("1020C43E-2BEA-4A56-A238-49C26ACA1F4G"));
        assert!(Relocation::new(T, "golden").is_err());
        assert!(Relocation::new(T, &T.to_lowercase()).expect_err("same device").contains("from itself"));
    }

    #[test]
    fn every_spelling_keeps_its_length() {
        let r = reloc();
        let mut buf = Vec::new();
        buf.extend_from_slice(b"/Devices/");
        buf.extend_from_slice(T.as_bytes());
        buf.extend_from_slice(b"/data\0");
        buf.extend_from_slice(T.to_lowercase().as_bytes());
        buf.extend_from_slice(&utf16(T));
        buf.extend_from_slice(&utf16(&T.to_lowercase()));
        let len = buf.len();
        assert_eq!(r.rewrite(&mut buf), 4);
        assert_eq!(buf.len(), len);
        let mut want = Vec::new();
        want.extend_from_slice(b"/Devices/");
        want.extend_from_slice(C.as_bytes());
        want.extend_from_slice(b"/data\0");
        want.extend_from_slice(C.to_lowercase().as_bytes());
        want.extend_from_slice(&utf16(C));
        want.extend_from_slice(&utf16(&C.to_lowercase()));
        assert_eq!(buf, want);
        assert_eq!(r.rewrite(&mut buf), 0, "nothing left to rewrite");
    }

    #[test]
    fn link_targets_are_retargeted() {
        let r = reloc();
        assert_eq!(
            r.retarget(&format!("/Users/me/Library/Logs/CoreSimulator/{T}")),
            Some(format!("/Users/me/Library/Logs/CoreSimulator/{C}"))
        );
        assert_eq!(r.retarget("IMG_0006.HEIC/5005.JPG"), None);
    }

    #[test]
    fn a_match_across_a_chunk_boundary_is_found_once() {
        let s = Scratch::new("clone-relocate-chunk");
        let mut bytes = vec![b'x'; CHUNK - 10];
        bytes.extend_from_slice(T.as_bytes());
        bytes.extend(vec![b'y'; CHUNK]);
        // And one wholly inside the bytes the third chunk carries over from the second, which must
        // not be counted twice.
        let tail_at = 2 * CHUNK - 50;
        bytes[tail_at..tail_at + 36].copy_from_slice(T.as_bytes());
        let path = write(&s, "big.db", &bytes);
        let found = offsets(&path, &reloc()).expect("scan");
        assert_eq!(found.iter().map(|(at, _)| *at).collect::<Vec<_>>(), vec![(CHUNK - 10) as u64, tail_at as u64]);
        assert_eq!(patch(&path, &reloc()).expect("patch"), 2);
        let after = std::fs::read(&path).expect("read");
        assert_eq!(after.len(), bytes.len());
        assert_eq!(&after[CHUNK - 10..CHUNK + 26], C.as_bytes());
        assert!(offsets(&path, &reloc()).expect("rescan").is_empty());
    }

    #[test]
    fn the_walk_rewrites_files_and_links_and_skips_diagnostics() {
        let s = Scratch::new("clone-relocate-walk");
        let root = s.path();
        let store = write(root, "var/db/lsd/com.apple.LaunchServices-v2.csstore", format!("\0\0/Devices/{T}/data/Containers\0").as_bytes());
        let plain = write(root, "Library/Preferences/com.apple.other.plist", b"no udid here");
        let diag = write(root, "var/db/diagnostics/Persist/1.tracev3", T.as_bytes());
        #[cfg(unix)]
        {
            std::fs::create_dir_all(root.join("Library")).expect("mkdir");
            crate::hostfs::symlink(Path::new(&format!("/Logs/CoreSimulator/{T}")), &root.join("Library/Logs")).expect("link");
            crate::hostfs::symlink(Path::new("unrelated"), &root.join("Library/Other")).expect("link");
        }
        let plain_before = std::fs::metadata(&plain).expect("stat").modified().expect("mtime");
        let mut checkpoints = Vec::new();
        let report = relocate(root, &reloc(), &mut |db| {
            checkpoints.push(db.to_path_buf());
            Ok(())
        })
        .expect("relocate");
        assert_eq!(report.files, 1);
        assert!(checkpoints.is_empty(), "no WAL, no checkpoint");
        assert_eq!(std::fs::read(&store).expect("read"), format!("\0\0/Devices/{C}/data/Containers\0").into_bytes());
        assert_eq!(std::fs::read(&diag).expect("read"), T.as_bytes(), "diagnostics are left alone");
        assert_eq!(std::fs::metadata(&plain).expect("stat").modified().expect("mtime"), plain_before, "untouched");
        #[cfg(unix)]
        {
            assert_eq!(report.links, 1);
            assert_eq!(std::fs::read_link(root.join("Library/Logs")).expect("link"), PathBuf::from(format!("/Logs/CoreSimulator/{C}")));
            assert_eq!(std::fs::read_link(root.join("Library/Other")).expect("link"), PathBuf::from("unrelated"));
        }
    }

    #[test]
    fn a_wal_is_checkpointed_before_its_database_is_rewritten() {
        let s = Scratch::new("clone-relocate-wal");
        let root = s.path();
        let db = write(root, "Library/FrontBoard/applicationState.db", b"SQLite format 3\0 no udid yet");
        let wal = write(root, "Library/FrontBoard/applicationState.db-wal", format!("frame {T}").as_bytes());
        // A WAL with no database beside it is only rewritten.
        let orphan = write(root, "Library/orphan.db-wal", format!("frame {T}").as_bytes());
        let mut order = Vec::new();
        let report = relocate(root, &reloc(), &mut |at| {
            // The checkpoint folds the log into the database: the database now holds the UDID,
            // and the log is empty. Nothing was rewritten yet.
            assert_eq!(
                std::fs::read(&wal).expect("wal"),
                format!("frame {T}").into_bytes(),
                "the WAL is untouched when its checkpoint runs"
            );
            std::fs::write(at, format!("SQLite format 3\0 {T}")).expect("fold");
            std::fs::write(&wal, b"").expect("truncate");
            order.push(at.to_path_buf());
            Ok(())
        })
        .expect("relocate");
        assert_eq!(order, vec![db.clone()]);
        assert_eq!(report.checkpointed, 1);
        assert_eq!(std::fs::read(&db).expect("db"), format!("SQLite format 3\0 {C}").into_bytes(), "the folded rows are rewritten");
        assert_eq!(std::fs::read(&orphan).expect("orphan"), format!("frame {C}").into_bytes());
        assert_eq!(report.files, 2, "the database and the orphan log; the truncated log has nothing left");
    }

    #[test]
    fn a_log_the_checkpoint_deleted_is_not_an_error() {
        let s = Scratch::new("clone-relocate-wal-gone");
        let root = s.path();
        let db = write(root, "a.db", b"db");
        let wal = write(root, "a.db-wal", format!("frame {T}").as_bytes());
        let report = relocate(root, &reloc(), &mut |at| {
            std::fs::write(at, format!("db {T}")).expect("fold");
            std::fs::remove_file(&wal).expect("last close deletes the log");
            Ok(())
        })
        .expect("relocate");
        assert_eq!((report.checkpointed, report.files), (1, 1));
        assert_eq!(std::fs::read(&db).expect("db"), format!("db {C}").into_bytes());
    }

    #[test]
    fn a_failed_checkpoint_still_rewrites_the_log() {
        let s = Scratch::new("clone-relocate-wal-fail");
        let root = s.path();
        write(root, "a.db", b"db");
        let wal = write(root, "a.db-wal", format!("frame {T}").as_bytes());
        let report = relocate(root, &reloc(), &mut |_| Err("database is locked".into())).expect("relocate");
        assert_eq!(report.checkpointed, 0);
        assert_eq!(report.checkpoint_failed.len(), 1);
        assert!(report.checkpoint_failed[0].ends_with("a.db: database is locked"));
        assert_eq!(std::fs::read(&wal).expect("wal"), format!("frame {C}").into_bytes());
    }

    #[test]
    fn a_missing_root_is_an_error() {
        let s = Scratch::new("clone-relocate-missing");
        let err = relocate(&s.join("nope"), &reloc(), &mut |_| Ok(())).expect_err("no root");
        assert!(err.contains("nope"), "{err}");
    }

    #[test]
    fn a_failed_relocation_discards_the_clone() {
        let mut discarded = None;
        let err = relocate_or_discard(
            "clone",
            |_| Err::<(), _>("rewriting x: denied".to_string()),
            |d| {
                discarded = Some(d);
                Ok(())
            },
        )
        .expect_err("failed");
        assert_eq!(err, "rewriting x: denied; the clone was deleted");
        assert_eq!(discarded, Some("clone"));

        let err = relocate_or_discard("clone", |_| Err::<(), _>("boom".to_string()), |_| Err("busy".into())).expect_err("failed");
        assert_eq!(err, "boom; deleting the clone failed too: busy");

        let (made, report) = relocate_or_discard("clone", |_| Ok(3), |_| panic!("kept")).expect("relocated");
        assert_eq!((made, report), ("clone", 3));
    }
}
