//! Compose live input over the standby image (slate) and encode each used video
//! profile and stereo track, sitting between ingest and fan-out. An access unit
//! is one encoded picture or audio frame.
//!
//! It touches no network. The picture switch and `audiomixer` run with `force-live`,
//! keeping both mixers outputting on the pipeline clock during an input gap.

mod branches;
#[cfg(test)]
mod costs;

use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{bail, Context, Result};
use bme_core::{
    AudioGainMatrix, AudioMapping, ProgramConfig, VideoProfile, CANONICAL_AUDIO_SAMPLE_RATE_HZ,
};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;

use crate::input::servo::ServoBlock;
use crate::input::stamp_guard::MAX_LEAD_NS;
use crate::output::enhanced_flv::SharedForm;
use crate::program::absent_tracks::AbsentTracks;
use crate::program::av_sync::SyncMeter;
use crate::program::card::{is_useful, on_card, Card};
use crate::program::clock::{running_time_ns, ProgramClock};
use crate::program::contingency::{AirSwitch, Contingency, Medium, OnAir};
use crate::program::encoder;
use crate::program::mixer::TrackMixer;
use crate::program::shared_audio::{History, Leaders, Repeater};
use crate::program::timeline::{FrameLock, Stamp};

/// Decoded video waiting for presentation, including a second of encoder buffering.
const MAX_RAW_VIDEO_QUEUE: gst::ClockTime = gst::ClockTime::from_mseconds(1500);
const MAX_RAW_AUDIO_QUEUE: gst::ClockTime = gst::ClockTime::from_seconds(5);

use branches::{
    black_picture, build_audio_bus, build_track_encoder, build_video_encoder, build_video_input,
    canvas_caps, follow_switch, forward_units, live_source, load_slate,
};

/// Identifies one encoded elementary stream of the program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamKey {
    /// Zero-based index among used video profiles.
    Video(usize),
    /// Zero-based index across all destination tracks.
    Audio(usize),
}

/// Encoded access unit, timestamped in program running time.
#[derive(Clone)]
pub struct AccessUnit {
    pub stream: StreamKey,
    /// Negotiated media format needed when a destination joins midstream.
    pub caps: gst::Caps,
    pub buffer: gst::Buffer,
    /// Presentation and decoding times in program nanoseconds before output delay.
    pub stamp: Stamp,
    /// True when the encoded buffer has no dependency flag.
    pub is_keyframe: bool,
    /// The same picture as Enhanced RTMP carries it, made once for all destinations.
    pub enhanced: SharedForm,
}

#[cfg(test)]
impl AccessUnit {
    /// The same unit before any destination has converted it.
    pub fn as_if_new(&self) -> Self {
        Self {
            enhanced: SharedForm::default(),
            ..self.clone()
        }
    }
}

#[cfg(test)]
pub fn empty_unit() -> AccessUnit {
    AccessUnit {
        stream: StreamKey::Video(0),
        caps: gst::Caps::new_empty(),
        buffer: gst::Buffer::new(),
        stamp: Stamp { pts: 0, dts: 0 },
        is_keyframe: false,
        enhanced: SharedForm::default(),
    }
}

/// Called inline on encoder streaming threads. Waiting here holds up encoding.
pub type UnitHandler = Arc<dyn Fn(AccessUnit) + Send + Sync>;

/// One stereo AAC encode, addressed by destination and track index.
pub struct TrackSpec {
    pub destination_id: String,
    /// Zero-based position within this destination.
    pub track_index: usize,
    pub bitrate_kbps: u32,
}

struct TrackChain {
    destination_id: String,
    track_index: usize,
    source: gst_app::AppSrc,
}

/// One mixer per track, in the order of the chains. A single lock, so that a new mapping
/// reaches every track at the same sample.
type Mixers = Arc<Mutex<Vec<TrackMixer>>>;

/// Continuous composition and encoding shared by all input sessions and destinations.
pub struct ProgramPipeline {
    pipeline: gst::Pipeline,
    /// Raw input queues and timing state shared with ingest.
    pub feed: Arc<ProgramFeed>,
    air_switch: Arc<Mutex<AirSwitch>>,
    video_sinks: Vec<gst_app::AppSink>,
    tracks: Arc<Vec<TrackChain>>,
    mixers: Mixers,
    clipped_samples: Arc<AtomicU64>,
    peaks: Arc<Mutex<Vec<f32>>>,
    /// Per video profile.
    keyframe_paces: Vec<KeyframePace>,
    clock: ProgramClock,
}

impl ProgramPipeline {
    /// Build the graph before playback. Loading a slate can wait up to five seconds
    /// for a decoded frame. `profiles` must be non-empty, and `mapping.tracks()` must
    /// match `tracks` in count and order. Setup errors abort startup.
    pub fn build(
        cfg: &ProgramConfig,
        profiles: &[&VideoProfile],
        tracks: Vec<TrackSpec>,
        mapping: &AudioMapping,
        clock: ProgramClock,
        on_unit: UnitHandler,
    ) -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("program");
        clock.attach(&pipeline);
        // The SRT window is not part of it, because srtsrc stamps packets as they leave that
        // window (measured: arrival minus timestamp is the same at 120 and 600 ms).
        let latency_ns = i64::from(cfg.input.reserve_ms) * 1_000_000;

