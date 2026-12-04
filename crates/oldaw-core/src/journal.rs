//! Crash-safe session persistence: atomic snapshots plus an append-only journal.
//!
//! A session lives in a folder:
//!
//! ```text
//! My Show/
//!   My Show.oldaw            snapshot (pretty JSON), replaced atomically
//!   My Show.oldaw.journal    JSON-lines log of events applied since the snapshot
//!   My Show.oldaw.bak        previous snapshot (best effort)
//!   Audio/  Peaks/  Exports/
//! ```
//!
//! Every change goes through [`SessionStore::commit`]: the event is validated,
//! appended to the journal (and synced to stable storage when it matters), and only
//! then applied in memory. If the process dies at any point, [`SessionStore::open`]
//! reloads the snapshot and replays the journal. A torn final journal line (power
//! loss in the middle of a write) is detected and ignored.
//!
//! On Apple platforms `File::sync_data`/`sync_all` issue `F_FULLFSYNC`, so a synced
//! journal record really is on the medium, not just in the drive's write cache.

use crate::error::{CoreError, Result};
use crate::event::SessionEvent;
use crate::ids::TakeId;
use crate::session::{
    AUDIO_DIR, EXPORTS_DIR, PEAKS_DIR, SESSION_EXTENSION, SESSION_FORMAT_VERSION, Session,
    TakeStatus,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

/// One line of the journal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JournalRecord {
    /// Strictly increasing sequence number (starts at 1).
    pub seq: u64,
    /// When the event was committed.
    pub utc: DateTime<Utc>,
    pub event: SessionEvent,
}

/// Result of reading a journal file.
#[derive(Debug, Default)]
pub struct JournalContents {
    pub records: Vec<JournalRecord>,
    /// The file ended with an incomplete or unparsable line, which was ignored. This
    /// is the expected signature of a crash during a journal write.
    pub torn_tail: bool,
    /// One-based line number of a malformed line that was *not* the last line. Records
    /// after it were not read.
    pub corrupt_line: Option<usize>,
}

/// Read every intact record of a journal. A missing file is an empty journal.
pub fn read_journal(path: &Path) -> Result<JournalContents> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(JournalContents::default()),
        Err(e) => return Err(CoreError::io(path, e)),
    };
    let mut out = JournalContents::default();
    let mut bad: Option<usize> = None;
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    let mut line_no = 0usize;
    loop {
        buf.clear();
        let n = reader
            .read_until(b'\n', &mut buf)
            .map_err(|e| CoreError::io(path, e))?;
        if n == 0 {
            break;
        }
        line_no += 1;
        if bad.is_some() {
            // A malformed line followed by more data: real corruption, not a torn tail.
            out.corrupt_line = bad;
            return Ok(out);
        }
        let complete = buf.last() == Some(&b'\n');
        let text = String::from_utf8_lossy(&buf);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<JournalRecord>(trimmed) {
            Ok(rec) if complete => out.records.push(rec),
            // A record without its newline was not fully written; treat it as torn
            // even if it happens to parse.
            _ => bad = Some(line_no),
        }
    }
    out.torn_tail = bad.is_some();
    Ok(out)
}

/// Append-only writer for the journal.
#[derive(Debug)]
pub struct JournalWriter {
    path: PathBuf,
    file: File,
    unsynced: bool,
}

impl JournalWriter {
    /// Open (creating if needed) a journal for appending.
    pub fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| CoreError::io(path, e))?;
        Ok(JournalWriter {
            path: path.to_path_buf(),
            file,
            unsynced: false,
        })
    }

    /// Append one record. When `sync` is set the record is forced to stable storage
    /// before returning.
    pub fn append(&mut self, record: &JournalRecord, sync: bool) -> Result<()> {
        let mut line = serde_json::to_vec(record).map_err(|e| CoreError::json(&self.path, e))?;
        line.push(b'\n');
        // One write call per record keeps a record from being interleaved or split by
        // our own buffering; a crash can still tear it, which the reader tolerates.
        self.file
            .write_all(&line)
            .map_err(|e| CoreError::io(&self.path, e))?;
        self.unsynced = true;
        if sync {
            self.sync()?;
        }
        Ok(())
    }

    /// Force everything appended so far to stable storage.
    pub fn sync(&mut self) -> Result<()> {
        if self.unsynced {
            self.file
                .sync_data()
                .map_err(|e| CoreError::io(&self.path, e))?;
            self.unsynced = false;
        }
        Ok(())
    }

    /// Discard all records (used right after a snapshot made them redundant).
    pub fn reset(&mut self) -> Result<()> {
        self.file
            .set_len(0)
            .map_err(|e| CoreError::io(&self.path, e))?;
        self.file
            .sync_data()
            .map_err(|e| CoreError::io(&self.path, e))?;
        self.unsynced = false;
        Ok(())
    }
}

