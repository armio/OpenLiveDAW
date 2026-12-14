//! Text formatting helpers for the UI. Pure functions, unit-tested without a window.

use oldaw_core::engine_api::{ConsoleState, DeviceState, TransportState};
use oldaw_core::time::format_duration_coarse;
use oldaw_core::{FrameRate, Frames, SampleRate, Timecode, TimelineMode};

/// `HH:MM:SS` for the primary time display (whole seconds, always with hours).
pub fn clock_hms(frames: Frames, sr: SampleRate) -> String {
    let total = frames / sr.hz() as u64;
    format!(
        "{:02}:{:02}:{:02}",
        total / 3600,
        (total / 60) % 60,
        total % 60
    )
}

/// `MM:SS` or `H:MM:SS` for compact lists and toasts.
pub fn clock_short(frames: Frames, sr: SampleRate) -> String {
    let total = frames / sr.hz() as u64;
    let (h, m, s) = (total / 3600, (total / 60) % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// A frame rate without the unit, for a narrow value field: "25", "29.97 DF".
pub fn frame_rate_short(rate: FrameRate) -> String {
    rate.label().replace(" fps", "")
}

/// A frame rate spelled out for a list of choices: drop-frame and non-drop are named.
pub fn frame_rate_long(rate: FrameRate) -> &'static str {
    match rate {
        FrameRate::Fps29_97Df => "29.97 fps drop-frame",
        FrameRate::Fps29_97 => "29.97 fps non-drop",
        other => other.label(),
    }
}

/// SMPTE timecode of a timeline position.
pub fn timecode(frames: Frames, sr: SampleRate, rate: FrameRate) -> String {
    Timecode::from_samples(frames, sr, rate).to_string()
}

/// Time of day as `HH:MM:SS` from seconds since local midnight.
pub fn time_of_day(secs_since_midnight: u32) -> String {
    let s = secs_since_midnight % 86_400;
    format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

/// Recording time left on the disk, e.g. `"5 h 12 min"`; `"--"` when unknown.
pub fn disk_remaining(secs: Option<u64>) -> String {
    match secs {
        Some(s) => format_duration_coarse(s),
        None => "--".to_string(),
    }
}

/// How urgent a remaining-disk-time value is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Urgency {
    Normal,
    Warning,
    Critical,
}

/// Disk time thresholds: under 30 minutes is a warning, under 5 minutes critical.
pub fn disk_urgency(secs: Option<u64>) -> Urgency {
    match secs {
        Some(s) if s < 5 * 60 => Urgency::Critical,
        Some(s) if s < 30 * 60 => Urgency::Warning,
        _ => Urgency::Normal,
    }
}

/// Capture buffer thresholds: 50 % is a warning, 85 % critical.
pub fn buffer_urgency(fill: f32) -> Urgency {
    if fill >= 0.85 {
        Urgency::Critical
    } else if fill >= 0.5 {
        Urgency::Warning
    } else {
        Urgency::Normal
    }
}

/// A `0.0..=1.0` fraction as a whole percentage, e.g. `"7%"`.
pub fn percent(fraction: f32) -> String {
    let p = if fraction.is_finite() {
        (fraction.clamp(0.0, 1.0) * 100.0).round() as u32
    } else {
        0
    };
    format!("{p}%")
}

/// Sample rate for the status cluster: `"48 kHz"`, `"44.1 kHz"`.
pub fn sample_rate_short(hz: u32) -> String {
    oldaw_core::khz(hz)
}

/// Dropout count: `"No drops"`, `"1 drop"`, `"12 drops"`.
pub fn dropouts(count: u64) -> String {
    match count {
        0 => "No drops".to_string(),
        1 => "1 drop".to_string(),
        n => format!("{n} drops"),
    }
}

/// A level in dBFS with one decimal and a fixed width, e.g. `" -12.3 dB"`; `"-inf dB"` at or
/// below the meter floor.
pub fn db(level_db: f32, floor_db: f32) -> String {
    if !level_db.is_finite() || level_db <= floor_db {
        "  -inf dB".to_string()
    } else {
        format!("{level_db:>6.1} dB")
    }
}

/// Transport state chip text.
pub fn transport_label(state: TransportState) -> &'static str {
    match state {
        TransportState::Stopped => "IDLE",
        TransportState::Playing => "PLAY",
        TransportState::Recording => "REC",
    }
}

