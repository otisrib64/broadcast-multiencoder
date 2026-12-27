//! Delay line and fan-out of encoded units to the destinations.
//!
//! One thread owns all timestamps. Delays hold *encoded* units, so memory is
//! bounded by `MAX_DELAY_MS` x bitrate rather than by raw frames.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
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
use crate::timeline::{Retimed, Retimer, NS_PER_MS, TIMELINE_ORIGIN_NS};

const AAC_PRIMING_NS: i64 =
    AAC_FRAME_SAMPLES as i64 * 1_000_000_000 / CANONICAL_AUDIO_SAMPLE_RATE_HZ as i64;
const IDLE_WAIT: Duration = Duration::from_millis(500);

pub enum FanoutInput {
    Shutdown,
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

struct Stream {
    retimer: Retimer,
    last_release_ns: i64,
}

pub struct Fanout {
    pub clock: ProgramClock,
    pub delays: DelayConfig,
    pub buffer: OutputBufferConfig,
    /// Longest time from the DTS of a unit until an encoder that does not hang delivers it.
    pub readiness_ms: u32,
    pub meter: Arc<OutputMeter>,
    pub consumers: Vec<Arc<dyn UnitConsumer>>,
    pub request_keyframe: Box<dyn Fn() + Send>,
    pub shutdown: Arc<AtomicBool>,
    /// Last encoded unit per video profile and AAC track.
    pub progress: Arc<HashMap<StreamKey, AtomicI64>>,
}

impl Fanout {
    /// Stops on shutdown even while the program retains callbacks.
    pub fn run(mut self, input: Receiver<FanoutInput>) {
        let mut streams: HashMap<StreamKey, Stream> = HashMap::new();
        let mut pending: BinaryHeap<Reverse<Pending>> = BinaryHeap::new();
        let mut sequence = 0;
        while !self.shutdown.load(Ordering::Relaxed) {
            match input.recv_timeout(self.release_due(&mut pending)) {
                Ok(FanoutInput::Shutdown) => return,
                Ok(FanoutInput::Unit(unit)) => {
                    if let Some(last) = self.progress.get(&unit.stream) {
                        last.store(self.clock.now_ms() as i64, Ordering::Relaxed);
                    }
                    if let Some((unit, release_ns)) = self.schedule(&mut streams, unit) {
                        sequence += 1;
                        pending.push(Reverse(Pending {
                            release_ns,
                            sequence,
                            unit,
                        }));
                    }
                }
                Ok(FanoutInput::SetDelays(delays)) => {
                    self.delays = delays;
                    self.hold_longer_or_shorter(&mut streams);
                }
                Ok(FanoutInput::SetOutputBuffer(buffer)) => {
                    self.buffer = buffer;
                    self.hold_longer_or_shorter(&mut streams);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn hold_longer_or_shorter(&self, streams: &mut HashMap<StreamKey, Stream>) {
        self.meter.restart();
        for (key, stream) in streams {
            stream.retimer.set_delay_ms(self.held_ms(*key));
        }
    }

    /// Everything that is added to the timestamps.
    fn held_ms(&self, key: StreamKey) -> u32 {
        let buffer_ms = if self.buffer.enabled {
            self.readiness_ms + self.buffer.ms
        } else {
            0
        };
        delay_for(self.delays, key) + buffer_ms
    }

    /// With the buffer on, a unit leaves at a time that depends only on its timestamp.
    fn release_at(&self, unit: &AccessUnit, stream: &mut Stream) -> i64 {
        let now_ns = self.clock.now_ns();
        let on_time_ns = unit.stamp.dts - TIMELINE_ORIGIN_NS;
        let delay_ns = i64::from(delay_for(self.delays, unit.stream)) * NS_PER_MS;
        let is_worth_logging = self.meter.record(&Arrival {
            now_ns,
            stream: unit.stream,
            margin_ns: on_time_ns - delay_ns - now_ns,
            is_buffered: self.buffer.enabled,
        });
        if is_worth_logging {
            log_event(Level::Warn, "output_late", json!(self.meter.status()));
        }
        let release_ns = if self.buffer.enabled {
            on_time_ns
        } else {
            now_ns + delay_ns
        };
        // Units held under a longer setting are still waiting: nothing may overtake them.
        stream.last_release_ns = stream.last_release_ns.max(release_ns);
        stream.last_release_ns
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

    fn open_stream(&self, key: StreamKey) -> Stream {
        let held_ms = self.held_ms(key);
        Stream {
            retimer: match key {
                StreamKey::Video(_) => Retimer::video(held_ms),
                StreamKey::Audio(_) => Retimer::audio(AAC_PRIMING_NS, held_ms),
            },
            last_release_ns: i64::MIN,
        }
    }

    /// The unit with its new timestamps and the time to release it, unless it must be dropped.
    fn schedule(
        &self,
        streams: &mut HashMap<StreamKey, Stream>,
        mut unit: AccessUnit,
    ) -> Option<(AccessUnit, i64)> {
        let stream = streams
            .entry(unit.stream)
            .or_insert_with(|| self.open_stream(unit.stream));
        match stream.retimer.retime(unit.stamp, unit.is_keyframe) {
            Retimed::Emit(stamp) => {
                unit.stamp = stamp;
                let release_ns = self.release_at(&unit, stream);
                Some((unit, release_ns))
            }
            // A keyframe asked for now would be dropped as well.
            Retimed::TooEarly => None,
            Retimed::NeedsKeyframe => {
                (self.request_keyframe)();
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
    use std::sync::mpsc::{channel, Sender};
    use std::sync::Mutex;
    use std::thread;

    use gstreamer as gst;

    use super::*;
    use crate::program::lock;
    use crate::timeline::Stamp;

    const FRAME_NS: i64 = 20 * NS_PER_MS;
    const STALL_MS: u64 = 150;
    const READINESS_MS: u32 = 200;
    /// Live units come out ahead of their timestamp, because senders leave headroom.
    const HEADROOM_NS: i64 = 80 * NS_PER_MS;

    #[derive(Clone, Copy)]
    struct Delivery {
        stream: StreamKey,
        dts: i64,
        latency_ms: i64,
    }

    struct Receiver {
        clock: ProgramClock,
        deliveries: Mutex<Vec<Delivery>>,
    }

    impl UnitConsumer for Receiver {
        fn deliver(&self, unit: &AccessUnit) {
            let latency_ns = self.clock.now_ns() + TIMELINE_ORIGIN_NS - unit.stamp.dts;
            lock(&self.deliveries).push(Delivery {
                stream: unit.stream,
                dts: unit.stamp.dts,
                latency_ms: latency_ns / NS_PER_MS,
            });
        }
    }

    fn unit(stream: StreamKey, due_ns: i64) -> AccessUnit {
        AccessUnit {
            stream,
            caps: gst::Caps::new_empty(),
            buffer: gst::Buffer::new(),
            stamp: Stamp {
                pts: due_ns,
                dts: due_ns,
            },
            is_keyframe: true,
        }
    }

    /// Sends sound and picture for `frames` periods, calling `before` ahead of each.
    fn deliver(
        buffer: OutputBufferConfig,
        frames: i64,
        before: impl Fn(i64, &Sender<FanoutInput>),
    ) -> Vec<Delivery> {
        gst::init().expect("GStreamer");
        let clock = ProgramClock::start();
        let receiver = Arc::new(Receiver {
            clock: clock.clone(),
            deliveries: Mutex::default(),
        });
        let fanout = Fanout {
            clock: clock.clone(),
            delays: DelayConfig::default(),
            buffer,
            readiness_ms: READINESS_MS,
            meter: Arc::new(OutputMeter::new(buffer)),
            consumers: vec![receiver.clone()],
            request_keyframe: Box::new(|| {}),
            progress: Arc::default(),
            shutdown: Arc::default(),
        };
        let (sender, input) = channel();
        let worker = thread::spawn(move || fanout.run(input));
        for n in 0..frames {
            let due_ns = n * FRAME_NS;
            let early_ns = u64::try_from(due_ns - clock.now_ns()).unwrap_or(0);
            thread::sleep(Duration::from_nanos(early_ns));
            before(n, &sender);
            for stream in [StreamKey::Video(0), StreamKey::Audio(0)] {
                let _ = sender.send(FanoutInput::Unit(unit(stream, due_ns + HEADROOM_NS)));
            }
        }
        thread::sleep(Duration::from_millis(400));
        drop(sender);
        worker.join().expect("fan-out thread");
        let deliveries = lock(&receiver.deliveries).clone();
        deliveries
    }

    #[test]
    fn hides_an_encoder_stall_only_with_the_buffer_on() {
        let unevenness_ms = |enabled| {
            let stall = |n, _: &Sender<FanoutInput>| {
                if n == 25 {
                    thread::sleep(Duration::from_millis(STALL_MS));
                }
            };
            let sent = deliver(OutputBufferConfig { enabled, ms: 50 }, 50, stall);
            assert_eq!(sent.len(), 100);
            let latencies = sent.iter().map(|d| d.latency_ms);
            let slowest = latencies.clone().max().expect("deliveries");
            slowest - latencies.min().expect("deliveries")
        };
        assert!(unevenness_ms(false) >= 140);
        assert!(unevenness_ms(true) < 80);
    }

    #[test]
    fn keeps_each_stream_in_order_when_the_buffer_goes_on_and_off() {
        let toggle = |n, sender: &Sender<FanoutInput>| {
            if n == 20 || n == 60 {
                let buffer = OutputBufferConfig {
                    enabled: n == 20,
                    ms: 50,
                };
                let _ = sender.send(FanoutInput::SetOutputBuffer(buffer));
            }
        };
        let sent = deliver(OutputBufferConfig::default(), 100, toggle);
        for stream in [StreamKey::Video(0), StreamKey::Audio(0)] {
            let stamps: Vec<i64> = sent
                .iter()
                .filter(|d| d.stream == stream)
                .map(|d| d.dts)
                .collect();
            assert!(stamps.windows(2).all(|w| w[0] < w[1]), "{stream:?}");
            // The hold is skipped once, when it ends.
            assert!((80..100).contains(&stamps.len()), "{}", stamps.len());
        }
    }
}
