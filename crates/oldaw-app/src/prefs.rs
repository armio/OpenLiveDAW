//! Preferences that belong to this computer, not to a session: how the operator likes the
//! views laid out. A small `key=value` text file in the platform's configuration directory;
//! a missing or damaged file just means the defaults.

use std::path::{Path, PathBuf};

use crate::arrange_layout::{DEFAULT_ROW_STEP, ROW_HEIGHTS};
use crate::meter_layout::{DEFAULT_STRIP_STEP, STRIP_WIDTHS};

/// Environment variable that overrides the directory of the preferences file.
pub const CONFIG_DIR_ENV: &str = "OLDAW_CONFIG_DIR";
const FILE_NAME: &str = "preferences.txt";
const APP_DIR: &str = "OpenLiveDAW";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prefs {
    /// Index into [`STRIP_WIDTHS`]: the meter size chosen in the Meters view.
    pub meter_step: usize,
    /// Index into [`ROW_HEIGHTS`]: the row height chosen in the Tracks view.
    pub row_step: usize,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            meter_step: DEFAULT_STRIP_STEP,
            row_step: DEFAULT_ROW_STEP,
        }
    }
}

impl Prefs {
    /// Read `key=value` lines. Unknown keys and bad values are ignored, so an old or a newer
    /// file never stops the app.
    pub fn parse(text: &str) -> Prefs {
        let mut prefs = Prefs::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let Ok(number) = value.trim().parse::<usize>() else {
                continue;
            };
            match key.trim() {
                "meter_step" if number < STRIP_WIDTHS.len() => prefs.meter_step = number,
                "row_step" if number < ROW_HEIGHTS.len() => prefs.row_step = number,
                _ => {}
            }
        }
        prefs
    }

    pub fn serialize(&self) -> String {
        format!(
            "# OpenLiveDAW preferences (this computer)\nmeter_step={}\nrow_step={}\n",
            self.meter_step, self.row_step
        )
    }

    pub fn load(path: &Path) -> Prefs {
        std::fs::read_to_string(path)
            .map(|text| Prefs::parse(&text))
            .unwrap_or_default()
    }

    /// Write the file (and its directory). Failing to save a preference is not worth an
    /// alert during a show: the error is returned for logging only.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, self.serialize())
    }
}

/// Where the preferences file lives, from the environment: `OLDAW_CONFIG_DIR` if set, else
/// `~/Library/Application Support/OpenLiveDAW` (macOS), `%APPDATA%\OpenLiveDAW` (Windows),
/// `$XDG_CONFIG_HOME/OpenLiveDAW` or `~/.config/OpenLiveDAW` (elsewhere).
pub fn default_path() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    config_dir(
        var(CONFIG_DIR_ENV).map(PathBuf::from),
        var("HOME").map(PathBuf::from),
        var("XDG_CONFIG_HOME").map(PathBuf::from),
        var("APPDATA").map(PathBuf::from),
    )
    .map(|dir| dir.join(FILE_NAME))
}

/// Whether the operator pointed the preferences somewhere explicitly.
pub fn has_override() -> bool {
    std::env::var_os(CONFIG_DIR_ENV).is_some_and(|v| !v.is_empty())
}

fn config_dir(
    explicit: Option<PathBuf>,
    home: Option<PathBuf>,
    xdg: Option<PathBuf>,
    appdata: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(dir) = explicit {
        return Some(dir);
    }
    if cfg!(target_os = "macos") {
        home.map(|h| h.join("Library/Application Support").join(APP_DIR))
    } else if cfg!(target_os = "windows") {
        appdata.map(|a| a.join(APP_DIR))
    } else {
        xdg.or(home.map(|h| h.join(".config")))
            .map(|c| c.join(APP_DIR))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_round_trip() {
        let prefs = Prefs {
            meter_step: 0,
            row_step: ROW_HEIGHTS.len() - 1,
        };
        assert_eq!(Prefs::parse(&prefs.serialize()), prefs);
        assert_eq!(
            Prefs::parse(&Prefs::default().serialize()),
            Prefs::default()
        );
    }

    #[test]
    fn damaged_or_foreign_content_falls_back_to_defaults() {
        assert_eq!(Prefs::parse(""), Prefs::default());
        assert_eq!(Prefs::parse("\0\0garbage"), Prefs::default());
        let text = "meter_step=999\nrow_step=minus one\nfuture_key=3\nmeter_step = 1 \n";
        assert_eq!(
            Prefs::parse(text),
            Prefs {
                meter_step: 1,
                ..Prefs::default()
            }
        );
    }

    #[test]
    fn saved_preferences_are_read_back_and_a_missing_file_is_fine() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join(FILE_NAME);
        assert_eq!(Prefs::load(&path), Prefs::default());
        let prefs = Prefs {
            meter_step: 1,
            row_step: 0,
        };
        prefs.save(&path).unwrap();
        assert_eq!(Prefs::load(&path), prefs);
    }

    #[test]
    fn the_config_directory_follows_the_platform() {
        let home = Some(PathBuf::from("/home/op"));
        assert_eq!(
            config_dir(Some("/tmp/x".into()), home.clone(), None, None),
            Some(PathBuf::from("/tmp/x"))
        );
        let dir = config_dir(None, home.clone(), None, None).unwrap();
        assert!(dir.ends_with(APP_DIR));
        assert!(dir.starts_with("/home/op"));
        if cfg!(all(unix, not(target_os = "macos"))) {
            assert_eq!(
                config_dir(None, home, Some("/cfg".into()), None),
                Some(PathBuf::from("/cfg/OpenLiveDAW"))
            );
            assert_eq!(config_dir(None, None, None, None), None);
        }
    }
}