/// Console link text for the status cluster.
pub fn console_label(state: ConsoleState) -> &'static str {
    match state {
        ConsoleState::Disabled => "Console off",
        ConsoleState::Connecting => "Console ...",
        ConsoleState::Connected => "Console OK",
        ConsoleState::Lost => "Console lost",
    }
}

/// Device text for the status cluster, e.g. `"48 kHz · Dante Virtual Soundcard"`. The rate
/// comes first so it survives truncation of a long device name.
pub fn device_label(state: DeviceState, name: Option<&str>, sample_rate: Option<u32>) -> String {
    match state {
        DeviceState::Closed => "No device".to_string(),
        DeviceState::Reconnecting => "Reconnecting".to_string(),
        DeviceState::Running => {
            let rate = sample_rate.map(sample_rate_short);
            match (name, rate) {
                (Some(n), Some(r)) => format!("{r} · {n}"),
                (Some(n), None) => n.to_string(),
                (None, Some(r)) => r,
                (None, None) => "Device".to_string(),
            }
        }
    }
}

/// Shorten `text` to `max_chars` by cutting the START (for paths, whose end matters most).
pub fn ellipsize_start(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let tail: String = text.chars().skip(count - keep).collect();
    format!("\u{2026}{tail}")
}

/// Shorten `text` to at most `max_chars` characters, ending with an ellipsis when cut.
pub fn ellipsize(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars == 0 {
        return String::new();
    }
    let kept: String = text.chars().take(max_chars - 1).collect();
    format!("{}…", kept.trim_end())
}

/// What a take is called on screen: its name, or "Take N" while it has none (the engine
/// starts takes unnamed).
pub fn take_title(number: u32, name: &str) -> String {
    match name.trim() {
        "" => format!("Take {number}"),
        name => name.to_string(),
    }
}

fn takes(count: usize) -> String {
    if count == 1 {
        "1 take".to_string()
    } else {
        format!("{count} takes")
    }
}

/// The name of a timeline mode as the Setup view writes it.
pub fn timeline_mode_name(mode: TimelineMode) -> &'static str {
    match mode {
        TimelineMode::Sequential { .. } => "Sequential",
        TimelineMode::TimeOfDay => "Time of day",
    }
}

/// What the two timeline modes mean (helper text under the choice in Setup).
pub const TIMELINE_MODE_HELP: &str = "Sequential: takes follow each other. Time of day: takes sit at the clock time they \
     were recorded.";

/// Body of the "Move existing takes?" dialog.
pub fn move_takes_question(
    mode: TimelineMode,
    takes_in_session: usize,
    collisions: usize,
) -> String {
    let have = if takes_in_session == 1 {
        "This session already has 1 take.".to_string()
    } else {
        format!("This session already has {takes_in_session} takes.")
    };
    let moving = match mode {
        TimelineMode::TimeOfDay => {
            "Move them to the clock time they were recorded at, or use the clock only for \
             takes recorded from now on?"
                .to_string()
        }
        TimelineMode::Sequential { gap_secs } => format!(
            "Move them so that they follow each other in the order they were recorded, \
             {gap_secs} s apart, or place only takes recorded from now on that way?"
        ),
    };
    let overlap = match collisions {
        0 => String::new(),
        1 => " 1 take starts at a clock time that another take already covers; it will sit \
              right after that take."
            .to_string(),
        n => format!(
            " {n} takes start at clock times that other takes already cover; each will sit \
             right after the take before it."
        ),
    };
    format!(
        "{have} {moving}{overlap} Markers and the loop move with their take. The audio files \
         do not change."
    )
}

/// Setup hint: `count` existing takes are not where `mode` puts takes.
pub fn takes_out_of_place(mode: TimelineMode, count: usize) -> String {
    let (are, place) = match (mode, count) {
        (TimelineMode::TimeOfDay, 1) => ("is", "its clock time"),
        (TimelineMode::TimeOfDay, _) => ("are", "their clock time"),
        (TimelineMode::Sequential { .. }, 1) => ("is", "its place in the sequence"),
        (TimelineMode::Sequential { .. }, _) => ("are", "their place in the sequence"),
    };
    format!(
        "{} recorded earlier {are} not at {place}. Tap {} again to move {}.",
        takes(count),
        timeline_mode_name(mode),
        if count == 1 { "it" } else { "them" }
    )
}

