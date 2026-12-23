//! Delay line and fan-out of encoded units to the destinations.
//!
//! One thread owns all timestamps. Delays hold *encoded* units, so memory is
//! bounded by `MAX_DELAY_MS` x bitrate rather than by raw frames.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

use bme_core::{DelayConfig, AAC_FRAME_SAMPLES, CANONICAL_AUDIO_SAMPLE_RATE_HZ};

use crate::clock::ProgramClock;
use crate::program::{AccessUnit, StreamKey};
use crate::timeline::{Retimed, Retimer};

const AAC_PRIMING_NS: i64 =
    AAC_FRAME_SAMPLES as i64 * 1_000_000_000 / CANONICAL_AUDIO_SAMPLE_RATE_HZ as i64;
const IDLE_WAIT: Duration = Duration::from_millis(500);

pub enum FanoutInput {
    Unit(AccessUnit),
    SetDelays(DelayConfig),
}

/// Receives retimed units in release order.
pub trait UnitConsumer: Send + Sync {
    fn deliver(&self, unit: &AccessUnit);
}

struct Pending {
    release_ns: i64,
    sequence: u64,
    unit: AccessUnit,
}

impl Pending {
    fn key(&self) -> (i64, u64) {
        (self.release_ns, self.sequence)
    }
}

impl PartialEq for Pending {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}
impl Eq for Pending {}
impl PartialOrd for Pending {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Pending {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key().cmp(&other.key())
    }
}

pub struct Fanout {
    pub clock: ProgramClock,
    pub delays: DelayConfig,
    pub consumers: Vec<Arc<dyn UnitConsumer>>,
    pub request_keyframe: Box<dyn Fn() + Send>,
    /// Running time (ms) of the last encoded video unit; feeds the encoder watchdog.
    pub last_video_ms: Arc<AtomicI64>,
}

impl Fanout {
    /// Runs until every sender is gone.
    pub fn run(mut self, input: Receiver<FanoutInput>) {
        let mut retimers: HashMap<StreamKey, Retimer> = HashMap::new();
        let mut pending: BinaryHeap<Reverse<Pending>> = BinaryHeap::new();
        let mut sequence = 0;
        loop {
            match input.recv_timeout(self.release_due(&mut pending)) {
                Ok(FanoutInput::Unit(unit)) => {
                    if let StreamKey::Video(_) = unit.stream {
                        self.last_video_ms
                            .store(self.clock.now_ms() as i64, Ordering::Relaxed);
                    }
                    if let Some((unit, delay_ns)) = self.retime(&mut retimers, unit) {
                        sequence += 1;
                        let release_ns = self.clock.now_ns() + delay_ns;
                        pending.push(Reverse(Pending {
                            release_ns,
                            sequence,
                            unit,
                        }));
                    }
                }
                Ok(FanoutInput::SetDelays(delays)) => {
                    self.delays = delays;
                    for (key, retimer) in &mut retimers {
                        retimer.set_delay_ms(delay_for(delays, *key));
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// Delivers everything due and returns how long to wait for the next release.
    fn release_due(&self, pending: &mut BinaryHeap<Reverse<Pending>>) -> Duration {
        loop {
            let Some(Reverse(next)) = pending.peek() else {
                return IDLE_WAIT;
            };
            let wait_ns = next.release_ns - self.clock.now_ns();
            if wait_ns > 0 {
                return Duration::from_nanos(wait_ns as u64).min(IDLE_WAIT);
            }
            if let Some(Reverse(due)) = pending.pop() {
                self.consumers.iter().for_each(|c| c.deliver(&due.unit));
            }
        }
    }

    fn retime(
        &self,
        retimers: &mut HashMap<StreamKey, Retimer>,
        mut unit: AccessUnit,
    ) -> Option<(AccessUnit, i64)> {
        let delay_ms = delay_for(self.delays, unit.stream);
        let retimer = retimers
            .entry(unit.stream)
            .or_insert_with(|| match unit.stream {
                StreamKey::Video(_) => Retimer::video(delay_ms),
                StreamKey::Audio(_) => Retimer::audio(AAC_PRIMING_NS, delay_ms),
            });
        match retimer.retime(unit.stamp, unit.is_keyframe) {
            Retimed::Emit(stamp) => {
                unit.stamp = stamp;
                Some((unit, retimer.delay_ns()))
            }
            Retimed::Drop => {
                if retimer.is_awaiting_keyframe() {
                    (self.request_keyframe)();
                }
                None
            }
        }
    }
}

fn delay_for(delays: DelayConfig, key: StreamKey) -> u32 {
    match key {
        StreamKey::Video(_) => delays.video_ms,
        StreamKey::Audio(_) => delays.audio_ms,
    }
}