/// Write `bytes` to `path` so that a crash leaves either the old or the new content,
/// never a mixture: write a temporary sibling, sync it, rename it over the target and
/// sync the directory.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp_name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    tmp_name.push(".tmp");
    let tmp = dir.join(tmp_name);
    {
        let mut f = File::create(&tmp).map_err(|e| CoreError::io(&tmp, e))?;
        f.write_all(bytes).map_err(|e| CoreError::io(&tmp, e))?;
        f.sync_all().map_err(|e| CoreError::io(&tmp, e))?;
    }
    fs::rename(&tmp, path).map_err(|e| CoreError::io(path, e))?;
    sync_dir(dir);
    Ok(())
}

/// Best-effort sync of a directory entry table (a no-op where unsupported).
pub fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Load a session snapshot from disk.
pub fn load_snapshot(path: &Path) -> Result<Session> {
    let bytes = fs::read(path).map_err(|e| CoreError::io(path, e))?;
    #[derive(Deserialize)]
    struct Probe {
        format_version: u32,
    }
    let probe: Probe = serde_json::from_slice(&bytes).map_err(|e| CoreError::json(path, e))?;
    if probe.format_version > SESSION_FORMAT_VERSION {
        return Err(CoreError::UnsupportedFormatVersion {
            found: probe.format_version,
            supported: SESSION_FORMAT_VERSION,
        });
    }
    serde_json::from_slice(&bytes).map_err(|e| CoreError::json(path, e))
}

/// What [`SessionStore::open`] found.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenReport {
    /// Journal records applied on top of the snapshot. Non-zero means the previous
    /// run did not shut down cleanly (or had unsaved changes).
    pub replayed: usize,
    /// Journal records that no longer applied cleanly and were skipped.
    pub skipped: usize,
    /// The journal ended in a torn line.
    pub torn_tail: bool,
    /// The journal was corrupt at this line; later records were lost.
    pub corrupt_line: Option<usize>,
    /// The snapshot itself was unreadable and the `.bak` copy was used instead.
    pub used_backup: bool,
    /// Takes that were still recording when the previous run ended. Their audio files
    /// need header repair before use.
    pub interrupted_takes: Vec<TakeId>,
}

impl OpenReport {
    /// Whether anything abnormal was found.
    pub fn needs_attention(&self) -> bool {
        self.torn_tail
            || self.corrupt_line.is_some()
            || self.used_backup
            || self.skipped > 0
            || !self.interrupted_takes.is_empty()
    }
}

/// A session on disk: the single owner and writer of the session model.
#[derive(Debug)]
pub struct SessionStore {
    dir: PathBuf,
    file: PathBuf,
    session: Session,
    journal: JournalWriter,
    seq: u64,
}

impl SessionStore {
    /// Path of the journal that belongs to a session file.
    pub fn journal_path(session_file: &Path) -> PathBuf {
        let mut name = session_file
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        name.push(".journal");
        session_file.with_file_name(name)
    }

    /// Path of the backup snapshot that belongs to a session file.
    pub fn backup_path(session_file: &Path) -> PathBuf {
        let mut name = session_file
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        name.push(".bak");
        session_file.with_file_name(name)
    }