/// Toast after the timeline mode changed without moving takes; `kept` existing takes are
/// not where the new mode would put them.
pub fn timeline_mode_changed(mode: TimelineMode, kept: usize) -> String {
    let new_takes = match mode {
        TimelineMode::Sequential { .. } => "New takes follow the last one.",
        TimelineMode::TimeOfDay => "New takes sit at the clock time they are recorded.",
    };
    let existing = match kept {
        0 => String::new(),
        1 => " 1 existing take stays where it is.".to_string(),
        n => format!(" {n} existing takes stay where they are."),
    };
    format!(
        "Timeline: {}. {new_takes}{existing}",
        timeline_mode_name(mode)
    )
}

/// Toast after existing takes were moved to their place under `mode`.
pub fn takes_moved(mode: TimelineMode, moved: usize, collisions: usize) -> String {
    match mode {
        TimelineMode::Sequential { gap_secs } => format!(
            "Sequential: {} moved, now one after the other, {gap_secs} s apart.",
            takes(moved)
        ),
        TimelineMode::TimeOfDay => {
            let overlap = match collisions {
                0 => String::new(),
                1 => " 1 take overlapped an earlier one and sits right after it.".to_string(),
                n => format!(" {n} takes overlapped earlier ones and sit right after them."),
            };
            format!(
                "Time of day: {} moved to the clock time of recording.{overlap}",
                takes(moved)
            )
        }
    }
}

/// Inclusive 1-based range label for a page of tracks: `"1–64"`.
pub fn track_range(first_index: usize, count: usize) -> String {
    if count == 0 {
        "–".to_string()
    } else {
        format!("{}–{}", first_index + 1, first_index + count)
    }
}

