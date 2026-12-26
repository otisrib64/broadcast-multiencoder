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

use bme_core::{
    DelayConfig, OutputBufferConfig, AAC_FRAME_SAMPLES, CANONICAL_AUDIO_SAMPLE_RATE_HZ,
};
use bme_service::{log_event, Level};
use serde_json::json;

use crate::clock::ProgramClock;
use crate::output_meter::{Arrival, OutputMeter};
use crate::program::{AccessUnit, StreamKey};
use crate::timeline::{Retimed, Retimer, TIMELINE_ORIGIN_NS};

const AAC_PRIMING_NS: i64 =
    AAC_FRAME_SAMPLES as i64 * 1_000_000_000 / CANONICAL_AUDIO_SAMPLE_RATE_HZ as i64;
const IDLE_WAIT: Duration = Duration::from_millis(500);

pub enum FanoutInput {
    Unit(AccessUnit),
    SetDelays(DelayConfig),
    SetOutputBuffer(OutputBufferConfig),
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
    pub buffer: OutputBufferConfig,
    /// Longest time from the timestamp of a frame until the program composes it.
    pub compose_ns: i64,
    pub meter: Arc<OutputMeter>,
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
                    if let Some((unit, held_ns)) = self.retime(&mut retimers, unit) {
                        sequence += 1;
                        let release_ns = self.release_at(&unit, held_ns);
                        pending.push(Reverse(Pending {
                            release_ns,
                            sequence,
                            unit,
                        }));
                    }
                }
                Ok(FanoutInput::SetDelays(delays)) => {
                    self.delays = delays;
                    self.hold_longer_or_shorter(&mut retimers);
                }
                Ok(FanoutInput::SetOutputBuffer(buffer)) => {
                    self.buffer = buffer;
                    self.meter.reconfigure(buffer);
                    self.hold_longer_or_shorter(&mut retimers);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn hold_longer_or_shorter(&self, retimers: &mut HashMap<StreamKey, Retimer>) {
        for (key, retimer) in retimers {
            retimer.set_delay_ms(self.held_ms(*key));
        }
    }

    fn held_ms(&self, key: StreamKey) -> u32 {
        delay_for(self.delays, key) + self.buffer.applied_ms()
    }

    /// With the buffer on, a unit leaves at a time that depends only on its timestamp.
    fn release_at(&self, unit: &AccessUnit, held_ns: i64) -> i64 {
        let now_ns = self.clock.now_ns();
        let on_time_ns = unit.stamp.dts - TIMELINE_ORIGIN_NS + self.compose_ns;
        let is_worth_logging = self.meter.record(&Arrival {
            now_ns,
            is_video: matches!(unit.stream, StreamKey::Video(_)),
            margin_ns: on_time_ns - now_ns,
        });
        if is_worth_logging {
            log_event(Level::Warn, "output_late", json!(self.meter.status()));
        }
        if self.buffer.enabled {
            on_time_ns
        } else {
            now_ns + held_ns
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
        let delay_ms = self.held_ms(unit.stream);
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

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;
    use std::sync::Mutex;
    use std::thread;

    use gstreamer as gst;

    use super::*;
    use crate::program::lock;
    use crate::timeline::{Stamp, NS_PER_MS};

    const FRAME_NS: i64 = 20 * NS_PER_MS;
    const STALL_MS: u64 = 150;

    struct Stopwatch {
        clock: ProgramClock,
        /// Time of delivery minus timestamp.
        latencies_ms: Mutex<Vec<i64>>,
    }

    impl UnitConsumer for Stopwatch {
        fn deliver(&self, unit: &AccessUnit) {
            let latency_ns = self.clock.now_ns() + TIMELINE_ORIGIN_NS - unit.stamp.dts;
            lock(&self.latencies_ms).push(latency_ns / NS_PER_MS);
        }
    }

    /// Sends one second of frames through an encoder that hangs once, and returns the
    /// difference between the slowest and the fastest delivery.
    fn unevenness_ms(buffer: OutputBufferConfig) -> i64 {
        gst::init().expect("GStreamer");
        let clock = ProgramClock::start();
        let watch = Arc::new(Stopwatch {
            clock: clock.clone(),
            latencies_ms: Mutex::default(),
        });
        let fanout = Fanout {
            clock: clock.clone(),
            delays: DelayConfig::default(),
            buffer,
            compose_ns: 0,
            meter: Arc::new(OutputMeter::new(buffer)),
            consumers: vec![watch.clone()],
            request_keyframe: Box::new(|| {}),
            last_video_ms: Arc::new(AtomicI64::new(-1)),
        };
        let (sender, receiver) = channel();
        let worker = thread::spawn(move || fanout.run(receiver));
        for n in 0..50 {
            let due_ns = n * FRAME_NS;
            let early_ns = u64::try_from(due_ns - clock.now_ns()).unwrap_or(0);
            thread::sleep(Duration::from_nanos(early_ns));
            if n == 25 {
                thread::sleep(Duration::from_millis(STALL_MS));
            }
            let unit = AccessUnit {
                stream: StreamKey::Video(0),
                caps: gst::Caps::new_empty(),
                buffer: gst::Buffer::new(),
                stamp: Stamp {
                    pts: due_ns,
                    dts: due_ns,
                },
                is_keyframe: true,
            };
            let _ = sender.send(FanoutInput::Unit(unit));
        }
        thread::sleep(Duration::from_millis(400));
        drop(sender);
        worker.join().expect("fan-out thread");
        let latencies = lock(&watch.latencies_ms);
        assert_eq!(latencies.len(), 50);
        let slowest = latencies.iter().max().expect("deliveries");
        slowest - latencies.iter().min().expect("deliveries")
    }

    #[test]
    fn hides_an_encoder_stall_only_with_the_buffer_on() {
        let with = |enabled| unevenness_ms(OutputBufferConfig { enabled, ms: 300 });
        assert!(with(false) >= 140);
        assert!(with(true) < 60);
    }
}