    /// Create a new session folder `dir` (which must not already contain a session)
    /// and write the initial snapshot.
    pub fn create(dir: &Path, session: Session) -> Result<Self> {
        fs::create_dir_all(dir).map_err(|e| CoreError::io(dir, e))?;
        let file_name = format!(
            "{}.{}",
            crate::naming::sanitize_file_name(&session.name),
            SESSION_EXTENSION
        );
        let file = dir.join(file_name);
        if file.exists() {
            return Err(CoreError::io(
                &file,
                std::io::Error::new(std::io::ErrorKind::AlreadyExists, "session already exists"),
            ));
        }
        for sub in [AUDIO_DIR, PEAKS_DIR, EXPORTS_DIR] {
            let p = dir.join(sub);
            fs::create_dir_all(&p).map_err(|e| CoreError::io(&p, e))?;
        }
        let mut session = session;
        session.journal_seq = 0;
        let bytes = serde_json::to_vec_pretty(&session).map_err(|e| CoreError::json(&file, e))?;
        write_atomic(&file, &bytes)?;
        let mut journal = JournalWriter::open(&Self::journal_path(&file))?;
        journal.reset()?;
        Ok(SessionStore {
            dir: dir.to_path_buf(),
            file,
            session,
            journal,
            seq: 0,
        })
    }

    /// Open an existing session file, replaying the journal on top of the snapshot.
    pub fn open(session_file: &Path) -> Result<(Self, OpenReport)> {
        let mut report = OpenReport::default();
        let mut session = match load_snapshot(session_file) {
            Ok(s) => s,
            Err(primary @ CoreError::UnsupportedFormatVersion { .. }) => return Err(primary),
            Err(primary) => {
                // A damaged snapshot should be impossible (it is replaced atomically),
                // but a failing disk can do anything: fall back to the previous one.
                match load_snapshot(&Self::backup_path(session_file)) {
                    Ok(s) => {
                        report.used_backup = true;
                        s
                    }
                    Err(_) => return Err(primary),
                }
            }
        };

        let journal_path = Self::journal_path(session_file);
        let contents = read_journal(&journal_path)?;
        report.torn_tail = contents.torn_tail;
        report.corrupt_line = contents.corrupt_line;
        let mut seq = session.journal_seq;
        for rec in &contents.records {
            if rec.seq <= session.journal_seq {
                continue; // already folded into the snapshot
            }
            match session.apply(&rec.event) {
                Ok(()) => report.replayed += 1,
                Err(_) => report.skipped += 1,
            }
            seq = seq.max(rec.seq);
        }
        report.interrupted_takes = session
            .takes
            .iter()
            .filter(|t| t.status == TakeStatus::Recording)
            .map(|t| t.id)
            .collect();

        let dir = session_file
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let journal = JournalWriter::open(&journal_path)?;
        let mut store = SessionStore {
            dir,
            file: session_file.to_path_buf(),
            session,
            journal,
            seq,
        };
        if report.replayed > 0 || report.torn_tail || report.corrupt_line.is_some() {
            // Fold what was recovered into a fresh snapshot so the journal is clean.
            store.save()?;
        }
        Ok((store, report))
    }

    /// The current session state.
    pub fn session(&self) -> &Session {
        &self.session
    }

    /// The session folder.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The session snapshot file.
    pub fn file(&self) -> &Path {
        &self.file
    }

    /// Folder for recorded audio.
    pub fn audio_dir(&self) -> PathBuf {
        self.dir.join(AUDIO_DIR)
    }

    /// Folder for waveform peak caches.
    pub fn peaks_dir(&self) -> PathBuf {
        self.dir.join(PEAKS_DIR)
    }

    /// Folder for exports.
    pub fn exports_dir(&self) -> PathBuf {
        self.dir.join(EXPORTS_DIR)
    }

    /// Resolve a session-relative path (as stored in [`TakeFile::path`](crate::session::TakeFile)).
    pub fn resolve(&self, relative: &str) -> PathBuf {
        relative
            .split('/')
            .fold(self.dir.clone(), |p, part| p.join(part))
    }

    /// Sequence number of the last committed event.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Validate, journal and apply an event. Returns its sequence number.
    ///
    /// The journal record is synced to stable storage before the event is applied
    /// when [`SessionEvent::is_durable`] says so.
    pub fn commit(&mut self, event: SessionEvent) -> Result<u64> {
        self.commit_with(event, None)
    }

