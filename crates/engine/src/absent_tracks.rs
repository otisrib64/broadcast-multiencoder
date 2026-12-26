//! Keeps a missing input track from delaying the whole program.
//!
//! The mixer goes ahead as soon as every track has arrived, and waits for the last moment when one
//! has not: 220 ms more latency for everything, measured with one of four tracks. So the first track
//! that does arrive also speaks for the absent ones.

/// Uneven senders deliver tracks up to 0.3 s apart.
const ABSENT_AFTER_MS: u64 = 1_000;

pub struct AbsentTracks {
    /// When each track last delivered, or when the wait for it began.
    last_ms: Vec<Option<u64>>,
    is_absent: Vec<bool>,
}

/// What to do besides pushing the block that arrived.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Attendance {
    /// Tracks to fill with silence for the length of this block.
    pub fill: Vec<usize>,
    /// This track was being filled: its next block does not continue the previous one.
    pub has_returned: bool,
}

impl AbsentTracks {
    pub fn new(tracks: usize) -> Self {
        Self {
            last_ms: vec![None; tracks],
            is_absent: vec![false; tracks],
        }
    }

    pub fn delivered(&mut self, track: usize, now_ms: u64) -> Attendance {
        for last in &mut self.last_ms {
            last.get_or_insert(now_ms);
        }
        self.last_ms[track] = Some(now_ms);
        let has_returned = std::mem::take(&mut self.is_absent[track]);
        for (is_absent, last) in self.is_absent.iter_mut().zip(&self.last_ms) {
            *is_absent |= last.is_some_and(|at| now_ms.saturating_sub(at) > ABSENT_AFTER_MS);
        }
        let speaker = self.is_absent.iter().position(|is_absent| !is_absent);
        let fill = if speaker == Some(track) {
            self.absent().collect()
        } else {
            Vec::new()
        };
        Attendance { fill, has_returned }
    }

    fn absent(&self) -> impl Iterator<Item = usize> + '_ {
        let tracks = self.is_absent.iter().enumerate();
        tracks.filter(|(_, is_absent)| **is_absent).map(|(n, _)| n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every 20 ms until `end_ms`, each track that `delivers` does so; returns what was filled last.
    fn run(
        tracks: &mut AbsentTracks,
        from_ms: u64,
        end_ms: u64,
        delivers: &[usize],
    ) -> Vec<Attendance> {
        let mut last = Vec::new();
        for now_ms in (from_ms..end_ms).step_by(20) {
            last = delivers
                .iter()
                .map(|&track| tracks.delivered(track, now_ms))
                .collect();
        }
        last
    }

    #[test]
    fn fills_tracks_that_never_came_once_per_block() {
        let mut tracks = AbsentTracks::new(4);
        let early = run(&mut tracks, 5_000, 5_900, &[1, 2]);
        assert!(early.iter().all(|a| a.fill.is_empty()));
        let late = run(&mut tracks, 5_900, 6_500, &[1, 2]);
        assert_eq!(late[0].fill, [0, 3]);
        assert_eq!(late[1].fill, [0; 0]);
    }

    #[test]
    fn hands_over_when_the_first_track_disappears_and_comes_back() {
        let mut tracks = AbsentTracks::new(3);
        run(&mut tracks, 0, 2_000, &[0, 1, 2]);
        let without = run(&mut tracks, 2_000, 4_000, &[1, 2]);
        assert_eq!(without[0].fill, [0]);
        assert!(tracks.delivered(0, 4_000).has_returned);
        let again = run(&mut tracks, 4_020, 4_100, &[0, 1, 2]);
        assert!(again.iter().all(|a| *a == Attendance::default()));
    }

    #[test]
    fn starts_over_after_an_outage_of_the_whole_input() {
        let mut tracks = AbsentTracks::new(2);
        run(&mut tracks, 0, 1_000, &[0, 1]);
        assert_eq!(tracks.delivered(0, 9_000).fill, [1]);
        assert!(tracks.delivered(1, 9_001).has_returned);
        assert_eq!(tracks.delivered(0, 9_020), Attendance::default());
    }
}
