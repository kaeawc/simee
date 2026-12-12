//! A clone that runs against its own data (#3278): CoreSimulator's clone copies a booted-once
//! template's data directory verbatim, template UDID and all, so the clone's Safari and system
//! apps would resolve to the template's directory. [`clone`] makes the copy and then rewrites
//! the template's UDID to the clone's (`sim_core::clone_relocate`), checkpointing each SQLite
//! write-ahead log in process first; a clone that can't be relocated is deleted.

use std::path::Path;
use std::time::Instant;

use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sim_core::clone_relocate::{self, Relocation};
use sim_coresim::{Context, Device};

use crate::params::err;
use crate::settle::round;

/// Clones `template` (shut down) as `name` and relocates the copy: the new device and
/// `{files, links, checkpointed, relocate_s}` (with `checkpoint_failed` when a log couldn't be
/// folded in). The error names the step that failed.
pub(crate) fn clone(ctx: &Context, template: &Device, name: &str) -> Result<(Device, Value), String> {
    let made = ctx.clone_device(template, name).map_err(err)?;
    let from = template.info().udid;
    clone_relocate::relocate_or_discard(made, |d| relocate(&from, d), |d| ctx.delete(&d).map_err(|e| format!("{e}")))
        .map_err(|e| format!("relocating {name} from {}: {e}", template.info().name))
}

fn relocate(template: &str, d: &Device) -> Result<Value, String> {
    let t = Instant::now();
    let r = Relocation::new(template, &d.info().udid)?;
    let report = clone_relocate::relocate(Path::new(&d.data_path()), &r, &mut |db| checkpoint(db))?;
    let mut out = json!({
        "files": report.files,
        "links": report.links,
        "checkpointed": report.checkpointed,
        "relocate_s": round(t.elapsed().as_secs_f64()),
    });
    if !report.checkpoint_failed.is_empty() {
        out["checkpoint_failed"] = json!(report.checkpoint_failed);
    }
    Ok(out)
}

/// Folds `db`'s write-ahead log into it and truncates the log. The clone is shut down, so a lock
/// is a failure to report, not one to wait out.
fn checkpoint(db: &Path) -> Result<(), String> {
    let why = |e: rusqlite::Error| format!("{e}");
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(why)?;
    // (busy, log frames, checkpointed frames): busy is 1 when a reader or writer kept it from
    // finishing.
    let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0)).map_err(why)?;
    if busy != 0 {
        return Err("the checkpoint was blocked".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::scratch::Scratch;

    const T: &str = "1020C43E-2BEA-4A56-A238-49C26ACA1F4A";
    const C: &str = "B578DF4D-9D4C-418A-AC07-3959D3C67EC4";

    /// A database whose only copy of the template's UDID is in an uncheckpointed WAL frame:
    /// relocation folds it in and rewrites the database, and SQLite reads the clone's UDID back.
    #[test]
    fn a_wal_frame_is_folded_in_then_rewritten() {
        let s = Scratch::new("clone-isolation-wal");
        let db = s.join("Library/FrontBoard/applicationState.db");
        std::fs::create_dir_all(db.parent().expect("parent")).expect("mkdir");
        let writer = Connection::open(&db).expect("create");
        writer.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(())).expect("wal");
        writer.execute_batch("PRAGMA wal_autocheckpoint=0; CREATE TABLE t(path TEXT);").expect("schema");
        writer.execute("INSERT INTO t VALUES (?1)", [format!("/Devices/{T}/data/Containers")]).expect("insert");
        // Leave the frame in the log: copy the files the way a clone does, while the writer
        // still holds them open (the WAL isn't folded in on close).
        let copy = Scratch::new("clone-isolation-wal-copy");
        let to = copy.join("Library/FrontBoard");
        std::fs::create_dir_all(&to).expect("mkdir");
        for f in ["applicationState.db", "applicationState.db-wal"] {
            std::fs::copy(db.with_file_name(f), to.join(f)).expect("copy");
        }
        drop(writer);
        let wal = std::fs::read(to.join("applicationState.db-wal")).expect("wal");
        assert!(wal.windows(36).any(|w| w == T.as_bytes()), "the row is only in the log");

        let r = Relocation::new(T, C).expect("udids");
        let report = clone_relocate::relocate(copy.path(), &r, &mut |db| checkpoint(db)).expect("relocate");
        assert_eq!(report.checkpointed, 1);
        assert!(report.checkpoint_failed.is_empty(), "{:?}", report.checkpoint_failed);
        let conn = Connection::open(to.join("applicationState.db")).expect("open");
        let path: String = conn.query_row("SELECT path FROM t", [], |r| r.get(0)).expect("row");
        assert_eq!(path, format!("/Devices/{C}/data/Containers"));
    }
}
