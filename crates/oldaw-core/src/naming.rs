//! File and folder naming.
//!
//! Recorded files must be safe on every file system a show drive might use (APFS,
//! exFAT, NTFS, ext4) and must sort in track order in a file browser, so the track
//! number always comes first:
//!
//! ```text
//! 012_Snare Top_T003.wav      (track 12, "Snare Top", take 3)
//! ```

/// Longest file-name stem we produce for a user-supplied name, in characters.
const MAX_NAME_CHARS: usize = 48;

/// Names Windows reserves regardless of extension.
const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Make `name` safe to use as a file or folder name on any common file system.
///
/// Illegal characters become `_`, runs of whitespace collapse to one space, leading
/// and trailing dots/spaces are removed, and the result is never empty.
pub fn sanitize_file_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut last_space = false;
    for c in name.chars() {
        let c = match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => ' ',
            c => c,
        };
        if c.is_whitespace() {
            if !last_space && !out.is_empty() {
                out.push(' ');
            }
            last_space = true;
        } else {
            out.push(c);
            last_space = false;
        }
    }
    let trimmed = out.trim_matches(|c: char| c == ' ' || c == '.');
    let mut result: String = trimmed.chars().take(MAX_NAME_CHARS).collect();
    // Truncation may expose a trailing space or dot again.
    while result.ends_with(' ') || result.ends_with('.') {
        result.pop();
    }
    if result.is_empty() {
        return "Untitled".to_string();
    }
    let stem = result.split('.').next().unwrap_or("");
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem)) {
        result.insert(0, '_');
    }
    result
}

/// File name (without directory) for the audio file of one track in one take.
///
/// `track_number` is the one-based display position of the track.
pub fn take_file_name(track_number: usize, track_name: &str, take_number: u32) -> String {
    format!(
        "{:03}_{}_T{:03}.wav",
        track_number,
        sanitize_file_name(track_name),
        take_number
    )
}

/// Default session name for a new session created at the given local date and time,
/// e.g. `"Session 2026-11-28 2030"`.
pub fn default_session_name(local: &chrono::NaiveDateTime) -> String {
    local.format("Session %Y-%m-%d %H%M").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_illegal_characters() {
        assert_eq!(sanitize_file_name("Kick In/Out"), "Kick In_Out");
        assert_eq!(sanitize_file_name("  Vox:  Lead?  "), "Vox_ Lead_");
        assert_eq!(sanitize_file_name("a\tb\nc"), "a b c");
        assert_eq!(sanitize_file_name("..."), "Untitled");
        assert_eq!(sanitize_file_name(""), "Untitled");
        assert_eq!(sanitize_file_name("name."), "name");
    }

    #[test]
    fn avoids_reserved_names() {
        assert_eq!(sanitize_file_name("CON"), "_CON");
        assert_eq!(sanitize_file_name("aux"), "_aux");
        assert_eq!(sanitize_file_name("Aux 1"), "Aux 1");
        assert_eq!(sanitize_file_name("com1.backup"), "_com1.backup");
    }

    #[test]
    fn truncates_on_character_boundaries() {
        let long = "é".repeat(200);
        let s = sanitize_file_name(&long);
        assert_eq!(s.chars().count(), 48);
        let spaced = format!("{} tail", "x".repeat(47));
        assert_eq!(sanitize_file_name(&spaced), "x".repeat(47));
    }

    #[test]
    fn take_file_names_sort_in_track_order() {
        let a = take_file_name(2, "Snare Top", 1);
        let b = take_file_name(10, "Bass DI", 1);
        assert_eq!(a, "002_Snare Top_T001.wav");
        assert_eq!(b, "010_Bass DI_T001.wav");
        assert!(a < b);
    }

    #[test]
    fn default_name() {
        let dt = chrono::NaiveDate::from_ymd_opt(2026, 11, 28)
            .unwrap()
            .and_hms_opt(20, 30, 0)
            .unwrap();
        assert_eq!(default_session_name(&dt), "Session 2026-11-28 2030");
    }
}