        let first = profiles.first().context("no video profile in use")?;
        let canvas = canvas_caps(cfg, encoder::preferred_raw_format(first.encoder));
        let card = is_useful(cfg, profiles)
            .then(Card::open)
            .flatten()
            .filter(|card| card.serves(cfg, profiles));
        let slate = match &cfg.contingency.slate {
            Some(path) => load_slate(path, &canvas)?,
            None => black_picture(&canvas)?,
        };
        let (canvas, slate) = match &card {
            Some(card) => (on_card(&canvas), card.upload(slate, &canvas)?),
            None => (canvas, slate),
        };
        if let Some(card) = &card {
            card.attach(&pipeline);
        }
        let live_video = live_source(&canvas, latency_ns, MAX_RAW_VIDEO_QUEUE);
        let (live_video_pad, tee) = build_video_input(&pipeline, &canvas, &live_video, slate)?;
        let video_sinks = profiles
            .iter()
            .enumerate()
            .map(|(index, profile)| {
                let queue_name = format!("encode{index}");
                let sink =
                    build_video_encoder(&pipeline, &tee, cfg, profile, card.as_ref(), &queue_name)?;
                forward_units(&sink, StreamKey::Video(index), on_unit.clone());
                Ok(sink)
            })
            .collect::<Result<Vec<_>>>()?;

        let mixers: Vec<_> = mapping.tracks().map(TrackMixer::new).collect();
        let leaders = Leaders::new(tracks.iter().map(|t| t.bitrate_kbps).collect(), &mixers);
        let repeater = Arc::new(Repeater::new(&leaders, on_unit));
        let track_chains = tracks
            .into_iter()
            .enumerate()
            .map(|(index, spec)| {
                let repeater = repeater.clone();
                let repeat = Arc::new(move |unit| repeater.encoded(index, &unit));
                build_track_encoder(&pipeline, index, spec, repeat)
            })
            .collect::<Result<Vec<_>>>()?;
        let tracks = Arc::new(track_chains);
        let mixers: Mixers = Arc::new(Mutex::new(mixers));
        let clipped_samples = Arc::new(AtomicU64::new(0));
        let channels = cfg.declared_channel_count();
        let map = cfg.input.audio_map.iter();
        // A track that nobody uses gets no place in the mixer, which would wait for its blocks.
        let input_tracks: BTreeSet<usize> = map.map(|e| usize::from(e.track)).collect();
        let (live_audio, live_audio_pads, bus_sink) =
            build_audio_bus(&pipeline, channels, input_tracks.len(), latency_ns)?;
        let air_switch = Arc::new(Mutex::new(AirSwitch::new(OnAir::Slate)));
        follow_switch(&[live_video_pad], Medium::Video, &air_switch, false);
        follow_switch(
            &live_audio_pads,
            Medium::Audio,
            &air_switch,
            cfg.contingency.audio == bme_core::config::ContingencyAudio::Silence,
        );
        let peaks = Arc::new(Mutex::new(vec![0.0; usize::from(channels)]));
        mix_bus_into_tracks(
            &bus_sink,
            channels,
            TrackFeed::new(tracks.clone(), leaders, repeater),
            mixers.clone(),
            clipped_samples.clone(),
            peaks.clone(),
        );

        let feed = Arc::new(ProgramFeed {
            clock: clock.clone(),
            card,
            video: live_video,
            absent_tracks: Mutex::new(AbsentTracks::new(input_tracks.len())),
            audio: input_tracks.into_iter().zip(live_audio).collect(),
            latency_ns,
            late_frames: AtomicU64::new(0),
            late_audio_blocks: AtomicU64::new(0),
            video_input: Mutex::new(VideoInput::new(cfg)),
            sync: SyncMeter::default(),
        });
        Ok(Self {
            pipeline,
            feed,
            air_switch,
            video_sinks,
            tracks,
            mixers,
            clipped_samples,
            peaks,
            keyframe_paces: profiles.iter().map(|_| KeyframePace::new()).collect(),
            clock,
        })
    }

    /// Request playback. Later streaming errors reach the supervisor through the message bus.
    pub fn play(&self) -> Result<()> {
        self.pipeline
            .set_state(gst::State::Playing)
            .context("program pipeline rejected PLAYING")?;
        Ok(())
    }

    /// Request teardown during shutdown. This can block on streaming threads.
    pub fn stop(&self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }

    /// Waits up to `timeout` for a fatal pipeline message.
    pub fn poll_error(&self, timeout: gst::ClockTime) -> Option<String> {
        let kinds = [gst::MessageType::Error, gst::MessageType::Eos];
        let message = self.pipeline.bus()?.timed_pop_filtered(timeout, &kinds)?;
        Some(match message.view() {
            gst::MessageView::Error(err) => describe_error(err),
            _ => "unexpected end of stream".to_string(),
        })
    }

    /// Schedule a cut at a common program time for both mixers.
    pub fn set_on_air(&self, on_air: OnAir) {
        lock(&self.air_switch).request(on_air);
    }

    /// Request an independently decodable picture from one profile, or all for None.
    /// Limit bursts of large pictures when several destinations reconnect together.
    pub fn request_keyframe(&self, profile: Option<usize>) {
        let now = self.clock.now_ms();
        let encoders = self.video_sinks.iter().zip(&self.keyframe_paces);
        for (index, (sink, pace)) in encoders.enumerate() {
            if profile.is_none_or(|wanted| wanted == index) && pace.ask(now) {
                force_keyframe(sink);
            }
        }
    }

    /// Answers the requests that came too soon after another.
    pub fn send_owed_keyframes(&self) {
        let now = self.clock.now_ms();
        for (sink, pace) in self.video_sinks.iter().zip(&self.keyframe_paces) {
            if pace.is_due(now) {
                force_keyframe(sink);
            }
        }
    }

    /// Changes one gain of a track that exists.
    pub fn apply_gain(&self, update: &AudioGainMatrix) {
        let found = self.tracks.iter().position(|t| {
            t.destination_id == update.destination_id && t.track_index == update.track
        });
        if let Some(index) = found {
            lock(&self.mixers)[index].apply(update);
        }
    }

    /// Leaves the destinations that `is_changed` rejects alone, with any fade they are in.
    /// `mapping` must already be validated and match the running track order.
    pub fn apply_mapping(
        &self,
        mapping: &AudioMapping,
        ramp_ms: u32,
        is_changed: impl Fn(&str) -> bool,
    ) {
        let mut mixers = lock(&self.mixers);
        let tracks = self.tracks.iter().zip(mixers.iter_mut());
        for ((chain, mixer), track) in tracks.zip(mapping.tracks()) {
            if is_changed(&chain.destination_id) {
                mixer.remap(track, ramp_ms);
            }
        }
    }

    /// Last mixed bus block’s peak per channel in decibels relative to full scale,
    /// with a floor of −120 dB for silence. Measured before destination gains.
    pub fn audio_peak_dbfs(&self) -> Vec<f32> {
        let peaks = lock(&self.peaks).clone();
        peaks
            .into_iter()
            .map(|peak| 20.0 * peak.max(1e-6).log10())
            .collect()
    }

    /// Sum of buffer drops reported by the stereo encoder input queues.
    pub fn dropped_audio(&self) -> u64 {
        self.tracks
            .iter()
            .map(|t| t.source.property::<u64>("dropped"))
            .sum()
    }

    /// Cumulative count of out-of-range and NaN samples across stereo mixes.
    pub fn clipped_samples(&self) -> u64 {
        self.clipped_samples.load(Ordering::Relaxed)
    }
}

