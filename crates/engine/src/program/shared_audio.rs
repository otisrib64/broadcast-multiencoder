//! Encode equal stereo mixes once. Every track keeps an encoder of its own, but only one of the
//! tracks that sound the same feeds it: the leader. The others repeat its units.
//!
//! AAC frames overlap: a decoder needs two neighbours made from the same sound to cancel the
//! aliasing of both. A track that leaves its leader therefore starts its own encoder on the last
//! blocks that both had in common, throws those units away, and takes over at the first block
//! that differs. The cut falls between two units, with no gap in time and nothing to fade.

use std::collections::VecDeque;
use std::sync::Mutex;

use bme_core::{AAC_FRAME_SAMPLES, CANONICAL_AUDIO_SAMPLE_RATE_HZ};
use gstreamer as gst;

use crate::program::mixer::TrackMixer;
use crate::program::pipeline::{lock, AccessUnit, StreamKey, UnitHandler};

/// Blocks an encoder hears before its units go on air. Measured with the native FFmpeg encoder:
/// a cold start leaves an error some 20 dB above the coding noise, and 8 blocks leave 3 dB.
const WARM_UP_BLOCKS: u64 = 8;
/// A shorter pause is replayed in full. The encoder element only notices a jump in time beyond
/// its 40 ms tolerance, which is a little less than two blocks.
const HISTORY_BLOCKS: u64 = WARM_UP_BLOCKS + 2;
const FRAME_NS: i64 =
    AAC_FRAME_SAMPLES as i64 * 1_000_000_000 / CANONICAL_AUDIO_SAMPLE_RATE_HZ as i64;
/// Rounding of timestamps never comes near this.
const HALF_FRAME_NS: i64 = FRAME_NS / 2;
/// About half a second of one track, over all its parts, so that one change after another cannot
/// make it wait longer. An encoder that is this far behind will not finish its part.
const MAX_HELD_UNITS: usize = 24;

/// What changes at one block.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// `(track, new leader)`
    pub moves: Vec<(usize, usize)>,
    /// `(new leader, the leader whose history it continues)`
    pub starts: Vec<(usize, usize)>,
    /// `(former leader, its new leader)`
    pub stops: Vec<(usize, usize)>,
}

/// Decides which track leads which, block by block.
pub struct Leaders {
    bitrates: Vec<u32>,
    leader: Vec<usize>,
    /// Edits of each mixer already taken into account.
    edits: Vec<u64>,
    /// Last block in which the mix of a track was still moving.
    moved_at: Vec<u64>,
    block: u64,
}

impl Leaders {
    /// Equal tracks share from the first block on, before anything is on air.
    pub fn new(bitrates: Vec<u32>, mixers: &[TrackMixer]) -> Self {
        let mut leader: Vec<usize> = Vec::with_capacity(mixers.len());
        for (track, mixer) in mixers.iter().enumerate() {
            let equal = (0..track).find(|&other| {
                leader[other] == other
                    && bitrates[other] == bitrates[track]
                    && mixers[other].sounds_like(mixer)
            });
            leader.push(equal.unwrap_or(track));
        }
        Self {
            edits: mixers.iter().map(TrackMixer::edits).collect(),
            moved_at: vec![0; mixers.len()],
            block: 0,
            bitrates,
            leader,
        }
    }

    pub fn of(&self, track: usize) -> usize {
        self.leader[track]
    }

    /// Call once per block, before mixing it.
    pub fn next_block(&mut self, mixers: &[TrackMixer]) -> Changes {
        self.block += 1;
        let mut is_moving = false;
        for (track, mixer) in mixers.iter().enumerate() {
            if self.edits[track] != mixer.edits() || mixer.is_ramping() {
                self.edits[track] = mixer.edits();
                self.moved_at[track] = self.block;
                is_moving = true;
            }
        }
        // Tracks that became equal join again once their encoders have heard the same for long enough.
        let may_join = |at: &u64| self.block == at + WARM_UP_BLOCKS + 1;
        if !is_moving && !self.moved_at.iter().any(may_join) {
            return Changes::default();
        }
        self.regroup(mixers)
    }

