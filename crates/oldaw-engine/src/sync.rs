//! The sync thread: pushes checkpointed audio to stable storage.
//!
//! `fsync` (and above all `F_FULLFSYNC` on macOS) can take a long time on a busy or
//! slow drive. Doing it here keeps the writer thread draining the capture ring no
//! matter how long the drive takes. When the drive falls behind, queued checkpoints
//! are coalesced: only the newest matters.

use crate::writer::WriterEvent;
use crossbeam_channel::{Receiver, Sender};
use oldaw_bwf::SyncMode;
use oldaw_bwf::sys::sync_file;
use oldaw_core::TakeId;
use std::fs::File;
use std::thread::JoinHandle;

pub(crate) enum SyncJob {
    /// A take started; these are second handles to its files.
    Begin {
        take: TakeId,
        files: Vec<File>,
    },
    /// Every file of `take` has a header covering `frames` frames and the audio has
    /// been handed to the operating system: make it durable.
    Sync {
        take: TakeId,
        frames: u64,
    },
    /// The take was finalized by the writer; forget its files.
    End {
        take: TakeId,
    },
    Exit,
}

pub(crate) fn spawn(
    mode: SyncMode,
    events: Sender<WriterEvent>,
) -> std::io::Result<(Sender<SyncJob>, JoinHandle<()>)> {
    let (tx, rx) = crossbeam_channel::unbounded();
    let join = std::thread::Builder::new()
        .name("oldaw-sync".into())
        .spawn(move || run(rx, mode, events))?;
    Ok((tx, join))
}

fn run(rx: Receiver<SyncJob>, mode: SyncMode, events: Sender<WriterEvent>) {
    let mut current: Option<(TakeId, Vec<File>)> = None;
    let mut failure_reported = false;
    while let Ok(first) = rx.recv() {
        // Fold everything that is already queued into one piece of work.
        let mut want: Option<(TakeId, u64)> = None;
        let mut next = Some(first);
        while let Some(job) = next.take().or_else(|| rx.try_recv().ok()) {
            match job {
                SyncJob::Begin { take, files } => {
                    current = Some((take, files));
                    want = None;
                    failure_reported = false;
                }
                SyncJob::Sync { take, frames } => {
                    if current.as_ref().is_some_and(|(id, _)| *id == take) {
                        want = Some((take, frames));
                    }
                }
                SyncJob::End { take } => {
                    if current.as_ref().is_some_and(|(id, _)| *id == take) {
                        current = None;
                    }
                    if want.is_some_and(|(id, _)| id == take) {
                        want = None;
                    }
                }
                SyncJob::Exit => return,
            }
        }
        let (Some((take, frames)), Some((_, files))) = (want, current.as_ref()) else {
            continue;
        };
        let mut error = None;
        for file in files {
            if let Err(e) = sync_file(file, mode) {
                error.get_or_insert(e);
            }
        }
        let event = match error {
            None => WriterEvent::Durable { take, frames },
            Some(_) if failure_reported => continue,
            Some(e) => {
                failure_reported = true;
                WriterEvent::SyncFailed {
                    take,
                    reason: e.to_string(),
                }
            }
        };
        if events.send(event).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn reports_durable_and_coalesces() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        std::fs::write(&path, b"hello").unwrap();
        let (etx, erx) = crossbeam_channel::unbounded();
        let (tx, join) = spawn(SyncMode::Flush, etx).unwrap();
        let take = TakeId(3);
        // Queued before the thread looks: the stale checkpoint of another take and the
        // older checkpoint of this one are both dropped.
        tx.send(SyncJob::Sync {
            take: TakeId(2),
            frames: 5,
        })
        .unwrap();
        tx.send(SyncJob::Begin {
            take,
            files: vec![File::open(&path).unwrap()],
        })
        .unwrap();
        tx.send(SyncJob::Sync { take, frames: 100 }).unwrap();
        let mut last = 0;
        while last < 100 {
            match erx.recv_timeout(Duration::from_secs(2)).unwrap() {
                WriterEvent::Durable { take: t, frames } => {
                    assert_eq!(t, take);
                    assert!(frames > last);
                    last = frames;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        tx.send(SyncJob::End { take }).unwrap();
        tx.send(SyncJob::Sync { take, frames: 200 }).unwrap();
        tx.send(SyncJob::Exit).unwrap();
        join.join().unwrap();
        assert!(erx.try_recv().is_err());
    }
}
