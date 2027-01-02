//! Delay line and fan-out of encoded units to the destinations.
//!
//! One thread schedules encoded pictures and audio frames in a heap.
//! The decode timestamp (DTS) is when a receiver should decode a unit.
//! The release time is when fan-out offers it to each destination.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

use bme_core::{
    DelayConfig, OutputBufferConfig, AAC_FRAME_SAMPLES, CANONICAL_AUDIO_SAMPLE_RATE_HZ,
    MAX_DELAY_MS,
};
use bme_service::{log_event, Level};
use gstreamer as gst;
use serde_json::json;

use crate::output::output_meter::{Arrival, OutputMeter};
use crate::program::clock::ProgramClock;
use crate::program::pipeline::{AccessUnit, StreamKey};
use crate::program::timeline::{Retimed, Retimer, NS_PER_MS, TIMELINE_ORIGIN_NS};

const AAC_FRAME_NS: i64 =
    AAC_FRAME_SAMPLES as i64 * 1_000_000_000 / CANONICAL_AUDIO_SAMPLE_RATE_HZ as i64;
/// Leading warmup delay added by the AAC encoder (one 1024-sample frame).
const AAC_PRIMING_NS: i64 = AAC_FRAME_NS;
const IDLE_WAIT: Duration = Duration::from_millis(500);
/// One AAC-LC frame of stereo silence, without a header, as every track is encoded.
const SILENT_AAC_FRAME: [u8; 6] = [0x21, 0x10, 0x04, 0x60, 0x8c, 0x1c];

/// Media and control messages share a bounded channel so changes take effect in receive order.
pub enum FanoutInput {
    Shutdown,
    Unit(AccessUnit),
    SetDelays(DelayConfig),
    SetOutputBuffer(OutputBufferConfig),
}

/// Receives retimed units in release order.
pub trait UnitConsumer: Send + Sync {
    /// The streams it takes, which never change. Only their units are delivered.
    fn streams(&self) -> Vec<StreamKey>;

    /// Called serially on the fan-out thread. Waiting here delays every destination.
    fn deliver(&self, unit: &AccessUnit);
}

/// The consumers of each stream, so that a unit only visits those that take it.
#[derive(Default)]
pub struct Audience(HashMap<StreamKey, Vec<Arc<dyn UnitConsumer>>>);

impl Audience {
    pub fn new(consumers: Vec<Arc<dyn UnitConsumer>>) -> Self {
        let mut audience = Self::default();
        for consumer in consumers {
            for stream in consumer.streams() {
                audience.0.entry(stream).or_default().push(consumer.clone());
            }
        }
        audience
    }