    /// Like [`commit`](Self::commit) but lets the caller override the sync decision
    /// (for example to batch several durable events and sync once).
    pub fn commit_with(&mut self, event: SessionEvent, sync: Option<bool>) -> Result<u64> {
        self.session.validate(&event)?;
        let sync = sync.unwrap_or_else(|| event.is_durable());
        let record = JournalRecord {
            seq: self.seq + 1,
            utc: Utc::now(),
            event,
        };
        self.journal.append(&record, sync)?;
        self.seq = record.seq;
        self.session.apply(&record.event)?;
        Ok(record.seq)
    }

    /// Force buffered journal records to stable storage.
    pub fn sync_journal(&mut self) -> Result<()> {
        self.journal.sync()
    }

    /// Write a snapshot of the current state and reset the journal.
    ///
    /// Ordering matters for crash safety: the journal is only reset after the new
    /// snapshot (which records `journal_seq`) is durable, and replay skips records
    /// with `seq <= journal_seq`, so a crash between the two steps is harmless.
    pub fn save(&mut self) -> Result<()> {
        self.journal.sync()?;
        self.session.journal_seq = self.seq;
        let bytes =
            serde_json::to_vec_pretty(&self.session).map_err(|e| CoreError::json(&self.file, e))?;
        // Keep the previous snapshot as a fallback. Best effort: a failure here must
        // not prevent saving.
        let _ = fs::copy(&self.file, Self::backup_path(&self.file));
        write_atomic(&self.file, &bytes)?;
        self.journal.reset()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::TrackId;
    use crate::session::{MarkerKind, Take, TakeFile};
    use crate::time::{SampleFormat, SampleRate};
    use uuid::Uuid;

    fn new_store(dir: &Path) -> SessionStore {
        let session = Session::new("Club Night", SampleRate::SR_48000, SampleFormat::Pcm24);
        let mut store = SessionStore::create(dir, session).unwrap();
        let ev = store.session().tracks_added_event(4, 0, "Ch");
        store.commit(ev).unwrap();
        store
    }

    fn session_file(dir: &Path) -> PathBuf {
        dir.join("Club Night.oldaw")
    }

    #[test]
    fn create_lays_out_the_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("show");
        let store = new_store(&dir);
        assert!(session_file(&dir).is_file());
        assert!(dir.join("Audio").is_dir());
        assert!(dir.join("Peaks").is_dir());
        assert!(dir.join("Exports").is_dir());
        assert_eq!(
            store.resolve("Audio/a.wav"),
            dir.join("Audio").join("a.wav")
        );
        // Creating a second session in the same folder is refused.
        let again = Session::new("Club Night", SampleRate::SR_48000, SampleFormat::Pcm24);
        assert!(SessionStore::create(&dir, again).is_err());
    }

    #[test]
    fn unsaved_changes_survive_through_the_journal() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("show");
        let expected = {
            let mut store = new_store(&dir);
            let ev = store
                .session()
                .marker_added_event(48_000, None, MarkerKind::User);
            store.commit(ev).unwrap();
            store
                .commit(SessionEvent::TrackRenamed {
                    id: TrackId(1),
                    name: "Kick".into(),
                    locked: true,
                })
                .unwrap();
            store.session().clone()
            // dropped without save(): simulates a crash
        };
        let (store, report) = SessionStore::open(&session_file(&dir)).unwrap();
        assert_eq!(report.replayed, 3);
        assert!(!report.torn_tail);
        assert!(report.interrupted_takes.is_empty());
        let mut expected = expected;
        expected.journal_seq = store.session().journal_seq;
        assert_eq!(store.session(), &expected);
        assert_eq!(store.session().tracks[0].name, "Kick");

