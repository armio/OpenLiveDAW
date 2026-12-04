//! Session export (AAF, Reaper project, marker list).
//!
//! The control thread only validates the request and picks the destination; the
//! files are written by a short-lived worker thread from a clone of the session, so
//! a slow or sleeping export drive never delays transport commands. The worker
//! reports back with an `ExportFinished` or `ExportFailed` alert.

use super::Service;
use oldaw_core::Session;
use oldaw_core::engine_api::{
    Alert, AlertKind, EngineEvent, ExportFormat, ExportRequest, Severity,
};
use oldaw_core::naming::sanitize_file_name;
use oldaw_export::ExportError;
use std::path::{Path, PathBuf};

/// What the format is called in messages.
fn label(format: ExportFormat) -> &'static str {
    match format {
        ExportFormat::Aaf => "AAF",
        ExportFormat::ReaperProject => "Reaper project",
        ExportFormat::MarkersCsv => "markers CSV",
    }
}

/// File name used when the request does not name a destination.
fn default_file_name(session_name: &str, format: ExportFormat) -> String {
    let base = sanitize_file_name(session_name);
    match format {
        ExportFormat::Aaf => format!("{base}.aaf"),
        ExportFormat::ReaperProject => format!("{base}.rpp"),
        ExportFormat::MarkersCsv => format!("{base}-markers.csv"),
    }
}

/// Run one export; returns the alert to show.
fn run(session: &Session, session_dir: &Path, format: ExportFormat, dest: &Path) -> Alert {
    let what = label(format);
    let result: Result<String, ExportError> = (|| {
        if let Some(dir) = dest.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| ExportError::Io {
                path: dir.to_path_buf(),
                source: e,
            })?;
        }
        match format {
            ExportFormat::Aaf => {
                let report = oldaw_export::aaf::export_aaf(session, session_dir, dest)?;
                let mut notes = Vec::new();
                let missing = report.missing_files.len();
                if missing > 0 {
                    notes.push(format!(
                        "{missing} clip{} skipped because the audio file is missing (first: {})",
                        if missing == 1 { " was" } else { "s were" },
                        report.missing_files[0]
                    ));
                }
                if report.overlapping > 0 {
                    notes.push(format!(
                        "{} clip{} skipped because of an overlap with the clip before",
                        report.overlapping,
                        if report.overlapping == 1 {
                            " was"
                        } else {
                            "s were"
                        },
                    ));
                }
                Ok(notes.iter().map(|n| format!(" {n}.")).collect::<String>())
            }
            ExportFormat::ReaperProject => {
                oldaw_export::rpp::export_rpp(session, session_dir, dest)?;
                Ok(String::new())
            }
            ExportFormat::MarkersCsv => {
                oldaw_export::markers_csv::export_markers_csv(session, dest)?;
                Ok(String::new())
            }
        }
    })();
    match result {
        Ok(notes) => Alert {
            severity: Severity::Info,
            kind: AlertKind::ExportFinished,
            message: format!("Exported {what} to {}.{notes}", dest.display()),
        },
        Err(e) => {
            let advice = match &e {
                ExportError::Io { .. } => {
                    "Check that the destination drive is connected, writable and has free space, \
                     then export again."
                }
                ExportError::Empty(_) => "Record a take (or add tracks) first, then export again.",
                _ => "The session itself is not affected; try the Reaper project export instead.",
            };
            Alert {
                severity: Severity::Warning,
                kind: AlertKind::ExportFailed,
                message: format!("{what} export failed: {e}. {advice}"),
            }
        }
    }
}

impl Service {
    /// Handle `EngineCommand::Export`.
    ///
    /// `request.range` is not implemented yet: the whole session is exported
    /// whatever the range says.
    pub(super) fn export(&mut self, request: ExportRequest) {
        self.reap_exports(false);
        let what = label(request.format);
        let Some(store) = self.store.as_ref() else {
            self.reject(format!(
                "Cannot export {what}: no session is open. Open or create a session first."
            ));
            return;
        };
        if self.rec.is_some() || self.starting.is_some() {
            self.reject(format!(
                "Cannot export {what} while recording. Stop the take first, then export."
            ));
            return;
        }
        if request.range.is_some() {
            log::info!("export range is not supported yet; exporting the whole session");
        }
        let session = store.session().clone();
        let session_dir = store.dir().to_path_buf();
        let dest: PathBuf = request.path.clone().unwrap_or_else(|| {
            store
                .exports_dir()
                .join(default_file_name(&session.name, request.format))
        });
        let format = request.format;
        let events = self.events.clone();
        let spawned = std::thread::Builder::new()
            .name("oldaw-export".into())
            .spawn(move || {
                let alert = run(&session, &session_dir, format, &dest);
                match alert.kind {
                    AlertKind::ExportFinished => log::info!("{}", alert.message),
                    _ => log::warn!("{}", alert.message),
                }
                let _ = events.send(EngineEvent::Alert { alert });
            });
        match spawned {
            Ok(handle) => self.exports.push(handle),
            Err(e) => self.alert(
                Severity::Warning,
                AlertKind::ExportFailed,
                format!(
                    "{what} export failed: could not start the export thread ({e}). Close other \
                     applications and export again."
                ),
            ),
        }
    }

    /// Forget export threads that have finished; with `wait`, let the running ones
    /// finish first (shutdown: an export in flight is completed, not cut off).
    pub(super) fn reap_exports(&mut self, wait: bool) {
        if wait {
            for handle in self.exports.drain(..) {
                let _ = handle.join();
            }
        } else {
            self.exports.retain(|h| !h.is_finished());
        }
    }
}
