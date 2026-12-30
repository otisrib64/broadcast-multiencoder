//! Always-on program pipeline: composes live input over the slate at an exact
//! nominal cadence, encodes once per profile/track, and hands off access units.
//!
//! It touches no network. `compositor` and `audiomixer` run with `force-live`,
//! so output cadence depends only on the clock and never on the input.

use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, bail, Context, Result};
use bme_core::config::FieldOrder;
use bme_core::{
    AudioGainMatrix, AudioMapping, ProgramConfig, VideoCodec, VideoProfile, AAC_FRAME_SAMPLES,
    CANONICAL_AUDIO_SAMPLE_RATE_HZ,
};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;

use crate::input::servo::ServoBlock;
use crate::input::stamp_guard::MAX_LEAD_NS;
use crate::program::absent_tracks::AbsentTracks;
use crate::program::av_sync::SyncMeter;
use crate::program::clock::{running_time_ns, ProgramClock};
use crate::program::contingency::{AirSwitch, Contingency, Medium, OnAir};
use crate::program::encoder;
use crate::program::mixer::TrackMixer;
use crate::program::timeline::{FrameLock, Stamp};

/// Decoded video waiting for its presentation time (covers a 1 s encoder VBV).
const MAX_RAW_VIDEO_QUEUE: gst::ClockTime = gst::ClockTime::from_mseconds(1500);
const MAX_RAW_AUDIO_QUEUE: gst::ClockTime = gst::ClockTime::from_seconds(5);
const SLATE_DECODE_TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(5);

/// Identifies one encoded elementary stream of the program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamKey {
    Video(usize),
    Audio(usize),
}

/// Encoded access unit, timestamped in program running time.
#[derive(Clone)]
pub struct AccessUnit {
    pub stream: StreamKey,
    pub caps: gst::Caps,
    pub buffer: gst::Buffer,
    pub stamp: Stamp,
    pub is_keyframe: bool,
}

pub type UnitHandler = Arc<dyn Fn(AccessUnit) + Send + Sync>;

/// One stereo AAC encode, addressed by destination and track index.
pub struct TrackSpec {
    pub destination_id: String,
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

pub struct ProgramPipeline {
    pipeline: gst::Pipeline,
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
        let live_video = live_source(&canvas, latency_ns, MAX_RAW_VIDEO_QUEUE);
        let slate = match &cfg.contingency.slate {
            Some(path) => Some(load_slate(path, &canvas)?),
            None => None,
        };
        let (live_video_pad, tee) = build_video_input(&pipeline, &canvas, &live_video, slate)?;
        let video_sinks = profiles
            .iter()
            .enumerate()
            .map(|(index, profile)| {
                let queue_name = format!("encode{index}");
                let sink = build_video_encoder(&pipeline, &tee, cfg, profile, &queue_name)?;
                forward_units(&sink, StreamKey::Video(index), on_unit.clone());
                Ok(sink)
            })
            .collect::<Result<Vec<_>>>()?;

        let track_chains = tracks
            .into_iter()
            .enumerate()
            .map(|(index, spec)| build_track_encoder(&pipeline, index, spec, on_unit.clone()))
            .collect::<Result<Vec<_>>>()?;
        let tracks = Arc::new(track_chains);
        let mixers: Mixers = Arc::new(Mutex::new(mapping.tracks().map(TrackMixer::new).collect()));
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
            tracks.clone(),
            mixers.clone(),
            clipped_samples.clone(),
            peaks.clone(),
        );