struct VideoInput {
    slots: FrameLock,
    contingency: Contingency,
    last_frame_ms: Option<u64>,
    freeze_frame: Option<usize>,
    /// Decoded frames, the oldest of them being the one to freeze on.
    history: VecDeque<gst::Buffer>,
}

impl VideoInput {
    fn new(cfg: &ProgramConfig) -> Self {
        Self {
            slots: FrameLock::new(cfg.program_frame_rate()),
            contingency: Contingency::new(&cfg.contingency),
            last_frame_ms: None,
            freeze_frame: cfg.contingency.freeze.map(|freeze| freeze.frame),
            history: VecDeque::new(),
        }
    }

    fn remember(&mut self, frame: &gst::BufferRef) {
        let Some(needed) = self.freeze_frame else {
            return;
        };
        if self.history.len() == needed {
            self.history.pop_front();
        }
        self.history.push_back(frame.copy());
    }

    fn selected(&self) -> Option<gst::Buffer> {
        self.history.front().map(|frame| frame.copy())
    }
}

/// Input side of the program, shared with every ingest session.
pub struct ProgramFeed {
    clock: ProgramClock,
    /// Set when the canvas stays in the memory of the graphics card.
    pub card: Option<Card>,
    video: gst_app::AppSrc,
    /// One per input track that the audio map uses, with its number.
    audio: Vec<(usize, gst_app::AppSrc)>,
    latency_ns: i64,
    late_frames: AtomicU64,
    late_audio_blocks: AtomicU64,
    video_input: Mutex<VideoInput>,
    /// Timing corrections reported by ingest for status and alarms.
    pub sync: SyncMeter,
    absent_tracks: Mutex<AbsentTracks>,
}

impl ProgramFeed {
    /// Required raw picture format, or None if the video source has no format set.
    pub fn video_caps(&self) -> Option<gst::Caps> {
        self.video.caps()
    }

    fn is_late(&self, running_time_ns: i64) -> bool {
        running_time_ns + self.latency_ns < self.clock.now_ns()
    }

