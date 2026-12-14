//! Preferences that belong to this computer, not to a session: how the operator likes the
//! views laid out. A small `key=value` text file in the platform's configuration directory;
//! a missing or damaged file just means the defaults.

use std::path::{Path, PathBuf};

use oldaw_core::FrameRate;

use crate::arrange_layout::{DEFAULT_ROW_STEP, FollowMode, ROW_HEIGHTS};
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
    /// How the Tracks view follows the playhead (the Follow button).
    pub follow: FollowMode,
    /// The timecode frame rate chosen last: the starting value of the New session dialog.
    pub frame_rate: FrameRate,
    /// The Tracks view's "View & loop" panel (zoom, row height, follow, loop) is open.
    pub view_panel_open: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            meter_step: DEFAULT_STRIP_STEP,
            row_step: DEFAULT_ROW_STEP,
            follow: FollowMode::default(),
            frame_rate: DEFAULT_FRAME_RATE,
            view_panel_open: true,
        }
    }
}

/// Frame rate of a new session until the operator chooses another one.
pub const DEFAULT_FRAME_RATE: FrameRate = FrameRate::Fps25;

/// The word a frame rate is stored under (the same spelling as in a session file).
pub fn frame_rate_key(rate: FrameRate) -> &'static str {
    match rate {
        FrameRate::Fps23_976 => "23.976",
        FrameRate::Fps24 => "24",
        FrameRate::Fps25 => "25",
        FrameRate::Fps29_97Df => "29.97df",
        FrameRate::Fps29_97 => "29.97",
        FrameRate::Fps30 => "30",
    }
}

fn frame_rate_from_key(key: &str) -> Option<FrameRate> {
    FrameRate::ALL
        .into_iter()
        .find(|rate| frame_rate_key(*rate).eq_ignore_ascii_case(key))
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
            let value = value.trim();
            let step = |count: usize| value.parse::<usize>().ok().filter(|n| *n < count);
            match key.trim() {
                "meter_step" => {
                    prefs.meter_step = step(STRIP_WIDTHS.len()).unwrap_or(prefs.meter_step)
                }
                "row_step" => prefs.row_step = step(ROW_HEIGHTS.len()).unwrap_or(prefs.row_step),
                "follow" => prefs.follow = FollowMode::from_key(value).unwrap_or(prefs.follow),
                "frame_rate" => {
                    prefs.frame_rate = frame_rate_from_key(value).unwrap_or(prefs.frame_rate)
                }
                "view_panel" => match value {
                    "open" => prefs.view_panel_open = true,
                    "closed" => prefs.view_panel_open = false,
                    _ => {}
                },
                _ => {}
            }
        }
        prefs
    }

    pub fn serialize(&self) -> String {
        format!(
            "# OpenLiveDAW preferences (this computer)\nmeter_step={}\nrow_step={}\nfollow={}\nframe_rate={}\nview_panel={}\n",
            self.meter_step,
            self.row_step,
            self.follow.key(),
            frame_rate_key(self.frame_rate),
            if self.view_panel_open {
                "open"
            } else {
                "closed"
            }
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
            follow: FollowMode::Continuous,
            frame_rate: FrameRate::Fps29_97Df,
            view_panel_open: false,
        };
        assert_eq!(Prefs::parse(&prefs.serialize()), prefs);
        for follow in FollowMode::ALL {
            let prefs = Prefs {
                follow,
                ..Prefs::default()
            };
            assert_eq!(Prefs::parse(&prefs.serialize()).follow, follow);
        }
        assert_eq!(Prefs::default().follow, FollowMode::Page);
        // A file written before the follow modes existed keeps the default.
        assert_eq!(
            Prefs::parse("meter_step=1\nrow_step=1\n").follow,
            FollowMode::Page
        );
        assert_eq!(Prefs::parse("follow=sideways\n").follow, FollowMode::Page);
        assert_eq!(Prefs::parse(" follow = off \n").follow, FollowMode::Off);
        // The View & loop panel is open until it is closed, and stays closed.
        assert!(Prefs::default().view_panel_open);
        assert!(!Prefs::parse("view_panel=closed\n").view_panel_open);
        assert!(Prefs::parse("view_panel=sideways\n").view_panel_open);
        assert_eq!(
            Prefs::parse(&Prefs::default().serialize()),
            Prefs::default()
        );
    }

    #[test]
    fn the_frame_rate_round_trips_and_unknown_values_fall_back() {
        assert_eq!(Prefs::default().frame_rate, FrameRate::Fps25);
        for frame_rate in FrameRate::ALL {
            let prefs = Prefs {
                frame_rate,
                ..Prefs::default()
            };
            assert_eq!(Prefs::parse(&prefs.serialize()).frame_rate, frame_rate);
        }
        // Drop-frame and non-drop are different keys.
        assert_eq!(
            Prefs::parse("frame_rate=29.97\n").frame_rate,
            FrameRate::Fps29_97
        );
        assert_eq!(
            Prefs::parse(" frame_rate = 29.97DF \n").frame_rate,
            FrameRate::Fps29_97Df
        );
        // A file from before the key existed, or a rate this version does not know.
        assert_eq!(Prefs::parse("meter_step=1\n").frame_rate, FrameRate::Fps25);
        for bad in ["frame_rate=50\n", "frame_rate=\n", "frame_rate=fast\n"] {
            assert_eq!(Prefs::parse(bad).frame_rate, FrameRate::Fps25, "{bad}");
        }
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
            follow: FollowMode::Off,
            frame_rate: FrameRate::Fps23_976,
            view_panel_open: false,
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