    fn regroup(&mut self, mixers: &[TrackMixer]) -> Changes {
        let mut changes = Changes::default();
        let before = self.leader.clone();
        for track in 0..before.len() {
            let old = before[track];
            let is_equal = |other: usize| {
                self.bitrates[other] == self.bitrates[track]
                    && mixers[other].sounds_like(&mixers[track])
            };
            let is_warm = |other: usize| {
                let moved_at = self.moved_at[other].max(self.moved_at[track]);
                self.block > moved_at + WARM_UP_BLOCKS
            };
            let new = if old == track {
                (0..track)
                    .find(|&l| before[l] == l && self.leader[l] == l && is_equal(l) && is_warm(l))
                    .unwrap_or(track)
            } else if is_equal(old) {
                // Its leader may have found a leader in this same block.
                self.leader[old]
            } else {
                // Several that leave together with the same new mix need one encoder.
                let started = changes.starts.iter();
                let fellow = started.filter(|(_, from)| *from == old);
                fellow
                    .map(|&(l, _)| l)
                    .find(|&l| is_equal(l))
                    .unwrap_or(track)
            };
            if new == old {
                continue;
            }
            self.leader[track] = new;
            changes.moves.push((track, new));
            if new == track {
                changes.starts.push((track, old));
            } else if old == track {
                changes.stops.push((track, new));
            }
        }
        changes
    }
}

/// A mixed block that an encoder got, or would have got.
#[derive(Clone)]
pub struct Block {
    number: u64,
    pub at_ns: i64,
    pub buffer: gst::Buffer,
}

/// What one encoder heard last, so that another can continue from there.
#[derive(Default)]
pub struct History {
    blocks: VecDeque<Block>,
    last_fed: Option<u64>,
    #[cfg(test)]
    fed_total: usize,
}

impl History {
    #[cfg(test)]
    pub fn fed_total(&self) -> usize {
        self.fed_total
    }

    /// Remember a block that goes to this encoder.
    pub fn feed(&mut self, number: u64, at_ns: i64, buffer: &gst::Buffer) {
        if self.blocks.len() as u64 == HISTORY_BLOCKS {
            self.blocks.pop_front();
        }
        self.blocks.push_back(Block {
            number,
            at_ns,
            buffer: buffer.clone(),
        });
        self.last_fed = Some(number);
        #[cfg(test)]
        {
            self.fed_total += 1;
        }
    }

    /// Continue where `other` is, and return the blocks that this encoder must hear first.
    pub fn continue_from(&mut self, other: &History) -> Vec<Block> {
        let Some(next) = other.blocks.back().map(|block| block.number + 1) else {
            return Vec::new();
        };
        let first = match self.last_fed {
            Some(last) if next - last <= HISTORY_BLOCKS => last + 1,
            _ => next.saturating_sub(WARM_UP_BLOCKS),
        };
        self.blocks.clone_from(&other.blocks);
        self.last_fed = Some(next - 1);
        let wanted = other.blocks.iter().filter(|block| block.number >= first);
        let wanted: Vec<_> = wanted.cloned().collect();
        #[cfg(test)]
        {
            self.fed_total += wanted.len();
        }
        wanted
    }
}

/// The units of one track from `from_ns` on come from `encoder`.
struct Part {
    encoder: usize,
    from_ns: i64,
    /// Units that came before the part ahead of them was complete.
    held: Vec<AccessUnit>,
}

/// Passes encoded units on to every track that listens, in order through each change of encoder.
pub struct Repeater {
    /// The first part is on air. It ends where the second begins.
    tracks: Vec<Mutex<VecDeque<Part>>>,
    /// Per encoder, the tracks with a part of it. Locked before a track, never after.
    audiences: Vec<Mutex<Vec<usize>>>,
    on_unit: UnitHandler,
}

impl Repeater {
    pub fn new(leaders: &Leaders, on_unit: UnitHandler) -> Self {
        let track = |&encoder: &usize| {
            Mutex::new(VecDeque::from([Part {
                encoder,
                from_ns: i64::MIN,
                held: Vec::new(),
            }]))
        };
        let audience = |encoder| {
            let followers = (0..leaders.leader.len()).filter(|&t| leaders.of(t) == encoder);
            Mutex::new(followers.collect())
        };
        Self {
            tracks: leaders.leader.iter().map(track).collect(),
            audiences: (0..leaders.leader.len()).map(audience).collect(),
            on_unit,
        }
    }

    /// Call before the block at `from_ns` reaches any encoder: every encoder looks one block
    /// ahead, so none can have finished the unit before the cut.
    pub fn take_over(&self, track: usize, encoder: usize, from_ns: i64) {
        lock(&self.tracks[track]).push_back(Part {
            encoder,
            from_ns,
            held: Vec::new(),
        });
        let mut audience = lock(&self.audiences[encoder]);
        if !audience.contains(&track) {
            audience.push(track);
        }
    }