    /// In the order of the destinations.
    pub fn deliver(&self, unit: &AccessUnit) {
        for consumer in self.0.get(&unit.stream).into_iter().flatten() {
            consumer.deliver(unit);
        }
    }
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

/// Owns the per-stream retimers and release schedule for one program during run.
pub struct Fanout {
    /// Shared program clock used to decide which units are due.
    pub clock: ProgramClock,
    /// Extra hold per medium, even when fixed pacing is disabled.
    pub delays: DelayConfig,
    /// Optional pacing allowance on top of encoder readiness.
    pub buffer: OutputBufferConfig,
    /// Budget for a unit to reach fan-out after its decode time, in milliseconds.
    pub readiness_ms: u32,
    /// Arrival measurements shared with status readers.
    pub meter: Arc<OutputMeter>,
    /// Every inlet gets its streams in the order of their release.
    pub audience: Audience,
    /// Ask all video profiles for an independent picture when retiming breaks continuity.
    pub request_keyframe: Box<dyn Fn() + Send>,
    /// Lets the worker exit even while encoder callbacks retain channel senders.
    pub shutdown: Arc<AtomicBool>,
    /// Program milliseconds when fan-out last received this stream, or −1 before the first unit.
    pub progress: Arc<HashMap<StreamKey, AtomicI64>>,
}

impl Fanout {
    /// Wait on the shared channel until a message arrives or a release is due.
    /// Shutdown can end the loop with units still pending.
    pub fn run(mut self, input: Receiver<FanoutInput>) {
        let mut streams: HashMap<StreamKey, Stream> = HashMap::new();
        let mut pending: BinaryHeap<Reverse<Pending>> = BinaryHeap::new();
        // Break equal release times in arrival order, including after a delay reduction.
        let mut sequence = 0;
        while !self.shutdown.load(Ordering::Relaxed) {
            match input.recv_timeout(self.release_due(&mut pending)) {
                Ok(FanoutInput::Shutdown) => return,
                Ok(FanoutInput::Unit(unit)) => {
                    if let Some(last) = self.progress.get(&unit.stream) {
                        last.store(self.clock.now_ms() as i64, Ordering::Relaxed);
                    }
                    for (unit, release_ns) in self.schedule(&mut streams, unit) {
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

    /// With buffering, target the retimed decode time relative to the timeline origin.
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
                self.audience.deliver(&due.unit);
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

    /// The unit with its new timestamps and the time to release it, after the silence that leads
    /// up to it. Nothing when the unit must be dropped.
    fn schedule(
        &self,
        streams: &mut HashMap<StreamKey, Stream>,
        mut unit: AccessUnit,
    ) -> Vec<(AccessUnit, i64)> {
        let stream = streams
            .entry(unit.stream)
            .or_insert_with(|| self.open_stream(unit.stream));
        // Zero-delay retimed DTS (+TIMELINE_ORIGIN_NS - AAC_PRIMING_NS), matching `stream.retimer.last_dts()`.
        let undelayed_ns = unit.stamp.dts + TIMELINE_ORIGIN_NS - AAC_PRIMING_NS;
        let last_dts = stream.retimer.last_dts();
        let sent_until_ns = last_dts.unwrap_or(undelayed_ns - AAC_FRAME_NS);
        let released_until_ns = stream.last_release_ns;
        match stream.retimer.retime(unit.stamp, unit.is_keyframe) {
            Retimed::Emit(stamp) => {
                unit.stamp = stamp;
                let release_ns = self.release_at(&unit, stream);
                let mut units = match unit.stream {
                    StreamKey::Video(_) => Vec::new(),
                    StreamKey::Audio(_) => silence_before(&unit, sent_until_ns),
                }
                .into_iter()
                .map(|silent| {
                    let ahead_ns = unit.stamp.dts - silent.stamp.dts;
                    (silent, (release_ns - ahead_ns).max(released_until_ns))
                })
                .collect::<Vec<_>>();
                units.push((unit, release_ns));
                units
            }
            // A keyframe asked for now would be dropped as well.
            Retimed::TooEarly => Vec::new(),
            Retimed::NeedsKeyframe => {
                (self.request_keyframe)();
                Vec::new()
            }
        }
    }
}

/// Fills the hole that a longer delay leaves in the sound. The muxer waits for every track, so
/// without it the picture would stop until the delayed sound arrives.
fn silence_before(unit: &AccessUnit, sent_until_ns: i64) -> Vec<AccessUnit> {
    // Bound filler generation against corrupt timestamp jumps while covering max delay plus buffer.
    let longest_ns = 2 * i64::from(MAX_DELAY_MS) * NS_PER_MS;
    let hole_ns = (unit.stamp.dts - sent_until_ns).min(longest_ns);
    let steps = (hole_ns + AAC_FRAME_NS / 2) / AAC_FRAME_NS;
    if steps <= 1 {
        return Vec::new();
    }
    // Spread evenly: a delay is rarely a whole number of frames.
    let step_ns = hole_ns / steps;
    (1..steps)
        .rev()
        .map(|frames| AccessUnit {
            buffer: gst::Buffer::from_slice(SILENT_AAC_FRAME),
            stamp: unit.stamp.shifted(-frames * step_ns),
            ..unit.clone()
        })
        .collect()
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

    use super::*;
    use crate::program::pipeline::lock;
    use crate::program::timeline::Stamp;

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
        is_filler: bool,
    }

    struct Receiver {
        clock: ProgramClock,
        deliveries: Mutex<Vec<Delivery>>,
    }

    impl UnitConsumer for Receiver {
        fn streams(&self) -> Vec<StreamKey> {
            vec![StreamKey::Video(0), StreamKey::Audio(0)]
        }

        fn deliver(&self, unit: &AccessUnit) {
            let latency_ns = self.clock.now_ns() + TIMELINE_ORIGIN_NS - unit.stamp.dts;
            lock(&self.deliveries).push(Delivery {
                stream: unit.stream,
                dts: unit.stamp.dts,
                latency_ms: latency_ns / NS_PER_MS,
                is_filler: is_filler(unit),
            });
        }
    }

    /// The units of these tests are empty; only the silence that the fan-out adds has content.
    fn is_filler(unit: &AccessUnit) -> bool {
        unit.buffer.size() > 0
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
            enhanced: Default::default(),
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
            audience: Audience::new(vec![receiver.clone()]),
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
            let mut sent = deliver(OutputBufferConfig { enabled, ms: 50 }, 50, stall);
            sent.retain(|d| !d.is_filler);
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
            let units: Vec<_> = sent.iter().filter(|d| d.stream == stream).collect();
            assert!(units.windows(2).all(|w| w[0].dts < w[1].dts), "{stream:?}");
            // The hold is skipped once, when it ends.
            let encoded = units.iter().filter(|d| !d.is_filler).count();
            assert!((80..100).contains(&encoded), "{encoded}");
        }
    }

    fn sound(due_ns: i64) -> AccessUnit {
        unit(StreamKey::Audio(0), due_ns)
    }

    fn fanout(audio_ms: u32) -> Fanout {
        gst::init().expect("GStreamer");
        let buffer = OutputBufferConfig::default();
        Fanout {
            clock: ProgramClock::start(),
            delays: DelayConfig {
                video_ms: 0,
                audio_ms,
            },
            buffer,
            readiness_ms: READINESS_MS,
            meter: Arc::new(OutputMeter::new(buffer)),
            audience: Audience::default(),
            request_keyframe: Box::new(|| {}),
            progress: Arc::default(),
            shutdown: Arc::default(),
        }
    }

    #[test]
    fn fills_a_longer_sound_delay_with_silence_released_in_real_time() {
        for (before_ms, after_ms) in [(0, 3_000), (0, 10_000), (3_000, 0), (0, 0)] {
            let mut fanout = fanout(before_ms);
            let mut streams = HashMap::new();
            let mut sent = Vec::new();
            for n in 0..1_000 {
                if n == 100 {
                    fanout.delays.audio_ms = after_ms;
                    fanout.hold_longer_or_shorter(&mut streams);
                }
                let due_ns = n * AAC_FRAME_NS;
                sent.extend(fanout.schedule(&mut streams, sound(due_ns)));
            }
            let steps: Vec<_> = sent
                .windows(2)
                .map(|w| w[1].0.stamp.dts - w[0].0.stamp.dts)
                .collect();
            let limits = 1..=AAC_FRAME_NS + NS_PER_MS;
            assert!(
                steps.iter().all(|step| limits.contains(step)),
                "{before_ms}->{after_ms}"
            );
            assert!(sent.windows(2).all(|w| w[0].1 <= w[1].1));
            let silent = sent.iter().filter(|(unit, _)| is_filler(unit));
            let expected = i64::from(before_ms.max(after_ms)) * NS_PER_MS / AAC_FRAME_NS;
            let filled = silent.count() as i64;
            assert!((filled - expected).abs() <= 1, "{filled} {expected}");
        }
    }

    #[test]
    fn starts_the_sound_at_once_under_a_delay() {
        let units = fanout(3_000).schedule(&mut HashMap::new(), sound(0));
        let (first, release_ns) = &units[0];
        let lead_ns = units.last().expect("the sound itself").1 - release_ns;
        assert!(first.stamp.dts < TIMELINE_ORIGIN_NS + AAC_FRAME_NS);
        assert!((lead_ns - 3_000 * NS_PER_MS).abs() <= AAC_FRAME_NS);
    }
}