        // The recovery was folded into a snapshot: a second open replays nothing.
        drop(store);
        let (_, report) = SessionStore::open(&session_file(&dir)).unwrap();
        assert_eq!(report, OpenReport::default());
    }

    #[test]
    fn moved_takes_survive_through_the_journal() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("show");
        let noon: u64 = 12 * 3600 * 48_000;
        let (expected, id) = {
            let mut store = new_store(&dir);
            let s = store.session();
            let take = Take {
                id: s.next_take_id(),
                number: 1,
                name: String::new(),
                timeline_start: 0,
                frames: 0,
                started_utc: Utc::now(),
                utc_offset_secs: 0,
                time_of_day_frames: noon,
                status: TakeStatus::Recording,
                files: vec![],
                dropouts: vec![],
                family_uid: Uuid::new_v4(),
            };
            let id = take.id;
            store.commit(SessionEvent::TakeStarted { take }).unwrap();
            store
                .commit(SessionEvent::TakeFinished {
                    id,
                    frames: 480_000,
                    status: TakeStatus::Complete,
                    file_frames: vec![],
                })
                .unwrap();
            let ev = store
                .session()
                .marker_added_event(48_000, None, MarkerKind::User);
            store.commit(ev).unwrap();
            store.save().unwrap();
            // After the snapshot: the mode change and the move live only in the journal.
            store
                .commit(SessionEvent::TimelineModeChanged {
                    timeline_mode: crate::TimelineMode::TimeOfDay,
                })
                .unwrap();
            let starts = store
                .session()
                .take_layout(crate::TimelineMode::TimeOfDay)
                .starts;
            assert_eq!(starts, vec![(id, noon)]);
            store.commit(SessionEvent::TakesMoved { starts }).unwrap();
            // An overlapping or unknown move is refused and never journaled.
            assert!(
                store
                    .commit(SessionEvent::TakesMoved {
                        starts: vec![(crate::ids::TakeId(77), 0)],
                    })
                    .is_err()
            );
            (store.session().clone(), id)
            // dropped without save(): simulates a crash
        };
        let (store, report) = SessionStore::open(&session_file(&dir)).unwrap();
        assert_eq!(report.replayed, 2);
        let session = store.session();
        assert_eq!(session.timeline_mode, crate::TimelineMode::TimeOfDay);
        assert_eq!(session.take(id).unwrap().timeline_start, noon);
        assert_eq!(session.markers[0].position, noon + 48_000);
        let mut expected = expected;
        expected.journal_seq = session.journal_seq;
        assert_eq!(session, &expected);
        // The next take of the same afternoon goes to its own clock time.
        assert_eq!(
            session.next_take_start(noon + 48_000 * 3600),
            noon + 48_000 * 3600
        );
    }

    #[test]
    fn torn_tail_is_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("show");
        drop(new_store(&dir));
        let journal = SessionStore::journal_path(&session_file(&dir));
        let mut f = OpenOptions::new().append(true).open(&journal).unwrap();
        f.write_all(br#"{"seq":2,"utc":"2026-11-28T20:00:00Z","event":{"type":"track_ar"#)
            .unwrap();
        drop(f);
        let (store, report) = SessionStore::open(&session_file(&dir)).unwrap();
        assert!(report.torn_tail);
        assert_eq!(report.replayed, 1);
        assert!(report.needs_attention());
        assert_eq!(store.session().tracks.len(), 4);
    }

    #[test]
    fn a_parsable_record_without_newline_is_still_torn() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("j");
        let rec = JournalRecord {
            seq: 1,
            utc: Utc::now(),
            event: SessionEvent::NotesChanged { notes: "x".into() },
        };
        fs::write(&path, serde_json::to_vec(&rec).unwrap()).unwrap();
        let c = read_journal(&path).unwrap();
        assert!(c.records.is_empty() && c.torn_tail);
    }

    #[test]
    fn corruption_in_the_middle_is_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("j");
        let rec = |seq| {
            let r = JournalRecord {
                seq,
                utc: Utc::now(),
                event: SessionEvent::NotesChanged {
                    notes: format!("n{seq}"),
                },
            };
            let mut v = serde_json::to_vec(&r).unwrap();
            v.push(b'\n');
            v
        };
        let mut bytes = rec(1);
        bytes.extend_from_slice(b"garbage\n");
        bytes.extend_from_slice(&rec(3));
        fs::write(&path, bytes).unwrap();
        let c = read_journal(&path).unwrap();
        assert_eq!(c.records.len(), 1);
        assert_eq!(c.corrupt_line, Some(2));
        assert!(!c.torn_tail);
    }

    #[test]
    fn save_folds_the_journal_and_keeps_a_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("show");
        let mut store = new_store(&dir);
        store.save().unwrap();
        let journal = SessionStore::journal_path(&session_file(&dir));
        assert_eq!(fs::metadata(&journal).unwrap().len(), 0);
        assert!(SessionStore::backup_path(&session_file(&dir)).is_file());
        assert_eq!(store.session().journal_seq, 1);

        // Sequence numbers keep increasing after a save, so a stale journal record
        // can never be mistaken for a new one.
        let seq = store
            .commit(SessionEvent::NotesChanged { notes: "hi".into() })
            .unwrap();
        assert_eq!(seq, 2);
        drop(store);
        let (store, report) = SessionStore::open(&session_file(&dir)).unwrap();
        assert_eq!(report.replayed, 1);
        assert_eq!(store.session().notes, "hi");
    }

    #[test]
    fn stale_journal_records_are_skipped_after_a_crash_between_snapshot_and_reset() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("show");
        let mut store = new_store(&dir);
        let journal = SessionStore::journal_path(&session_file(&dir));
        let before = fs::read(&journal).unwrap();
        store.save().unwrap();
        drop(store);
        // Simulate the crash window: snapshot written, journal not yet reset.
        fs::write(&journal, before).unwrap();
        let (store, report) = SessionStore::open(&session_file(&dir)).unwrap();
        assert_eq!(report.replayed, 0);
        assert_eq!(store.session().tracks.len(), 4);
    }

    #[test]
    fn interrupted_takes_are_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("show");
        let mut store = new_store(&dir);
        let s = store.session();
        let take = Take {
            id: s.next_take_id(),
            number: 1,
            name: String::new(),
            timeline_start: 0,
            frames: 0,
            started_utc: Utc::now(),
            utc_offset_secs: 0,
            time_of_day_frames: 0,
            status: TakeStatus::Recording,
            files: vec![TakeFile {
                track: TrackId(1),
                path: "Audio/T001.wav".into(),
                frames: 0,
            }],
            dropouts: vec![],
            family_uid: Uuid::new_v4(),
        };
        let id = take.id;
        store.commit(SessionEvent::TakeStarted { take }).unwrap();
        store
            .commit(SessionEvent::TakeProgress {
                id,
                frames: 480_000,
            })
            .unwrap();
        drop(store); // power loss while recording

        let (mut store, report) = SessionStore::open(&session_file(&dir)).unwrap();
        assert_eq!(report.interrupted_takes, vec![id]);
        assert_eq!(store.session().take(id).unwrap().frames, 480_000);
        store
            .commit(SessionEvent::TakeFinished {
                id,
                frames: 480_000,
                status: TakeStatus::Recovered,
                file_frames: vec![],
            })
            .unwrap();
        store.save().unwrap();
        drop(store);
        let (_, report) = SessionStore::open(&session_file(&dir)).unwrap();
        assert!(!report.needs_attention());
    }

    #[test]
    fn invalid_events_are_never_journaled() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("show");
        let mut store = new_store(&dir);
        let journal = SessionStore::journal_path(&session_file(&dir));
        let len = fs::metadata(&journal).unwrap().len();
        assert!(
            store
                .commit(SessionEvent::TrackRemoved { id: TrackId(77) })
                .is_err()
        );
        assert_eq!(fs::metadata(&journal).unwrap().len(), len);
        assert_eq!(store.seq(), 1);
    }

    #[test]
    fn damaged_snapshot_falls_back_to_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("show");
        let mut store = new_store(&dir);
        store.save().unwrap(); // snapshot A (4 tracks); .bak = initial empty snapshot
        store.save().unwrap(); // .bak = snapshot A
        drop(store);
        fs::write(session_file(&dir), b"{ not json").unwrap();
        let (store, report) = SessionStore::open(&session_file(&dir)).unwrap();
        assert!(report.used_backup);
        assert_eq!(store.session().tracks.len(), 4);
    }

    #[test]
    fn newer_format_versions_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("show");
        drop(new_store(&dir));
        let text = fs::read_to_string(session_file(&dir)).unwrap();
        let bumped = text.replacen("\"format_version\": 1", "\"format_version\": 999", 1);
        assert_ne!(text, bumped);
        fs::write(session_file(&dir), bumped).unwrap();
        assert!(matches!(
            SessionStore::open(&session_file(&dir)),
            Err(CoreError::UnsupportedFormatVersion { found: 999, .. })
        ));
    }
}
