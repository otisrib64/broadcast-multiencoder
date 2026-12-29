//! Keeps a missing input track from delaying the whole program.
//!
//! The mixer goes ahead as soon as every track has arrived, and waits for the last moment when one
//! has not: 220 ms more latency for everything, measured with one of four tracks. So the first track
//! that does arrive also speaks for the absent ones.

/// Uneven senders deliver tracks up to 0.3 s apart.
const ABSENT_AFTER_MS: u64 = 1_000;
/// The demuxer hands over the last packet of a track seconds after the track ended. Taking that
/// for a return would make the mixer wait all over again.
const RETURN_CONFIRM_MS: u64 = 200;
/// A few leftovers spread over that time are no return either. An AAC track sends 47 blocks per second.
const RETURN_CONFIRM_BLOCKS: u32 = 8;
/// A third of what AAC sends. A trickle below that would keep the mixer waiting for every block.
const RETURN_BLOCKS_PER_S: u64 = 16;
/// Counts start over, so that a long trickle does not hold back the real return.
const RETURN_WINDOW_MS: u64 = 1_000;

pub struct AbsentTracks {
    /// When each track last delivered, or when the wait for it began.
    last_ms: Vec<Option<u64>>,
    is_absent: Vec<bool>,
    /// Since when, and with how many blocks, an absent track is delivering again.
    returning: Vec<Option<(u64, u32)>>,
}

/// What to do besides pushing the block that arrived.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Attendance {
    /// Tracks to fill with silence for the length of this block.
    pub fill: Vec<usize>,
    /// This track is still being filled: the block that arrived must be dropped.
    pub is_unconfirmed: bool,
    /// This track was being filled: its next block does not continue the previous one.
    pub has_returned: bool,
}

impl AbsentTracks {
    pub fn new(tracks: usize) -> Self {
        Self {
            last_ms: vec![None; tracks],
            is_absent: vec![false; tracks],
            returning: vec![None; tracks],
        }
    }

    pub fn delivered(&mut self, track: usize, now_ms: u64) -> Attendance {
        let is_overdue =
            |last: &Option<u64>| last.is_none_or(|at| now_ms.saturating_sub(at) > ABSENT_AFTER_MS);
        if self.last_ms.iter().all(is_overdue) {
            // The whole input was away: every track gets the same chance to come back.
            self.last_ms.fill(Some(now_ms));
            self.is_absent.fill(false);
            self.returning.fill(None);
        }
        let was_away = is_overdue(&self.last_ms[track]);
        self.last_ms[track] = Some(now_ms);
        let has_returned = self.is_absent[track] && self.confirm_return(track, was_away, now_ms);
        if has_returned {
            self.is_absent[track] = false;
        }
        for (is_absent, last) in self.is_absent.iter_mut().zip(&self.last_ms) {
            *is_absent |= last.is_some_and(|at| now_ms.saturating_sub(at) > ABSENT_AFTER_MS);
        }
        let speaker = self.is_absent.iter().position(|is_absent| !is_absent);
        let fill = if speaker == Some(track) {
            self.absent().collect()
        } else {
            Vec::new()
        };
        Attendance {
            fill,
            is_unconfirmed: self.is_absent[track],
            has_returned,
        }
    }

    fn confirm_return(&mut self, track: usize, was_away: bool, now_ms: u64) -> bool {
        let returning = &mut self.returning[track];
        let (since_ms, blocks) = returning
            .filter(|(since_ms, _)| {
                !was_away && now_ms.saturating_sub(*since_ms) <= RETURN_WINDOW_MS
            })
            .map_or((now_ms, 1), |(since_ms, blocks)| (since_ms, blocks + 1));
        let elapsed_ms = now_ms.saturating_sub(since_ms);
        let is_confirmed = elapsed_ms >= RETURN_CONFIRM_MS
            && blocks >= RETURN_CONFIRM_BLOCKS
            && u64::from(blocks) * 1_000 >= RETURN_BLOCKS_PER_S * elapsed_ms;
        *returning = (!is_confirmed).then_some((since_ms, blocks));
        is_confirmed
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
        run(&mut tracks, 4_000, 4_200, &[0, 1, 2]);
        assert!(tracks.delivered(0, 4_200).has_returned);
        let again = run(&mut tracks, 4_200, 4_300, &[0, 1, 2]);
        assert!(again.iter().all(|a| *a == Attendance::default()));
    }

    #[test]
    fn keeps_filling_when_a_leftover_packet_arrives() {
        let mut tracks = AbsentTracks::new(2);
        run(&mut tracks, 0, 1_000, &[0, 1]);
        run(&mut tracks, 1_000, 4_000, &[0]);
        for leftover_ms in [4_000, 4_001, 7_000] {
            let leftover = tracks.delivered(1, leftover_ms);
            assert!(leftover.is_unconfirmed && !leftover.has_returned);
            assert_eq!(tracks.delivered(0, leftover_ms).fill, [1]);
            run(&mut tracks, leftover_ms, leftover_ms + 2_900, &[0]);
        }
    }

    #[test]
    fn keeps_filling_when_leftovers_are_spread_over_the_confirmation_time() {
        let mut tracks = AbsentTracks::new(2);
        run(&mut tracks, 0, 1_000, &[0, 1]);
        run(&mut tracks, 1_000, 4_000, &[0]);
        for leftover_ms in [4_000, 4_300, 4_600] {
            assert!(tracks.delivered(1, leftover_ms).is_unconfirmed);
            tracks.delivered(0, leftover_ms);
        }
    }

    #[test]
    fn keeps_filling_through_a_trickle_and_takes_back_what_follows_it() {
        for every_ms in [100, 300, 620] {
            let mut tracks = AbsentTracks::new(2);
            run(&mut tracks, 0, 1_000, &[0, 1]);
            run(&mut tracks, 1_000, 4_000, &[0]);
            for now_ms in (4_000..12_000).step_by(20) {
                tracks.delivered(0, now_ms);
                if (now_ms - 4_000) % every_ms == 0 {
                    let trickle = tracks.delivered(1, now_ms);
                    assert!(trickle.is_unconfirmed, "{every_ms} ms, at {now_ms}");
                }
            }
            let back = (12_000..13_500).step_by(20).filter(|&at| {
                tracks.delivered(0, at);
                tracks.delivered(1, at).has_returned
            });
            assert_eq!(back.count(), 1, "{every_ms} ms");
        }
    }

    #[test]
    fn takes_back_a_track_that_arrives_in_bursts() {
        let mut tracks = AbsentTracks::new(2);
        run(&mut tracks, 0, 1_000, &[0, 1]);
        run(&mut tracks, 1_000, 4_000, &[0]);
        let bursts = [4_000, 4_300].into_iter().flat_map(|at| [at; 14]);
        let returns = bursts.filter(|&at| tracks.delivered(1, at).has_returned);
        assert_eq!(returns.count(), 1);
    }

    #[test]
    fn starts_over_after_an_outage_of_the_whole_input() {
        let mut tracks = AbsentTracks::new(2);
        run(&mut tracks, 0, 1_000, &[0, 1]);
        let back = run(&mut tracks, 9_000, 9_100, &[0, 1]);
        assert!(back.iter().all(|a| *a == Attendance::default()));
    }
}
