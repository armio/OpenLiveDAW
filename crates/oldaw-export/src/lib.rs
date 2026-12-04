//! Session interchange: hand a recorded show to another DAW.
//!
//! * [`rpp`] writes a Reaper project that references the session's audio files in
//!   place (nothing is copied).
//! * [`aaf`] writes an AAF that links to the same files, for Pro Tools, Nuendo,
//!   Resolve, Logic and other DAWs that import AAF.
//! * [`markers_csv`] writes the marker list as CSV for spreadsheets and show reports.
//!
//! All exporters are functions of a [`Session`](oldaw_core::Session) and the session
//! folder; they never modify the audio files (the AAF exporter only checks that they
//! exist).

pub mod aaf;
pub mod markers_csv;
pub mod rpp;

use std::path::{Component, Path, PathBuf};

/// Errors from exporting a session.
#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("could not write {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("nothing to export: {0}")]
    Empty(String),

    /// The session cannot be represented as AAF.
    #[error("could not build the AAF: {0}")]
    Aaf(#[source] oldaw_aaf::AafError),
}

/// Write `text` to `path` atomically (temporary file, sync, rename).
pub(crate) fn write_text(path: &Path, text: &str) -> Result<(), ExportError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| ExportError::Io {
            path: dir.to_path_buf(),
            source: e,
        })?;
    }
    oldaw_core::journal::write_atomic(path, text.as_bytes()).map_err(|e| match e {
        oldaw_core::CoreError::Io { source, .. } => ExportError::Io {
            path: path.to_path_buf(),
            source,
        },
        other => ExportError::Io {
            path: path.to_path_buf(),
            source: std::io::Error::other(other.to_string()),
        },
    })
}

/// How an export file should refer to a session audio file.
///
/// `relative` is the session-relative path stored in the session (forward slashes).
/// When the export file lives inside the session folder the result is a relative
/// path (so the whole folder can be moved or copied to another machine); otherwise
/// it is absolute. Always uses forward slashes.
pub fn audio_reference(session_dir: &Path, relative: &str, export_file: &Path) -> String {
    let export_dir = export_file.parent().unwrap_or_else(|| Path::new(""));
    match export_dir.strip_prefix(session_dir) {
        Ok(inside) => {
            let ups = inside
                .components()
                .filter(|c| matches!(c, Component::Normal(_)))
                .count();
            format!("{}{}", "../".repeat(ups), relative)
        }
        Err(_) => {
            let abs = relative
                .split('/')
                .fold(session_dir.to_path_buf(), |p, part| p.join(part));
            abs.to_string_lossy().replace('\\', "/")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_are_relative_inside_the_session_folder() {
        let dir = Path::new("/shows/Club Night");
        assert_eq!(
            audio_reference(dir, "Audio/001_Kick_T001.wav", &dir.join("Club Night.rpp")),
            "Audio/001_Kick_T001.wav"
        );
        assert_eq!(
            audio_reference(
                dir,
                "Audio/001_Kick_T001.wav",
                &dir.join("Exports").join("x.rpp")
            ),
            "../Audio/001_Kick_T001.wav"
        );
        assert_eq!(
            audio_reference(dir, "Audio/a.wav", Path::new("/elsewhere/x.rpp")),
            "/shows/Club Night/Audio/a.wav"
        );
    }
}