/// One-based track numbers as compact ranges: `[3, 5, 6, 7, 33, 34]` becomes
/// "3, 5–7, 33–34". With more than `max_parts` ranges the rest is summed up as "+ n more"
/// so that the text keeps a bounded length.
pub fn number_ranges(numbers: &[usize], max_parts: usize) -> String {
    let mut sorted = numbers.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut parts: Vec<(usize, usize)> = Vec::new();
    for n in sorted {
        match parts.last_mut() {
            Some((_, end)) if *end + 1 == n => *end = n,
            _ => parts.push((n, n)),
        }
    }
    let shown = parts.len().min(max_parts.max(1));
    let mut text = parts[..shown]
        .iter()
        .map(|(a, b)| {
            if a == b {
                a.to_string()
            } else {
                format!("{a}–{b}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let rest: usize = parts[shown..].iter().map(|(a, b)| b - a + 1).sum();
    if rest > 0 {
        text.push_str(&format!(" + {rest} more"));
    }
    text
}

/// The warning after RECORD started without some armed tracks (the demo engine says what
/// the real one says).
pub fn tracks_not_recorded(numbers: &[usize], inputs: u16) -> String {
    let count = numbers.len();
    format!(
        "{count} armed track{} not being recorded (track{} {}): {} input{} beyond the {inputs} \
         channels of the device. Reassign the inputs or reopen the device with more channels.",
        if count == 1 { " is" } else { "s are" },
        if count == 1 { "" } else { "s" },
        number_ranges(numbers, 4),
        if count == 1 { "its" } else { "their" },
        if count == 1 { " is" } else { "s are" },
    )
}

/// The toast after a take: how many files were really written and which armed tracks are
/// not among them.
pub fn take_files_summary(take: &oldaw_core::Take, missing: &[usize]) -> String {
    let files = take.files.len();
    let mut text = format!(
        "{} finished: {files} file{} written.",
        take_title(take.number, &take.name),
        if files == 1 { "" } else { "s" }
    );
    if !missing.is_empty() {
        text.push_str(&format!(
            " Not recorded (no input): track{} {}.",
            if missing.len() == 1 { "" } else { "s" },
            number_ranges(missing, 4)
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_ranges_are_compact_and_bounded() {
        assert_eq!(number_ranges(&[], 3), "");
        assert_eq!(number_ranges(&[7], 3), "7");
        assert_eq!(number_ranges(&(33..=48).collect::<Vec<_>>(), 3), "33–48");
        assert_eq!(number_ranges(&[34, 3, 5, 6, 7, 33], 3), "3, 5–7, 33–34");
        assert_eq!(number_ranges(&[1, 3, 5, 7, 8], 2), "1, 3 + 3 more");
    }

    const SR: SampleRate = SampleRate::SR_48000;

    #[test]
    fn unnamed_takes_are_called_by_their_number() {
        assert_eq!(take_title(3, ""), "Take 3");
        assert_eq!(take_title(3, "  "), "Take 3");
        assert_eq!(take_title(3, "Soundcheck"), "Soundcheck");
    }

    #[test]
    fn clocks() {
        assert_eq!(clock_hms(0, SR), "00:00:00");
        assert_eq!(clock_hms(48_000 * 3723 + 47_999, SR), "01:02:03");
        assert_eq!(clock_short(48_000 * 75, SR), "01:15");
        assert_eq!(clock_short(48_000 * 3675, SR), "1:01:15");
        assert_eq!(time_of_day(21 * 3600 + 34 * 60 + 7), "21:34:07");
        assert_eq!(time_of_day(86_400 + 5), "00:00:05");
    }

    #[test]
    fn frame_rates_are_named_for_fields_and_choices() {
        assert_eq!(frame_rate_short(FrameRate::Fps25), "25");
        assert_eq!(frame_rate_short(FrameRate::Fps29_97Df), "29.97 DF");
        assert_eq!(frame_rate_long(FrameRate::Fps23_976), "23.976 fps");
        assert_eq!(
            frame_rate_long(FrameRate::Fps29_97Df),
            "29.97 fps drop-frame"
        );
        assert_eq!(frame_rate_long(FrameRate::Fps29_97), "29.97 fps non-drop");
        // Every choice reads differently.
        let mut names: Vec<_> = FrameRate::ALL.into_iter().map(frame_rate_long).collect();
        names.dedup();
        assert_eq!(names.len(), FrameRate::ALL.len());
    }

    #[test]
    fn timecode_has_frames() {
        assert_eq!(
            timecode(48_000 + 1920 * 3, SR, FrameRate::Fps25),
            "00:00:01:03"
        );
    }

    #[test]
    fn disk_and_buffer() {
        assert_eq!(disk_remaining(Some(5 * 3600 + 12 * 60)), "5 h 12 min");
        assert_eq!(disk_remaining(None), "--");
        assert_eq!(disk_urgency(Some(10_000)), Urgency::Normal);
        assert_eq!(disk_urgency(Some(29 * 60)), Urgency::Warning);
        assert_eq!(disk_urgency(Some(60)), Urgency::Critical);
        assert_eq!(disk_urgency(None), Urgency::Normal);
        assert_eq!(buffer_urgency(0.03), Urgency::Normal);
        assert_eq!(buffer_urgency(0.6), Urgency::Warning);
        assert_eq!(buffer_urgency(0.9), Urgency::Critical);
        assert_eq!(percent(0.034), "3%");
        assert_eq!(percent(1.7), "100%");
        assert_eq!(percent(f32::NAN), "0%");
    }

    #[test]
    fn small_labels() {
        assert_eq!(sample_rate_short(48_000), "48 kHz");
        assert_eq!(sample_rate_short(44_100), "44.1 kHz");
        assert_eq!(dropouts(0), "No drops");
        assert_eq!(dropouts(1), "1 drop");
        assert_eq!(dropouts(3), "3 drops");
        assert_eq!(db(-12.34, -60.0), " -12.3 dB");
        assert_eq!(db(-60.0, -60.0), "  -inf dB");
        assert_eq!(db(-12.34, -60.0).len(), db(-3.0, -60.0).len());
        assert_eq!(transport_label(TransportState::Recording), "REC");
        assert_eq!(
            device_label(DeviceState::Closed, Some("X"), Some(48_000)),
            "No device"
        );
        assert_eq!(
            device_label(DeviceState::Running, Some("Dante"), Some(48_000)),
            "48 kHz · Dante"
        );
    }

    #[test]
    fn ellipsis_and_ranges() {
        assert_eq!(ellipsize("Kick In", 10), "Kick In");
        assert_eq!(ellipsize("Rack Tom 1", 6), "Rack…");
        assert_eq!(ellipsize("Überlänge", 4), "Übe…");
        assert_eq!(ellipsize("abc", 0), "");
        assert_eq!(track_range(0, 64), "1–64");
        assert_eq!(track_range(64, 64), "65–128");
        assert_eq!(track_range(0, 0), "–");
    }
}
