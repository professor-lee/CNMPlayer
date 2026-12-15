use crate::app::playback_controller::PlaybackTrack;

#[derive(Debug)]
pub struct PlaylistItem {
    pub song_id: String,
    pub title: String,
}

#[derive(Debug, Default)]
pub struct Playlist {
    rows_revision: Option<u64>,
    pub items: Vec<PlaylistItem>,
    pub selected: usize,
    pub current: Option<usize>,
}

impl Playlist {
    /// Metadata-only changes keep the same rows, including the user's browsing focus.
    pub fn sync(&mut self, tracks: &[PlaybackTrack], revision: u64, current: usize, open: bool) {
        let mut keep_focus = open;
        if self.rows_revision != Some(revision) {
            keep_focus = open
                && self.items.len() <= tracks.len()
                && self
                    .items
                    .iter()
                    .zip(tracks)
                    .all(|(item, track)| item.song_id == track.song_id);
            self.items = tracks
                .iter()
                .enumerate()
                .map(|(index, track)| PlaylistItem {
                    song_id: track.song_id.clone(),
                    title: if track.title.trim().is_empty() {
                        format!("Track {}", index + 1)
                    } else {
                        track.title.clone()
                    },
                })
                .collect();
            self.rows_revision = Some(revision);
        }
        self.current = Some(current);
        if !keep_focus {
            self.selected = current;
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn clamp_selected(&mut self) {
        if self.items.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.items.len() {
            self.selected = self.items.len() - 1;
        }
    }

    pub fn move_up(&mut self) {
        if self.selected > 0 {
            self.selected -= 1;
        }
    }

    pub fn move_down(&mut self) {
        if !self.items.is_empty() {
            self.selected = (self.selected + 1).min(self.items.len() - 1);
        }
    }
}