    /// Runs on the streaming thread of the encoder. Never waits for another encoder.
    pub fn encoded(&self, encoder: usize, unit: &AccessUnit) {
        let at_ns = unit.stamp.pts + HALF_FRAME_NS;
        lock(&self.audiences[encoder]).retain(|&track| {
            let mut parts = lock(&self.tracks[track]);
            self.offer(&mut parts, track, encoder, unit, at_ns);
            parts.iter().any(|part| part.encoder == encoder)
        });
    }

    fn offer(
        &self,
        parts: &mut VecDeque<Part>,
        track: usize,
        encoder: usize,
        unit: &AccessUnit,
        at_ns: i64,
    ) {
        let index = parts.iter().rposition(|part| part.from_ns <= at_ns);
        let Some(index) = index.filter(|&index| parts[index].encoder == encoder) else {
            return;
        };
        let unit = AccessUnit {
            stream: StreamKey::Audio(track),
            ..unit.clone()
        };
        if index > 0 {
            parts[index].held.push(unit);
            if parts.iter().map(|part| part.held.len()).sum::<usize>() > MAX_HELD_UNITS {
                // The encoder before this one is lost: a hole is better than silence for good.
                for _ in 0..index {
                    self.next_part(parts);
                }
            }
            return;
        }
        (self.on_unit)(unit);
        let mut last_ns = Some(at_ns);
        while let (Some(last), Some(next)) = (last_ns, parts.get(1)) {
            if last + FRAME_NS < next.from_ns {
                break;
            }
            last_ns = self.next_part(parts);
        }
    }

