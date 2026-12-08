//! Track selection and paging shared by the arrange view: the multi-select set ([Select]
//! mode, so arming a group never needs a modifier key) and the page-button maths.

use oldaw_core::{Track, TrackId};

/// The tracks picked in multi-select mode.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    ids: Vec<TrackId>,
}

impl Selection {
    pub fn contains(&self, id: TrackId) -> bool {
        self.ids.contains(&id)
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    /// Tap on a row: in if it was out, out if it was in.
    pub fn toggle(&mut self, id: TrackId) {
        match self.ids.iter().position(|x| *x == id) {
            Some(index) => {
                self.ids.remove(index);
            }
            None => self.ids.push(id),
        }
    }

    pub fn clear(&mut self) {
        self.ids.clear();
    }

    /// [Select all] / [Select none]: everything unless everything is already selected.
    pub fn toggle_all(&mut self, tracks: &[Track]) {
        if self.len() == tracks.len() {
            self.ids.clear();
        } else {
            self.ids = tracks.iter().map(|t| t.id).collect();
        }
    }

    /// Forget tracks that no longer exist.
    pub fn retain_existing(&mut self, tracks: &[Track]) {
        self.ids.retain(|id| tracks.iter().any(|t| t.id == *id));
    }

    /// The selection in session order (not tap order), for commands.
    pub fn in_session_order(&self, tracks: &[Track]) -> Vec<TrackId> {
        tracks
            .iter()
            .map(|t| t.id)
            .filter(|id| self.contains(*id))
            .collect()
    }
}

/// First row index after turning a page: whole pages, never past the last full page.
pub fn page_target(top: usize, rows_visible: usize, count: usize, forward: bool) -> usize {
    let page = rows_visible.max(1);
    let last_top = count.saturating_sub(page);
    if forward {
        (top + page).min(last_top)
    } else {
        top.saturating_sub(page)
    }
}

/// "1–9 of 48" for the page indicator.
pub fn range_label(top: usize, rows_visible: usize, count: usize) -> String {
    if count == 0 {
        return "0 of 0".to_string();
    }
    let first = top.min(count - 1) + 1;
    let last = (top + rows_visible.max(1)).min(count);
    format!("{first}–{last} of {count}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use oldaw_core::{SampleFormat, SampleRate, Session};

    fn tracks(count: u16) -> Vec<Track> {
        let mut session = Session::new(
            "Test".to_string(),
            SampleRate::SR_48000,
            SampleFormat::Pcm24,
        );
        let event = session.tracks_added_event(count, 0, "Ch");
        session.apply(&event).unwrap();
        session.tracks
    }

    #[test]
    fn selection_toggles_and_keeps_session_order() {
        let tracks = tracks(6);
        let mut selection = Selection::default();
        selection.toggle(tracks[4].id);
        selection.toggle(tracks[1].id);
        selection.toggle(tracks[3].id);
        assert_eq!(selection.len(), 3);
        assert!(selection.contains(tracks[1].id) && !selection.contains(tracks[0].id));
        assert_eq!(
            selection.in_session_order(&tracks),
            vec![tracks[1].id, tracks[3].id, tracks[4].id]
        );
        selection.toggle(tracks[3].id);
        assert_eq!(
            selection.in_session_order(&tracks),
            vec![tracks[1].id, tracks[4].id]
        );
    }

    #[test]
    fn select_all_then_none_and_removed_tracks_are_forgotten() {
        let tracks = tracks(4);
        let mut selection = Selection::default();
        selection.toggle(tracks[2].id);
        selection.toggle_all(&tracks);
        assert_eq!(selection.len(), 4);
        selection.toggle_all(&tracks);
        assert_eq!(selection.len(), 0);
        selection.toggle_all(&tracks);
        selection.retain_existing(&tracks[..2]);
        assert_eq!(
            selection.in_session_order(&tracks),
            vec![tracks[0].id, tracks[1].id]
        );
        selection.clear();
        assert_eq!(selection.len(), 0);
    }

    #[test]
    fn paging_moves_whole_pages_and_stops_at_the_ends() {
        assert_eq!(page_target(0, 9, 48, true), 9);
        assert_eq!(page_target(36, 9, 48, true), 39, "last page is full");
        assert_eq!(page_target(39, 9, 48, true), 39);
        assert_eq!(page_target(39, 9, 48, false), 30);
        assert_eq!(page_target(4, 9, 48, false), 0);
        assert_eq!(page_target(0, 9, 5, true), 0, "everything fits");
        assert_eq!(page_target(0, 0, 5, true), 1, "a page is at least one row");
    }

    #[test]
    fn range_label_counts_from_one() {
        assert_eq!(range_label(0, 9, 48), "1–9 of 48");
        assert_eq!(range_label(39, 9, 48), "40–48 of 48");
        assert_eq!(range_label(0, 9, 5), "1–5 of 5");
        assert_eq!(range_label(0, 9, 0), "0 of 0");
    }
}