        let feed = Arc::new(ProgramFeed {
            clock: clock.clone(),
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

    pub fn play(&self) -> Result<()> {
        self.pipeline
            .set_state(gst::State::Playing)
            .context("program pipeline rejected PLAYING")?;
        Ok(())
    }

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

    pub fn set_on_air(&self, on_air: OnAir) {
        lock(&self.air_switch).request(on_air);
    }

    /// Asks one encoder, or all of them, for an IDR. Rate limited: simultaneous reconnects must not
    /// break CBR. One destination that keeps reconnecting must not cost the others quality either.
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

    pub fn audio_peak_dbfs(&self) -> Vec<f32> {
        let peaks = lock(&self.peaks).clone();
        peaks
            .into_iter()
            .map(|peak| 20.0 * peak.max(1e-6).log10())
            .collect()
    }

    pub fn dropped_audio(&self) -> u64 {
        self.tracks
            .iter()
            .map(|t| t.source.property::<u64>("dropped"))
            .sum()
    }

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
    video: gst_app::AppSrc,
    /// One per input track that the audio map uses, with its number.
    audio: Vec<(usize, gst_app::AppSrc)>,
    latency_ns: i64,
    late_frames: AtomicU64,
    late_audio_blocks: AtomicU64,
    video_input: Mutex<VideoInput>,
    pub sync: SyncMeter,
    absent_tracks: Mutex<AbsentTracks>,
}

impl ProgramFeed {
    pub fn video_caps(&self) -> Option<gst::Caps> {
        self.video.caps()
    }

    fn is_late(&self, running_time_ns: i64) -> bool {
        running_time_ns + self.latency_ns < self.clock.now_ns()
    }

    /// Queues a decoded frame for presentation at `running_time_ns`. Returns whether it has a place
    /// on air. One from the far future has none: it would take that of all that come before it.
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

    pub fn reset_recovery(&self) {
        lock(&self.video_input).contingency.reset_recovery();
    }

    pub fn contingency_mode(&self) -> bme_core::ContingencyMode {
        lock(&self.video_input).contingency.mode()
    }

    pub fn set_contingency_mode(&self, mode: bme_core::ContingencyMode) {
        lock(&self.video_input).contingency.set_mode(mode);
    }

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

    /// Returns whether the track counts as present: a few leftovers of a lost one do not.
    pub fn push_audio(&self, track: usize, bus_block: ServoBlock) -> bool {
        let Some(slot) = self.audio.iter().position(|(used, _)| *used == track) else {
            return false;
        };
        let attendance = lock(&self.absent_tracks).delivered(slot, self.clock.now_ms());
        if bus_block.at_ns - self.clock.now_ns() > MAX_LEAD_NS {
            self.late_audio_blocks.fetch_add(1, Ordering::Relaxed);
            return !attendance.is_unconfirmed;
        }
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

    pub fn late_audio_blocks(&self) -> u64 {
        self.late_audio_blocks.load(Ordering::Relaxed)
    }

    /// Frames that missed their slot, came from the far future, or overflowed the raw queue.
    pub fn dropped_frames(&self) -> u64 {
        self.late_frames.load(Ordering::Relaxed) + self.video.property::<u64>("dropped")
    }
}

const MIN_KEYFRAME_REQUEST_INTERVAL_MS: u64 = 500;

const NEVER_REQUESTED: u64 = u64::MAX;

/// Limits how often one encoder is asked for a keyframe. Destinations ask from their own threads.
struct KeyframePace {
    last_ms: AtomicU64,
    /// Somebody asked too soon. Without an answer they would stay dark until the next GOP, which
    /// may be 20 s away.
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

fn canvas_caps(cfg: &ProgramConfig, format: &str) -> gst::Caps {
    let resolution = cfg.input.video.format.resolution;
    let rate = cfg.program_frame_rate();
    let caps = gst::Caps::builder("video/x-raw")
        .field("format", format)
        .field("width", resolution.width as i32)
        .field("height", resolution.height as i32)
        .field(
            "framerate",
            gst::Fraction::new(rate.num as i32, rate.den as i32),
        )
        .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
        .field("colorimetry", "bt709")
        .field("chroma-site", "mpeg2");
    if !cfg.output_interlaced() {
        return caps.field("interlace-mode", "progressive").build();
    }
    let order = match cfg.input.video.field_order {
        FieldOrder::Tff => "top-field-first",
        FieldOrder::Bff => "bottom-field-first",
    };
    caps.field("interlace-mode", "interleaved")
        .field("field-order", order)
        .build()
}

fn bus_caps(channels: u16) -> gst::Caps {
    gst::Caps::builder("audio/x-raw")
        .field("format", "F32LE")
        .field("layout", "interleaved")
        .field("rate", CANONICAL_AUDIO_SAMPLE_RATE_HZ as i32)
        .field("channels", i32::from(channels))
        .field("channel-mask", gst::Bitmask::new(0))
        .build()
}

fn stereo_caps() -> gst::Caps {
    gst::Caps::builder("audio/x-raw")
        .field("format", "F32LE")
        .field("layout", "interleaved")
        .field("rate", CANONICAL_AUDIO_SAMPLE_RATE_HZ as i32)
        .field("channels", 2i32)
        .field("channel-mask", gst::Bitmask::new(0x3))
        .build()
}

fn live_source(caps: &gst::Caps, latency_ns: i64, max_time: gst::ClockTime) -> gst_app::AppSrc {
    let source = gst_app::AppSrc::builder()
        .caps(caps)
        .format(gst::Format::Time)
        .is_live(true)
        .max_buffers(0)
        .max_bytes(0)
        .max_time(max_time)
        .leaky_type(gst_app::AppLeakyType::Downstream)
        .build();
    source.set_latency(
        gst::ClockTime::from_nseconds(latency_ns as u64),
        gst::ClockTime::NONE,
    );
    source
}

fn make(factory: &str) -> Result<gst::Element> {
    gst::ElementFactory::make(factory)
        .build()
        .with_context(|| format!("create element {factory}"))
}

fn capsfilter(caps: &gst::Caps) -> Result<gst::Element> {
    let filter = make("capsfilter")?;
    filter.set_property("caps", caps);
    Ok(filter)
}

/// Decodes the slate PNG once into a single canvas-sized raw frame.
fn load_slate(path: &str, canvas: &gst::Caps) -> Result<gst::Buffer> {
    let mut progressive = canvas.clone();
    if let Some(s) = progressive.make_mut().structure_mut(0) {
        s.remove_fields(["framerate", "field-order"]);
        s.set("interlace-mode", "progressive");
    }
    let description = format!(
        "filesrc name=file ! pngdec ! videoconvert ! videoscale add-borders=true \
         ! appsink name=out sync=false caps=\"{progressive}\""
    );
    let pipeline = gst::parse::launch(&description)?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow!("slate pipeline"))?;
    pipeline
        .by_name("file")
        .context("slate filesrc")?
        .set_property("location", path);
    let sink = pipeline
        .by_name("out")
        .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
        .context("slate appsink")?;
    pipeline.set_state(gst::State::Playing)?;
    let sample = sink.try_pull_sample(SLATE_DECODE_TIMEOUT);
    pipeline.set_state(gst::State::Null)?;
    sample
        .and_then(|s| s.buffer_owned())
        .with_context(|| format!("decode slate image '{path}'"))
}

fn build_video_input(
    pipeline: &gst::Pipeline,
    canvas: &gst::Caps,
    live: &gst_app::AppSrc,
    slate: Option<gst::Buffer>,
) -> Result<(gst::Pad, gst::Element)> {
    let compositor = gst::ElementFactory::make("compositor")
        .property("force-live", true)
        .property_from_str("background", "black")
        .build()
        .context("create compositor")?;
    let filter = capsfilter(canvas)?;
    let tee = make("tee")?;
    pipeline.add_many([live.upcast_ref(), &compositor, &filter, &tee])?;
    gst::Element::link_many([&compositor, &filter, &tee])?;

    if let Some(frame) = slate {
        let source = gst_app::AppSrc::builder()
            .caps(canvas)
            .format(gst::Format::Time)
            .build();
        pipeline.add(&source)?;
        let pad = compositor
            .request_pad_simple("sink_%u")
            .context("slate pad")?;
        pad.set_property("zorder", 0u32);
        pad.set_property("repeat-after-eos", true);
        source.static_pad("src").context("slate src")?.link(&pad)?;
        push_stamped(&source, frame, 0);
        source.end_of_stream()?;
    }
    let pad = compositor
        .request_pad_simple("sink_%u")
        .context("live video pad")?;
    pad.set_property("zorder", 1u32);
    // Hold the last frame through short gaps; the contingency machine decides when to cut.
    pad.set_property("max-last-buffer-repeat", u64::MAX);
    live.static_pad("src")
        .context("live video src")?
        .link(&pad)?;
    Ok((pad, tee))
}

fn build_video_encoder(
    pipeline: &gst::Pipeline,
    tee: &gst::Element,
    cfg: &ProgramConfig,
    profile: &VideoProfile,
    queue_name: &str,
) -> Result<gst_app::AppSink> {
    // The thread takes this name, which tells it apart in top, gdb, and the tests.
    let queue = gst::ElementFactory::make("queue")
        .name(queue_name)
        .property("max-size-buffers", 5u32)
        .property("max-size-bytes", 0u32)
        .property("max-size-time", 0u64)
        .build()?;
    let raw = gst::Caps::builder("video/x-raw")
        .field("format", encoder::preferred_raw_format(profile.encoder))
        .field("width", profile.resolution.width as i32)
        .field("height", profile.resolution.height as i32)
        .field(
            "framerate",
            gst::Fraction::new(profile.fps.num as i32, profile.fps.den as i32),
        )
        .build();
    let encoder = encoder::build(profile, cfg.output_interlaced())?;
    let (parser, media) = match profile.codec {
        VideoCodec::H264 => ("h264parse", "video/x-h264"),
        VideoCodec::H265 => ("h265parse", "video/x-h265"),
        VideoCodec::Av1 => ("av1parse", "video/x-av1"),
    };
    let parse = make(parser)?;
    let (stream_format, alignment) = match profile.codec {
        VideoCodec::Av1 => ("obu-stream", "tu"),
        VideoCodec::H264 | VideoCodec::H265 => {
            parse.set_property("config-interval", -1i32);
            ("byte-stream", "au")
        }
    };
    let mut units = gst::Caps::builder(media)
        .field("stream-format", stream_format)
        .field("alignment", alignment);
    if let Some(name) = encoder::required_profile(profile) {
        units = units.field("profile", name);
    }
    let sink = unit_sink(&units.build());
    let chain = [
        queue,
        make("videoconvert")?,
        make("videoscale")?,
        make("videorate")?,
        capsfilter(&raw)?,
        encoder,
        parse,
        sink.clone().upcast(),
    ];
    pipeline.add_many(&chain)?;
    gst::Element::link_many(&chain)?;
    tee.link(&chain[0])?;
    Ok(sink)
}

fn unit_sink(caps: &gst::Caps) -> gst_app::AppSink {
    gst_app::AppSink::builder()
        .caps(caps)
        .sync(false)
        .async_(false)
        .build()
}

fn forward_units(sink: &gst_app::AppSink, stream: StreamKey, on_unit: UnitHandler) {
    let callbacks = gst_app::AppSinkCallbacks::builder()
        .new_sample(move |sink| {
            let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
            if let Some(unit) = access_unit(&sample, stream) {
                on_unit(unit);
            }
            Ok(gst::FlowSuccess::Ok)
        })
        .build();
    sink.set_callbacks(callbacks);
}

fn access_unit(sample: &gst::Sample, stream: StreamKey) -> Option<AccessUnit> {
    let buffer = sample.buffer_owned()?;
    let pts = running_time_ns(sample, buffer.pts()?)?;
    // AV1 units come in display order, and FLV has no separate decoding time for them.
    let has_decoding_time = !sample.caps()?.structure(0)?.has_name("video/x-av1");
    let dts = buffer
        .dts()
        .filter(|_| has_decoding_time)
        .and_then(|dts| running_time_ns(sample, dts))
        .unwrap_or(pts);
    let is_keyframe = !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);
    Some(AccessUnit {
        stream,
        caps: sample.caps_owned()?,
        buffer,
        stamp: Stamp { pts, dts },
        is_keyframe,
    })
}

/// Applies the switch to a mixer's live pads right before each output block is mixed.
fn follow_switch(
    live_pads: &[gst::Pad],
    medium: Medium,
    air_switch: &Arc<Mutex<AirSwitch>>,
    mute: bool,
) {
    let show = move |pads: &[gst::Pad], on_air: OnAir| {
        let is_live = on_air == OnAir::Live;
        for pad in pads {
            match medium {
                Medium::Video => {
                    pad.set_property("alpha", if on_air != OnAir::Slate { 1.0f64 } else { 0.0 })
                }
                Medium::Audio => pad.set_property("mute", mute && !is_live),
            }
        }
    };
    let Some(mixer) = live_pads.first().and_then(|pad| pad.parent_element()) else {
        return;
    };
    show(live_pads, OnAir::Slate);
    mixer.set_property("emit-signals", true);
    let pads: Vec<_> = live_pads.iter().map(|pad| pad.downgrade()).collect();
    let air_switch = air_switch.clone();
    let shown = Mutex::new(OnAir::Slate);
    mixer.connect("samples-selected", false, move |args| {
        let position_ns = i64::try_from(args.get(2)?.get::<u64>().ok()?).ok()?;
        let wanted = lock(&air_switch).advance(medium, position_ns);
        let mut shown = lock(&shown);
        if *shown != wanted {
            let pads: Vec<_> = pads.iter().filter_map(|pad| pad.upgrade()).collect();
            show(&pads, wanted);
            *shown = wanted;
        }
        None
    });
}

fn build_audio_bus(
    pipeline: &gst::Pipeline,
    channels: u16,
    tracks: usize,
    latency_ns: i64,
) -> Result<(Vec<gst_app::AppSrc>, Vec<gst::Pad>, gst_app::AppSink)> {
    let caps = bus_caps(channels);
    let mixer = gst::ElementFactory::make("audiomixer")
        .property("force-live", true)
        // One block per AAC frame, so each encoder call yields exactly one access unit.
        .property(
            "output-buffer-duration-fraction",
            gst::Fraction::new(
                AAC_FRAME_SAMPLES as i32,
                CANONICAL_AUDIO_SAMPLE_RATE_HZ as i32,
            ),
        )
        .build()
        .context("create audiomixer")?;
    let sink = unit_sink(&caps);
    pipeline.add_many([&mixer, sink.upcast_ref()])?;
    mixer.link_filtered(&sink, &caps)?;
    let mut sources = Vec::with_capacity(tracks);
    let mut pads = Vec::with_capacity(tracks);
    for _ in 0..tracks {
        let source = live_source(&caps, latency_ns, MAX_RAW_AUDIO_QUEUE);
        pipeline.add(&source)?;
        let pad = mixer
            .request_pad_simple("sink_%u")
            .context("audio bus pad")?;
        source
            .static_pad("src")
            .context("live audio src")?
            .link(&pad)?;
        sources.push(source);
        pads.push(pad);
    }
    Ok((sources, pads, sink))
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

fn mix_bus_into_tracks(
    bus: &gst_app::AppSink,
    channels: u16,
    tracks: Arc<Vec<TrackChain>>,
    mixers: Mixers,
    clipped_total: Arc<AtomicU64>,
    peaks: Arc<Mutex<Vec<f32>>>,
) {
    let channels = usize::from(channels);
    let mut mixed = vec![(Vec::<f32>::new(), 0u64); tracks.len()];
    let callbacks = gst_app::AppSinkCallbacks::builder()
        .new_sample(move |sink| {
            let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
            let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
            let samples = read_f32(buffer).ok_or(gst::FlowError::Error)?;
            let pts = buffer.pts().ok_or(gst::FlowError::Error)?;
            let running_time = running_time_ns(&sample, pts).ok_or(gst::FlowError::Error)?;
            measure_peaks(&samples, &mut lock(&peaks));
            for (mixer, (stereo, clipped)) in lock(&mixers).iter_mut().zip(&mut mixed) {
                *clipped = mixer.mix_into(&samples, channels, stereo);
            }
            for (track, (stereo, clipped)) in tracks.iter().zip(&mixed) {
                clipped_total.fetch_add(*clipped, Ordering::Relaxed);
                push_stamped(&track.source, f32_buffer(stereo), running_time);
            }
            Ok(gst::FlowSuccess::Ok)
        })
        .build();
    bus.set_callbacks(callbacks);
}

fn build_track_encoder(
    pipeline: &gst::Pipeline,
    index: usize,
    spec: TrackSpec,
    on_unit: UnitHandler,
) -> Result<TrackChain> {
    let source = live_source(&stereo_caps(), 0, MAX_RAW_AUDIO_QUEUE);
    let encoder = make("avenc_aac")?;
    encoder.set_property("bitrate", (spec.bitrate_kbps * 1000) as i32);
    let sink = unit_sink(
        &gst::Caps::builder("audio/mpeg")
            .field("mpegversion", 4i32)
            .field("stream-format", "raw")
            .field("framed", true)
            .build(),
    );
    let chain = [
        source.clone().upcast(),
        make("audioconvert")?,
        encoder,
        make("aacparse")?,
        sink.clone().upcast(),
    ];
    pipeline.add_many(&chain)?;
    gst::Element::link_many(&chain)?;
    forward_units(&sink, StreamKey::Audio(index), on_unit);
    Ok(TrackChain {
        destination_id: spec.destination_id,
        track_index: spec.track_index,
        source,
    })
}

/// Checks that every element the configuration needs exists before going on air.
pub fn check_elements(cfg: &ProgramConfig) -> Result<()> {
    let base = [
        "srtsrc",
        "tsdemux",
        "aacparse",
        "avdec_aac",
        "videobalance",
        "compositor",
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

pub fn read_f32(buffer: &gst::BufferRef) -> Option<Vec<f32>> {
    let map = buffer.map_readable().ok()?;
    let (samples, remainder) = map.as_slice().as_chunks::<4>();
    if !remainder.is_empty() {
        return None;
    }
    Some(samples.iter().map(|b| f32::from_le_bytes(*b)).collect())
}

/// Locks ignoring poisoning: release builds abort on panic, so state is never torn.
pub fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn describe_error(err: &gst::message::Error) -> String {
    let source = err
        .src()
        .map_or_else(|| "pipeline".into(), |s| s.name().to_string());
    let debug = err.debug().map(|d| format!(" ({d})")).unwrap_or_default();
    format!("{source}: {}{debug}", err.error())
}

#[cfg(test)]
mod tests {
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
}