    /// Puts the second part on air and returns the time of its last unit so far.
    fn next_part(&self, parts: &mut VecDeque<Part>) -> Option<i64> {
        parts.pop_front();
        let held = std::mem::take(&mut parts.front_mut()?.held);
        let last_ns = held.last().map(|unit| unit.stamp.pts + HALF_FRAME_NS);
        held.into_iter().for_each(|unit| (self.on_unit)(unit));
        last_ns
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bme_core::{AudioGainMatrix, ChannelContribution, TrackMapping};

    use super::*;
    use crate::program::pipeline::empty_unit;
    use crate::program::timeline::Stamp;

    fn mixers(gains_db: &[f64]) -> Vec<TrackMixer> {
        let mixer = |&gain_db: &f64| {
            TrackMixer::new(&TrackMapping {
                left: vec![ChannelContribution {
                    channel: 1,
                    gain_db,
                }],
                right: Vec::new(),
            })
        };
        gains_db.iter().map(mixer).collect()
    }

    fn set_gain(mixer: &mut TrackMixer, gain_db: f64) {
        mixer.apply(&AudioGainMatrix {
            destination_id: String::new(),
            track: 0,
            input_channel: 1,
            output_channel: 1,
            gain_db,
            muted: false,
            ramp_ms: 0,
        });
    }

    fn leaders_of(leaders: &Leaders) -> Vec<usize> {
        (0..leaders.leader.len()).map(|t| leaders.of(t)).collect()
    }

    #[test]
    fn shares_only_equal_mixes_at_the_same_bitrate() {
        let mixers = mixers(&[0.0, -3.0, 0.0, -3.0, 0.0]);
        let leaders = Leaders::new(vec![192, 192, 192, 192, 128], &mixers);
        assert_eq!(leaders_of(&leaders), [0, 1, 0, 1, 4]);
    }

    #[test]
    fn regroups_after_changes_and_waits_before_joining() {
        let mut mixers = mixers(&[0.0; 4]);
        let mut leaders = Leaders::new(vec![192; 4], &mixers);
        assert_eq!(leaders.next_block(&mixers), Changes::default());
        // The leader walks away: the other three need one new encoder, not three.
        set_gain(&mut mixers[0], -6.0);
        let changes = leaders.next_block(&mixers);
        assert_eq!(leaders_of(&leaders), [0, 1, 1, 1]);
        assert_eq!(changes.starts, [(1, 0)]);
        assert_eq!(changes.moves, [(1, 1), (2, 1), (3, 1)]);
        set_gain(&mut mixers[0], 0.0);
        for _ in 0..=WARM_UP_BLOCKS {
            assert_eq!(leaders.next_block(&mixers), Changes::default());
        }
        let changes = leaders.next_block(&mixers);
        assert_eq!(leaders_of(&leaders), [0; 4]);
        assert_eq!(changes.stops, [(1, 0)]);
        assert!(changes.starts.is_empty());
    }

    #[test]
    fn replays_what_the_old_encoder_heard() {
        let (mut old, mut new) = (History::default(), History::default());
        let buffer = gst_buffer();
        let numbers = |blocks: Vec<Block>| blocks.iter().map(|b| b.number).collect::<Vec<_>>();
        (1..=20).for_each(|n| old.feed(n, n as i64, &buffer));
        assert_eq!(
            numbers(new.continue_from(&old)),
            (13..=20).collect::<Vec<_>>()
        );
        new.feed(21, 21, &buffer);
        // A pause too short for the encoder to notice is filled completely.
        (21..=30).for_each(|n| old.feed(n, n as i64, &buffer));
        assert_eq!(
            numbers(new.continue_from(&old)),
            (22..=30).collect::<Vec<_>>()
        );
        (31..=42).for_each(|n| old.feed(n, n as i64, &buffer));
        assert_eq!(
            numbers(new.continue_from(&old)),
            (35..=42).collect::<Vec<_>>()
        );
    }

    fn gst_buffer() -> gst::Buffer {
        gst::init().unwrap();
        gst::Buffer::new()
    }

    /// Track and block number of every unit sent.
    type Sent = Mutex<Vec<(StreamKey, i64)>>;

    /// A repeater for two tracks led by the first.
    fn repeater() -> (Repeater, Arc<Sent>) {
        gst::init().unwrap();
        let leaders = Leaders::new(vec![192; 2], &mixers(&[0.0; 2]));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let log = sent.clone();
        let on_unit = Arc::new(move |unit: AccessUnit| {
            lock(&log).push((unit.stream, unit.stamp.pts / FRAME_NS));
        });
        (Repeater::new(&leaders, on_unit), sent)
    }

    fn unit(block: i64) -> AccessUnit {
        let at_ns = block * FRAME_NS;
        AccessUnit {
            stamp: Stamp {
                pts: at_ns,
                dts: at_ns,
            },
            ..empty_unit()
        }
    }

    fn blocks_of(sent: &Sent, track: usize) -> Vec<i64> {
        let sent = lock(sent);
        let of_track = sent
            .iter()
            .filter(|(key, _)| *key == StreamKey::Audio(track));
        of_track.map(|(_, block)| *block).collect()
    }

    #[test]
    fn keeps_the_order_when_the_new_encoder_is_ahead_of_the_old_one() {
        let (repeater, sent) = repeater();
        repeater.encoded(0, &unit(0));
        repeater.take_over(1, 1, 3 * FRAME_NS);
        // Warm-up, then two units that have to wait for the rest of the old encoder.
        (1..5).for_each(|n| repeater.encoded(1, &unit(n)));
        assert_eq!(blocks_of(&sent, 1), [0]);
        (1..5).for_each(|n| repeater.encoded(0, &unit(n)));
        repeater.encoded(1, &unit(5));
        assert_eq!(blocks_of(&sent, 0), [0, 1, 2, 3, 4]);
        assert_eq!(blocks_of(&sent, 1), [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn does_not_wait_for_good_for_an_encoder_that_is_lost() {
        let (repeater, sent) = repeater();
        repeater.encoded(0, &unit(0));
        repeater.take_over(1, 1, 3 * FRAME_NS);
        let last = 3 + MAX_HELD_UNITS as i64;
        (3..=last).for_each(|n| repeater.encoded(1, &unit(n)));
        let expected: Vec<i64> = std::iter::once(0).chain(3..=last).collect();
        assert_eq!(blocks_of(&sent, 1), expected);
    }

    #[test]
    fn does_not_wait_longer_when_the_mix_changes_again_and_again() {
        let (repeater, sent) = repeater();
        repeater.encoded(0, &unit(0));
        // Encoder 0 is lost. Every ten blocks the track moves on to the other of two encoders.
        let last = 1 + MAX_HELD_UNITS as i64;
        for n in 1..=last {
            let encoder = 1 - ((n - 1) / 10 % 2) as usize;
            if (n - 1) % 10 == 0 {
                repeater.take_over(1, encoder, n * FRAME_NS);
            }
            assert_eq!(blocks_of(&sent, 1), [0]);
            repeater.encoded(encoder, &unit(n));
        }
        assert_eq!(blocks_of(&sent, 1), (0..=last).collect::<Vec<_>>());
    }
}