    /// Claim a frame slot on the decoder thread. True counts as an arrival even if a
    /// freeze holds the picture back. A far-future frame would advance the grid and
    /// cause subsequent normal frames to be dropped.
    pub fn push_video(&self, frame: &gst::BufferRef, running_time_ns: i64) -> bool {
        if running_time_ns - self.clock.now_ns() > MAX_LEAD_NS {
            self.late_frames.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        if self.is_late(running_time_ns) {
            self.late_frames.fetch_add(1, Ordering::Relaxed);
        }
        // A taken slot means the sender runs faster than the program: one frame slips.
        let mut input = lock(&self.video_input);
        let Some(locked) = input.slots.lock(running_time_ns) else {
            self.sync.video_skipped();
            return false;
        };
        self.sync
            .video_shifted(locked.shift_ns, locked.follows_repeat);
        let now = self.clock.now_ms();
        input.last_frame_ms = Some(now);
        input.remember(frame);
        if input.contingency.accept_frame(now) {
            push_stamped(&self.video, frame.copy(), locked.at_ns);
        }
        true
    }

    /// Invalidate recovery evidence after capture loses signal or changes to a wrong format.
    pub fn reset_recovery(&self) {
        lock(&self.video_input).contingency.reset_recovery();
    }

    /// Read the operator override independently of the picture currently visible.
    pub fn contingency_mode(&self) -> bme_core::ContingencyMode {
        lock(&self.video_input).contingency.mode()
    }

    /// Update the override used by the next contingency decision.
    pub fn set_contingency_mode(&self, mode: bme_core::ContingencyMode) {
        lock(&self.video_input).contingency.set_mode(mode);
    }

    /// Run on the supervisor tick. Queue the selected picture once on entry to freeze.
    pub fn update_contingency(&self, previous: OnAir) -> OnAir {
        let mut input = lock(&self.video_input);
        let last = input.last_frame_ms;
        let next = input.contingency.tick(self.clock.now_ms(), last);
        if next == OnAir::Freeze && previous != next {
            if let Some(frame) = input.selected() {
                push_stamped(&self.video, frame, self.clock.now_ns());
            }
        }
        next
    }

    /// Push a resampled block on a decoder thread for zero-based input `track` (as in
    /// `audio_map`). Returns whether the track counts as present: a few leftovers of a
    /// lost one do not.
    pub fn push_audio(&self, track: usize, bus_block: ServoBlock) -> bool {
        let Some(slot) = self.audio.iter().position(|(used, _)| *used == track) else {
            return false;
        };
        if bus_block.at_ns - self.clock.now_ns() > MAX_LEAD_NS {
            self.late_audio_blocks.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let attendance = lock(&self.absent_tracks).delivered(slot, self.clock.now_ms());
        for (_, silent) in attendance.fill.iter().filter_map(|&n| self.audio.get(n)) {
            push_silence(silent, &bus_block);
        }
        if attendance.is_unconfirmed {
            return false;
        }
        self.sync.audio_shifted(bus_block.shift_ns);
        if self.is_late(bus_block.at_ns) {
            self.late_audio_blocks.fetch_add(1, Ordering::Relaxed);
        }
        let mut buffer = f32_buffer(&bus_block.samples);
        if let Some(writable) = buffer
            .get_mut()
            .filter(|_| bus_block.is_restart || attendance.has_returned)
        {
            // Otherwise the mixer waits a second before it accepts the new position.
            writable.set_flags(gst::BufferFlags::RESYNC);
        }
        push_stamped(&self.audio[slot].1, buffer, bus_block.at_ns);
        true
    }

    /// Count both late arrivals and blocks rejected for excessive lead.
    pub fn late_audio_blocks(&self) -> u64 {
        self.late_audio_blocks.load(Ordering::Relaxed)
    }

    /// Sum of late or far future arrivals and raw queue drops. Late frames can still play.
    pub fn dropped_frames(&self) -> u64 {
        self.late_frames.load(Ordering::Relaxed) + self.video.property::<u64>("dropped")
    }
}

const MIN_KEYFRAME_REQUEST_INTERVAL_MS: u64 = 500;

const NEVER_REQUESTED: u64 = u64::MAX;

/// Limits how often one encoder is asked for a keyframe. Destinations ask from their own threads.
struct KeyframePace {
    last_ms: AtomicU64,
    /// A deferred request needs an answer. The next group of pictures (GOP)
    /// may be up to 25 s away (`MAX_GOP_FRAMES = 600` frames at 24 fps).
    is_owed: AtomicBool,
}

impl KeyframePace {
    fn new() -> Self {
        Self {
            last_ms: AtomicU64::new(NEVER_REQUESTED),
            is_owed: AtomicBool::new(false),
        }
    }

    /// Whether the encoder may be asked now. Otherwise [`Self::is_due`] turns true later.
    fn ask(&self, now_ms: u64) -> bool {
        self.is_owed.store(true, Ordering::SeqCst);
        self.is_due(now_ms)
    }

    fn is_due(&self, now_ms: u64) -> bool {
        if !self.is_owed.load(Ordering::SeqCst) {
            return false;
        }
        let claim = |last| {
            let is_allowed = last == NEVER_REQUESTED
                || now_ms.saturating_sub(last) >= MIN_KEYFRAME_REQUEST_INTERVAL_MS;
            is_allowed.then_some(now_ms)
        };
        let is_claimed = self
            .last_ms
            .try_update(Ordering::SeqCst, Ordering::SeqCst, claim)
            .is_ok();
        if is_claimed {
            self.is_owed.store(false, Ordering::SeqCst);
        }
        is_claimed
    }
}

fn force_keyframe(sink: &gst_app::AppSink) {
    let event = gst_video::UpstreamForceKeyUnitEvent::builder()
        .all_headers(true)
        .build();
    sink.send_event(event);
}

fn measure_peaks(samples: &[f32], peaks: &mut [f32]) {
    peaks.fill(0.0);
    for frame in samples.chunks_exact(peaks.len()) {
        for (peak, sample) in peaks.iter_mut().zip(frame) {
            // JSON has no infinity, and `bme-control` would take the engine for dead.
            *peak = peak.max(sample.abs().min(f32::MAX));
        }
    }
}

/// Mixes each block once per distinct mix and hands it to the encoder of its leader.
struct TrackFeed {
    tracks: Arc<Vec<TrackChain>>,
    leaders: Leaders,
    repeater: Arc<Repeater>,
    history: Vec<History>,
    stereo: Vec<f32>,
    block: u64,
}

impl TrackFeed {
    fn new(tracks: Arc<Vec<TrackChain>>, leaders: Leaders, repeater: Arc<Repeater>) -> Self {
        Self {
            history: tracks.iter().map(|_| History::default()).collect(),
            tracks,
            leaders,
            repeater,
            stereo: Vec::new(),
            block: 0,
        }
    }

    /// Returns the count of clipped samples over all tracks, shared or not.
    fn push(
        &mut self,
        mixers: &Mutex<Vec<TrackMixer>>,
        bus: &[f32],
        channels: usize,
        at_ns: i64,
    ) -> u64 {
        self.block += 1;
        let mut clipped_total = 0;
        // Mixed under one lock, so that a new mapping reaches every track at the same sample.
        let mut blocks: Vec<Option<gst::Buffer>> = vec![None; self.tracks.len()];
        let changes = {
            let mut mixers = lock(mixers);
            let changes = self.leaders.next_block(&mixers);
            let mut clipped = vec![0; mixers.len()];
            for track in 0..mixers.len() {
                let leader = self.leaders.of(track);
                if leader == track {
                    clipped[track] = mixers[track].mix_into(bus, channels, &mut self.stereo);
                    blocks[track] = Some(f32_buffer(&self.stereo));
                } else if mixers[track].is_ramping() {
                    let (before, after) = mixers.split_at_mut(track);
                    after[0].keep_up_with(&before[leader]);
                }
                clipped_total += clipped[leader];
            }
            changes
        };
        for &(track, leader) in &changes.moves {
            self.repeater.take_over(track, leader, at_ns);
        }
        for &(track, from) in &changes.starts {
            let (before, after) = self.history.split_at_mut(track);
            for block in after[0].continue_from(&before[from]) {
                push_stamped(&self.tracks[track].source, block.buffer.copy(), block.at_ns);
            }
        }
        // An encoder finishes a unit when the next block comes, so the last one needs this block too.
        for &(track, leader) in &changes.stops {
            blocks[track] = blocks[leader].clone();
        }
        for ((chain, history), block) in self.tracks.iter().zip(&mut self.history).zip(blocks) {
            if let Some(buffer) = block {
                history.feed(self.block, at_ns, &buffer);
                push_stamped(&chain.source, buffer.copy(), at_ns);
            }
        }
        clipped_total
    }
}

fn mix_bus_into_tracks(
    bus: &gst_app::AppSink,
    channels: u16,
    mut feed: TrackFeed,
    mixers: Mixers,
    clipped_total: Arc<AtomicU64>,
    peaks: Arc<Mutex<Vec<f32>>>,
) {
    let channels = usize::from(channels);
    let callbacks = gst_app::AppSinkCallbacks::builder()
        .new_sample(move |sink| {
            let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
            let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
            let samples = read_f32(buffer).ok_or(gst::FlowError::Error)?;
            let pts = buffer.pts().ok_or(gst::FlowError::Error)?;
            let running_time = running_time_ns(&sample, pts).ok_or(gst::FlowError::Error)?;
            measure_peaks(&samples, &mut lock(&peaks));
            let clipped = feed.push(&mixers, &samples, channels, running_time);
            clipped_total.fetch_add(clipped, Ordering::Relaxed);
            Ok(gst::FlowSuccess::Ok)
        })
        .build();
    bus.set_callbacks(callbacks);
}

/// Check the baseline plugin list, configured capture and all profile factories.
/// Decoder selection also depends on the actual stream format at run time.
pub fn check_elements(cfg: &ProgramConfig) -> Result<()> {
    let base = [
        "srtsrc",
        "tsdemux",
        "aacparse",
        "avdec_aac",
        "videobalance",
        "audiomixer",
        "avenc_aac",
        "h264parse",
        "mpegtsmux",
        "srtsink",
        "flvmux",
        "rtmp2sink",
    ];
    let mut required = base.to_vec();
    if cfg.input.input_type == bme_core::config::InputType::Decklink {
        required.extend(["decklinkvideosrc", "decklinkaudiosrc"]);
    }
    let missing: Vec<&str> = required
        .into_iter()
        .filter(|name| gst::ElementFactory::find(name).is_none())
        .collect();
    if !missing.is_empty() {
        bail!("missing GStreamer elements: {}", missing.join(", "));
    }
    for profile in cfg.video_profiles.values() {
        encoder::find_factory(profile.encoder, profile.codec)?;
    }
    Ok(())
}

fn push_stamped(source: &gst_app::AppSrc, mut buffer: gst::Buffer, running_time_ns: i64) {
    let Ok(pts) = u64::try_from(running_time_ns) else {
        return;
    };
    if let Some(writable) = buffer.get_mut() {
        writable.set_pts(gst::ClockTime::from_nseconds(pts));
        writable.set_dts(gst::ClockTime::NONE);
        writable.set_duration(gst::ClockTime::NONE);
        writable.unset_flags(gst::BufferFlags::DISCONT);
    }
    // Only fails while flushing/shutting down; pipeline errors arrive on the bus.
    let _ = source.push_buffer(buffer);
}

/// Tells the mixer not to wait for this source during `block`.
fn push_silence(source: &gst_app::AppSrc, block: &ServoBlock) {
    let caps = source.caps();
    let channels = caps
        .as_ref()
        .and_then(|caps| caps.structure(0)?.get::<i32>("channels").ok());
    let Some(frames) = channels
        .and_then(|n| usize::try_from(n).ok())
        .and_then(|n| block.samples.len().checked_div(n))
    else {
        return;
    };
    let Ok(at_ns) = u64::try_from(block.at_ns) else {
        return;
    };
    let duration_ns = frames as u64 * 1_000_000_000 / u64::from(CANONICAL_AUDIO_SAMPLE_RATE_HZ);
    let mut gap = gst::Buffer::from_mut_slice(vec![0u8; block.samples.len() * 4]);
    let writable = gap.make_mut();
    writable.set_pts(gst::ClockTime::from_nseconds(at_ns));
    writable.set_duration(gst::ClockTime::from_nseconds(duration_ns));
    // Without RESYNC the mixer waits a second before it accepts a position that jumped.
    writable.set_flags(gst::BufferFlags::GAP | gst::BufferFlags::RESYNC);
    let _ = source.push_buffer(gap);
}

fn f32_buffer(samples: &[f32]) -> gst::Buffer {
    let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    gst::Buffer::from_mut_slice(bytes)
}

/// Copy little-endian audio samples. None means unreadable storage or a partial sample.
pub fn read_f32(buffer: &gst::BufferRef) -> Option<Vec<f32>> {
    let map = buffer.map_readable().ok()?;
    let (samples, remainder) = map.as_slice().as_chunks::<4>();
    if !remainder.is_empty() {
        return None;
    }
    Some(samples.iter().map(|b| f32::from_le_bytes(*b)).collect())
}

/// Locks ignoring poisoning: release builds abort on panic, so state is never torn
/// in release; debug/test builds can unwind and poison.
pub fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Include the element name and any debug details. Endpoint errors still need redaction.
pub fn describe_error(err: &gst::message::Error) -> String {
    let source = err
        .src()
        .map_or_else(|| "pipeline".into(), |s| s.name().to_string());
    let debug = err.debug().map(|d| format!(" ({d})")).unwrap_or_default();
    format!("{source}: {}{debug}", err.error())
}

#[cfg(test)]
mod tests {
    use super::branches::stereo_caps;
    use super::*;
    use bme_core::config::{FreezeConfig, FREEZE_HISTORY};

    #[test]
    fn asks_each_encoder_for_a_keyframe_at_its_own_pace() {
        let encoders = [KeyframePace::new(), KeyframePace::new()];
        let asks = [
            (0, 1_000, true),
            (0, 1_400, false),
            (1, 1_400, true),
            (0, 1_500, true),
        ];
        for (encoder, now_ms, is_granted) in asks {
            assert_eq!(encoders[encoder].ask(now_ms), is_granted);
        }
    }

    #[test]
    fn answers_a_keyframe_request_that_came_too_soon() {
        let pace = KeyframePace::new();
        assert!(!pace.is_due(500), "nobody asked");
        assert!(pace.ask(1_000));
        assert!(!pace.is_due(2_000), "already answered");
        assert!(pace.ask(2_000) && !pace.ask(2_100) && !pace.ask(2_200));
        assert!(!pace.is_due(2_499));
        assert!(pace.is_due(2_500));
        assert!(!pace.is_due(3_500), "one answer is enough for both");
    }

    #[test]
    fn rejects_future_audio_without_confirming_a_track_return() {
        gst::init().unwrap();
        let config = ProgramConfig::from_yaml_str(include_str!(
            "../../../../config/examples/program-example.yaml"
        ))
        .unwrap();
        let source = || live_source(&stereo_caps(), 0, MAX_RAW_AUDIO_QUEUE);
        let feed = ProgramFeed {
            card: None,
            clock: ProgramClock::start(),
            video: source(),
            audio: (0..3).map(|track| (track, source())).collect(),
            latency_ns: 0,
            late_frames: AtomicU64::new(0),
            late_audio_blocks: AtomicU64::new(0),
            video_input: Mutex::new(VideoInput::new(&config)),
            sync: SyncMeter::default(),
            absent_tracks: Mutex::new(AbsentTracks::new(3)),
        };
        std::thread::sleep(std::time::Duration::from_millis(1_500));
        let now = feed.clock.now_ms();
        {
            let mut tracks = lock(&feed.absent_tracks);
            tracks.delivered(1, now - 1_500);
            tracks.delivered(1, now - 600);
            assert_eq!(tracks.delivered(1, now - 400).fill, [0, 2]);
            for _ in 0..7 {
                assert!(tracks.delivered(0, now - 250).is_unconfirmed);
            }
        }
        let block = |at_ns| ServoBlock {
            samples: vec![1.; 960],
            at_ns,
            shift_ns: 0,
            is_restart: false,
        };
        assert!(!feed.push_audio(0, block(feed.clock.now_ns() + MAX_LEAD_NS + 1_000_000_000)));
        assert_eq!(feed.late_audio_blocks(), 1);
        assert!(feed.push_audio(1, block(feed.clock.now_ns())));
        assert_eq!(feed.audio[0].1.current_level_buffers(), 1);
        assert_eq!(feed.audio[2].1.current_level_buffers(), 1);

        assert!(feed.push_audio(0, block(feed.clock.now_ns())));
        assert_eq!(feed.audio[2].1.current_level_buffers(), 2);
        let pipeline = gst::Pipeline::new();
        let sink = gst_app::AppSink::builder().sync(false).build();
        pipeline.add(&feed.audio[0].1).unwrap();
        pipeline.add(&sink).unwrap();
        feed.audio[0].1.link(&sink).unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        let gap = sink.try_pull_sample(gst::ClockTime::from_seconds(2));
        let returned = sink.try_pull_sample(gst::ClockTime::from_seconds(2));
        pipeline.set_state(gst::State::Null).unwrap();
        assert!(gap
            .unwrap()
            .buffer()
            .unwrap()
            .flags()
            .contains(gst::BufferFlags::GAP));
        assert!(returned
            .unwrap()
            .buffer()
            .unwrap()
            .flags()
            .contains(gst::BufferFlags::RESYNC));
    }

    #[test]
    fn enqueues_missing_audio_with_a_full_block_duration() {
        gst::init().unwrap();
        let source = live_source(&stereo_caps(), 0, MAX_RAW_AUDIO_QUEUE);
        let block = ServoBlock {
            samples: vec![1.; 960],
            at_ns: 0,
            shift_ns: 0,
            is_restart: false,
        };
        push_silence(&source, &block);
        assert_eq!(source.current_level_buffers(), 1);
        assert_eq!(source.current_level_bytes(), 3840);
        let pipeline = gst::Pipeline::new();
        let sink = gst_app::AppSink::builder().sync(false).build();
        pipeline.add(&source).unwrap();
        pipeline.add(&sink).unwrap();
        source.link(&sink).unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        let sample = sink.try_pull_sample(gst::ClockTime::from_seconds(2));
        pipeline.set_state(gst::State::Null).unwrap();
        let sample = sample.unwrap();
        let buffer = sample.buffer().unwrap();
        assert_eq!(buffer.duration(), Some(gst::ClockTime::from_mseconds(10)));
        assert!(buffer.flags().contains(gst::BufferFlags::GAP));
        assert!(buffer.map_readable().unwrap().iter().all(|&byte| byte == 0));
    }
    #[test]
    fn measures_each_channel_and_resets_on_silence() {
        let mut peaks = [0.0; 16];
        let mut samples = [0.01; 32];
        for channel in 0..16 {
            samples[16 + channel] = -((channel + 1) as f32 / 16.0);
        }
        measure_peaks(&samples, &mut peaks);
        for (channel, peak) in peaks.iter().enumerate() {
            assert_eq!(*peak, (channel + 1) as f32 / 16.0);
        }
        measure_peaks(&[0.0; 16], &mut peaks);
        assert_eq!(peaks, [0.0; 16]);
    }

    #[test]
    fn freezes_on_the_configured_frame_and_keeps_no_more_than_it_needs() {
        gst::init().unwrap();
        let mut config = ProgramConfig::from_yaml_str(include_str!(
            "../../../../config/examples/program-example.yaml"
        ))
        .unwrap();
        for frame in 1..=FREEZE_HISTORY {
            config.contingency.freeze = Some(FreezeConfig {
                frame,
                ..FreezeConfig::default()
            });
            let mut input = VideoInput::new(&config);
            assert!(input.selected().is_none());
            for value in 1u8..=15 {
                input.remember(&gst::Buffer::from_slice([value]));
                let expected = value.saturating_sub(frame as u8 - 1).max(1);
                let selected = input.selected().unwrap();
                assert_eq!(selected.map_readable().unwrap().as_slice(), &[expected]);
            }
            assert_eq!(input.history.len(), frame);
        }
    }

    fn block_ns(block: usize) -> i64 {
        block as i64 * 1024 * 1_000_000_000 / 48_000
    }

    /// Tones that come and go over noise, in two channels.
    fn sound(block: usize) -> Vec<f32> {
        let mut noise = 0x2545_f491u32.wrapping_mul(block as u32 + 1) | 1;
        let sample = |n: usize| {
            let t = (block * 1024 + n / 2) as f32 / 48_000.0;
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            let hz = [440.0, 587.0][n % 2];
            let swell = 0.6 + 0.4 * (t * 9.0).sin();
            (t * hz * std::f32::consts::TAU).sin() * 0.25 * swell
                + (t * hz * 5.0 * std::f32::consts::TAU).sin() * 0.08
                + (noise as f32 / u32::MAX as f32 - 0.5) * 0.03
        };
        (0..2048).map(sample).collect()
    }

    fn mixers_for_test(tracks: usize) -> Vec<TrackMixer> {
        let contribution = |channel| bme_core::ChannelContribution {
            channel,
            gain_db: 0.0,
        };
        let mapping = bme_core::TrackMapping {
            left: vec![contribution(1)],
            right: vec![contribution(2)],
        };
        (0..tracks).map(|_| TrackMixer::new(&mapping)).collect()
    }

    struct Encoded {
        units: Vec<Vec<AccessUnit>>,
        /// Blocks that reached an encoder.
        fed: usize,
    }

    /// Encodes `blocks` of [`sound`] for tracks that start with the same mix. `is_shared` false
    /// gives each an encoder of its own.
    fn encode_tracks(
        tracks: usize,
        blocks: usize,
        is_shared: bool,
        edit: impl Fn(usize, &mut [TrackMixer]),
    ) -> Encoded {
        gst::init().unwrap();
        let mixers = mixers_for_test(tracks);
        // Only what the sharing sees: the encoders all get the same bitrate.
        let bitrates = (0..tracks as u32).map(|t| if is_shared { 192 } else { t });
        let leaders = Leaders::new(bitrates.collect(), &mixers);
        let units = Arc::new(Mutex::new(vec![Vec::new(); tracks]));
        let collected = units.clone();
        let repeater = Arc::new(Repeater::new(
            &leaders,
            Arc::new(move |unit: AccessUnit| {
                if let StreamKey::Audio(track) = unit.stream {
                    lock(&collected)[track].push(unit);
                }
            }),
        ));
        let pipeline = gst::Pipeline::new();
        let chains: Vec<_> = (0..tracks)
            .map(|index| {
                let spec = TrackSpec {
                    destination_id: index.to_string(),
                    track_index: 0,
                    bitrate_kbps: 192,
                };
                let repeater = repeater.clone();
                let repeat = Arc::new(move |unit| repeater.encoded(index, &unit));
                build_track_encoder(&pipeline, index, spec, repeat).unwrap()
            })
            .collect();
        pipeline.set_state(gst::State::Playing).unwrap();
        let chains = Arc::new(chains);
        let mut feed = TrackFeed::new(chains.clone(), leaders, repeater);
        let mixers = Mutex::new(mixers);
        let wait_for = |count: usize| {
            for _ in 0..1_000 {
                if lock(&units).iter().all(|track| track.len() >= count) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("the encoders stopped before unit {count}");
        };
        for block in 0..blocks {
            edit(block, &mut lock(&mixers));
            feed.push(&mixers, &sound(block), 2, block_ns(block));
            // Faster than real time, but no encoder may fall a second behind another.
            wait_for(block.saturating_sub(10));
        }
        // The encoder holds the last block back, waiting for one more.
        wait_for(blocks - 1);
        pipeline.set_state(gst::State::Null).unwrap();
        let fed = feed.history.iter().map(History::fed_total).sum();
        let units = lock(&units).clone();
        Encoded { units, fed }
    }

    fn decode(units: &[AccessUnit]) -> Vec<f32> {
        let pipeline = gst::parse::launch(
            "appsrc name=in format=time ! avdec_aac ! audioconvert \
             ! audio/x-raw,format=F32LE,layout=interleaved ! appsink name=out sync=false",
        )
        .unwrap()
        .downcast::<gst::Pipeline>()
        .unwrap();
        let element = |name| pipeline.by_name(name).unwrap();
        let source = element("in").downcast::<gst_app::AppSrc>().unwrap();
        let sink = element("out").downcast::<gst_app::AppSink>().unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        for unit in units {
            let sample = gst::Sample::builder()
                .buffer(&unit.buffer)
                .caps(&unit.caps)
                .build();
            source.push_sample(&sample).unwrap();
        }
        source.end_of_stream().unwrap();
        let mut samples = Vec::new();
        while let Ok(sample) = sink.pull_sample() {
            samples.extend(read_f32(sample.buffer().unwrap()).unwrap());
        }
        pipeline.set_state(gst::State::Null).unwrap();
        samples
    }

    fn gain(channel: u16, gain_db: f64, ramp_ms: u32) -> AudioGainMatrix {
        AudioGainMatrix {
            destination_id: String::new(),
            track: 0,
            input_channel: channel,
            output_channel: channel,
            gain_db,
            muted: false,
            ramp_ms,
        }
    }

    /// Leaves, comes back, leaves during the return, and a leader that walks away from its group.
    fn edits(block: usize, mixers: &mut [TrackMixer]) {
        match block {
            40 | 75 => mixers[1].apply(&gain(1, -6.0, 50)),
            60 | 82 => mixers[1].apply(&gain(1, 0.0, 50)),
            110 => mixers[0].apply(&gain(2, -12.0, 0)),
            130 => mixers
                .iter_mut()
                .for_each(|mixer| mixer.apply(&gain(1, -3.0, 20))),
            _ => {}
        }
    }

    #[test]
    fn leaves_and_joins_a_shared_encoder_without_a_gap_or_a_click() {
        let shared = encode_tracks(3, 180, true, edits);
        let alone = encode_tracks(3, 180, false, edits);
        assert_eq!(alone.fed, 3 * 180);
        assert!(shared.fed < 2 * 180 + 60, "{}", shared.fed);
        for (track, (shared, alone)) in shared.units.iter().zip(&alone.units).enumerate() {
            assert_eq!(shared.len(), alone.len(), "track {track}");
            for (a, b) in shared.iter().zip(alone) {
                assert!((a.stamp.pts - b.stamp.pts).abs() <= 2, "track {track}");
                assert_eq!(a.caps, b.caps);
            }
            let (ours, theirs) = (decode(shared), decode(alone));
            assert_eq!(ours.len(), theirs.len());
            let mut mixers = mixers_for_test(3);
            let original: Vec<f32> = (0..180)
                .flat_map(|block| {
                    edits(block, &mut mixers);
                    let mut stereo = Vec::new();
                    mixers[track].mix_into(&sound(block), 2, &mut stereo);
                    stereo
                })
                .collect();
            // The decoder gives each block one frame late.
            let noise = |decoded: &[f32]| -> Vec<f32> {
                let blocks = decoded.chunks(2048).skip(1).zip(original.chunks(2048));
                blocks
                    .map(|(a, b)| a.iter().zip(b).map(|(a, b)| (a - b).powi(2)).sum::<f32>())
                    .collect()
            };
            let (ours, theirs) = (noise(&ours), noise(&theirs));
            let added_db = ours
                .iter()
                .zip(&theirs)
                .map(|(a, b)| 10.0 * (a / b).log10());
            let mut ranked: Vec<_> = added_db.enumerate().skip(2).collect();
            ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
            eprintln!(
                "track {track}: coding noise added, worst blocks {:.1?}",
                &ranked[..4]
            );
            // A cold start adds more than 20 dB, and two blocks of warm-up still add 12.
            assert!(ranked[0].1 < 3.0, "track {track}: {:?}", ranked[0]);
        }
    }
}
