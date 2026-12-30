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
/// Tracks are compared over this time. Twice in a row, because after a sender hung the blocks of one
/// track may all come before those of another.
const COMPARE_WINDOW_MS: u64 = 1_000;
const TRICKLE_WINDOWS: u8 = 2;
/// Counts start over, so that a long trickle does not hold back the real return.
const RETURN_WINDOW_MS: u64 = 1_000;

/// Track arrivals by mixer slot. Only mapped input tracks have slots.
pub struct AbsentTracks {
    /// When each track last delivered, or when the wait for it began.
    last_ms: Vec<Option<u64>>,
    is_absent: Vec<bool>,
    /// Since when, and with how many blocks, an absent track is delivering again.
    returning: Vec<Option<(u64, u32)>>,
    compared_since_ms: u64,
    /// Blocks of each track since then.
    blocks: Vec<u64>,
    /// How many comparisons in a row each track lost.
    trickles: Vec<u8>,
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
    /// Allocate one slot per used track, in ascending input track order.
    pub fn new(tracks: usize) -> Self {
        Self {
            last_ms: vec![None; tracks],
            is_absent: vec![false; tracks],
            returning: vec![None; tracks],
            compared_since_ms: 0,
            blocks: vec![0; tracks],
            trickles: vec![0; tracks],
        }
    }

    /// Record an arrival on a decoder thread at monotonic program time in milliseconds.
    /// Pass a zero-based mixer slot (`< tracks`). Returned fill indices use the same numbering.
    pub fn delivered(&mut self, track: usize, now_ms: u64) -> Attendance {
        let is_overdue =
            |last: &Option<u64>| last.is_none_or(|at| now_ms.saturating_sub(at) > ABSENT_AFTER_MS);
        if self.last_ms.iter().all(is_overdue) {
            // The whole input was away: every track gets the same chance to come back.
            self.last_ms.fill(Some(now_ms));
            self.is_absent.fill(false);
            self.returning.fill(None);
            self.compare_from(now_ms);
            self.trickles.fill(0);
        }
        self.blocks[track] += 1;
        self.drop_trickles(now_ms);
        // Check overdue before updating `last_ms[track]` so return confirmation sees gaps.
        let was_away = is_overdue(&self.last_ms[track]);
        self.last_ms[track] = Some(now_ms);
        let has_returned = self.is_absent[track] && self.confirm_return(track, was_away, now_ms);
        if has_returned {
            self.is_absent[track] = false;
        }
        for (is_absent, last) in self.is_absent.iter_mut().zip(&self.last_ms) {
            *is_absent |= last.is_some_and(|at| now_ms.saturating_sub(at) > ABSENT_AFTER_MS);
        }
        // Only the lowest-indexed live track fills silence for absent tracks, once per block.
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

    fn compare_from(&mut self, now_ms: u64) {
        self.compared_since_ms = now_ms;
        self.blocks.fill(0);
    }

    /// A live track that sends less than a third of what another does holds every block back.
    fn drop_trickles(&mut self, now_ms: u64) {
        let elapsed_ms = now_ms.saturating_sub(self.compared_since_ms);
        if elapsed_ms < COMPARE_WINDOW_MS {
            return;
        }
        let most = self.blocks.iter().copied().max().unwrap_or(0);
        let is_steady = most * 1_000 >= RETURN_BLOCKS_PER_S * elapsed_ms;
        for (track, blocks) in self.blocks.iter().enumerate() {
            let is_trickle = is_steady && blocks * 3 < most;
            let lost = &mut self.trickles[track];
            *lost = if is_trickle {
                lost.saturating_add(1)
            } else {
                0
            };
            if *lost == TRICKLE_WINDOWS && !self.is_absent[track] {
                self.is_absent[track] = true;
                self.returning[track] = None;
            }
        }
        self.compare_from(now_ms);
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

    /// Every 20 ms until `end_ms`, each track in `delivers` arrives; returns the last `Attendance` per track in `delivers`.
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
    fn fills_a_live_track_that_turns_into_a_trickle() {
        let mut tracks = AbsentTracks::new(2);
        run(&mut tracks, 0, 2_000, &[0, 1]);
        for now_ms in (2_000..12_000).step_by(20) {
            let speaker = tracks.delivered(0, now_ms);
            let is_filled = speaker.fill == [1];
            assert!(is_filled || now_ms < 5_000, "at {now_ms}");
            assert!(!is_filled || now_ms > 3_500, "at {now_ms}");
            if now_ms % 300 == 0 {
                assert_eq!(tracks.delivered(1, now_ms).is_unconfirmed, is_filled);
            }
        }
    }

    #[test]
    fn keeps_every_track_of_a_sender_that_hangs() {
        for hang_ms in [300, 600, 960] {
            let mut tracks = AbsentTracks::new(2);
            run(&mut tracks, 0, 2_000, &[0, 1]);
            for hang in 0..20 {
                let from = 2_000 + hang * 1_500;
                let back = from + hang_ms;
                // The decoder of one track runs through its share before the other begins.
                for track in [0, 1] {
                    for _ in 0..hang_ms / 20 {
                        assert_eq!(tracks.delivered(track, back), Attendance::default());
                    }
                }
                let after = run(&mut tracks, back, from + 1_500, &[0, 1]);
                assert!(after.iter().all(|a| *a == Attendance::default()));
            }
        }
    }

    #[test]
    fn keeps_tracks_whose_codecs_have_blocks_of_other_lengths() {
        let mut tracks = AbsentTracks::new(2);
        for now_ms in (0..20_000).step_by(21) {
            assert!(tracks.delivered(0, now_ms).fill.is_empty());
            if now_ms % 42 == 0 {
                assert!(!tracks.delivered(1, now_ms).is_unconfirmed);
            }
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
