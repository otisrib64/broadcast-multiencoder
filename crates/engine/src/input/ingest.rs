//! SRT and DeckLink ingest: a disposable pipeline per session, supervised by one thread.
//!
//! Every disconnect, decode error, or program-map change ends the session and a
//! fresh pipeline replaces it. The program pipeline never notices more than a gap.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use bme_core::config::AudioMapEntry;
use bme_core::{IngestHealth, ProgramConfig, ReconnectPolicy, SrtLinkStatus};
use bme_service::{log_event, Level};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use serde_json::json;

use crate::input::input_clock::InputClock;
use crate::input::psi::ProgramMapReader;
use crate::input::servo::ClockServo;
use crate::input::stamp_guard::StampGuard;
use crate::program::clock::{running_time_ns, ProgramClock};
use crate::program::mixer::{route_to_bus, Route};
use crate::program::pipeline::{describe_error, lock, read_f32, ProgramFeed};
use crate::settings::{Endpoint, InputSource};
use crate::srt_link::{self, Side};

const NEVER: i64 = -1;
const SRT_SOURCE: &str = "srt";
const LINK_INTERVAL_MS: i64 = 1_000;
const POLL: gst::ClockTime = gst::ClockTime::from_mseconds(100);
/// Data flowing but no decoded video for this long: rebuild the session.
const NO_VIDEO_TIMEOUT_MS: i64 = 8_000;
/// A crashed sender keeps the listener busy until libsrt gives up (5 s); hang up sooner so
/// that its replacement can connect.
const NO_BYTES_TIMEOUT_MS: i64 = 2_000;
/// Input considered lost for health reporting.
const LOST_AFTER_MS: u64 = 500;
/// The mixer calls a track absent after the same time.
const SOUND_LOST_AFTER_MS: u64 = 1_000;
/// A connected client that never sent anything: it holds the only place of a listener.
const FIRST_BYTES_TIMEOUT_MS: i64 = 5_000;
/// The slate is on air meanwhile, so a longer wait would only prolong the outage.
const CALLER_RETRY: ReconnectPolicy = ReconnectPolicy {
    initial_backoff_ms: 500,
    max_backoff_ms: 2_000,
};
/// Longest time from the timestamp to the decoded frame, measured at 1080i with three B-frames.
const DECODING_MS: u32 = 70;
const MIN_LATE_LIMIT_MS: u32 = 30;
/// By then the sound that was still in the decoder when the clock settled has come out.
const SETTLED_SOUND_MS: i64 = 500;
const SHUTDOWN_POLL: Duration = Duration::from_millis(50);
/// Two seconds of 128 Mbit/s: the bound for units without a time, which `max-size-time` ignores.
const MAX_CODED_QUEUE_BYTES: u32 = 32 * 1024 * 1024;
const VIDEO_DECODERS: [&str; 3] = ["nvh264dec", "avdec_h264", "openh264dec"];
const HEVC_DECODERS: [&str; 2] = ["nvh265dec", "avdec_h265"];

/// Observable ingest state, written by streaming threads.
pub struct IngestMonitor {
    clock: ProgramClock,
    last_frame_ms: AtomicI64,
    /// When the picture last came back: sound needs time to follow it.
    picture_since_ms: AtomicI64,
    /// When each input track last delivered sound; `None` for a track that nobody uses.
    last_sound_ms: Vec<Option<AtomicI64>>,
    last_bytes_ms: AtomicI64,
    client_since_ms: AtomicI64,
    /// When the clock of the sender last jumped freely.
    clock_young_ms: AtomicI64,
    /// From the time of the sender, which the demuxer puts on every unit, to the program's.
    clock_delay_ns: AtomicI64,
    sessions: AtomicU64,
    degraded: Mutex<Option<String>>,
    format_error: Mutex<Option<String>>,
    srt: Mutex<Option<SrtLinkStatus>>,
}

impl IngestMonitor {
    pub fn new(clock: ProgramClock, audio_map: &[AudioMapEntry]) -> Self {
        let routes = group_routes(audio_map);
        let is_used = |routes: &Vec<Route>| !routes.is_empty();
        Self {
            clock,
            last_frame_ms: AtomicI64::new(NEVER),
            picture_since_ms: AtomicI64::new(NEVER),
            last_sound_ms: routes
                .iter()
                .map(|routes| is_used(routes).then(|| AtomicI64::new(NEVER)))
                .collect(),
            last_bytes_ms: AtomicI64::new(NEVER),
            client_since_ms: AtomicI64::new(NEVER),
            clock_young_ms: AtomicI64::new(NEVER),
            clock_delay_ns: AtomicI64::new(0),
            sessions: AtomicU64::new(0),
            degraded: Mutex::new(None),
            format_error: Mutex::new(None),
            srt: Mutex::default(),
        }
    }

    pub fn last_frame_ms(&self) -> Option<u64> {
        u64::try_from(self.last_frame_ms.load(Ordering::Relaxed)).ok()
    }

    pub fn srt_link(&self) -> Option<SrtLinkStatus> {
        *lock(&self.srt)
    }

    pub fn sessions(&self) -> u64 {
        self.sessions.load(Ordering::Relaxed)
    }

    pub fn health(&self) -> IngestHealth {
        if let Some(reason) = lock(&self.format_error).clone() {
            return IngestHealth::Degraded { reason };
        }
        let now = self.clock.now_ms();
        let age = self
            .last_frame_ms()
            .map_or(now, |at| now.saturating_sub(at));
        if age >= LOST_AFTER_MS || self.last_frame_ms().is_none() {
            return IngestHealth::Lost { since_ms: age };
        }
        let missing = self.tracks_without_sound().unwrap_or_default();
        let no_sound =
            (!missing.is_empty()).then(|| format!("no sound arrives on input tracks {missing:?}"));
        let reasons: Vec<String> = no_sound
            .into_iter()
            .chain(lock(&self.degraded).clone())
            .collect();
        if reasons.is_empty() {
            return IngestHealth::Locked;
        }
        IngestHealth::Degraded {
            reason: reasons.join("; "),
        }
    }

    /// Mapped input tracks, from 0, that deliver nothing while the picture goes on. `None` without
    /// a picture: then the whole input is away. Coded silence is sound.
    pub fn tracks_without_sound(&self) -> Option<Vec<usize>> {
        let now = self.clock.now_ms();
        let is_picture_live = self
            .last_frame_ms()
            .is_some_and(|at| now.saturating_sub(at) < LOST_AFTER_MS);
        let picture_since = self.picture_since_ms.load(Ordering::Relaxed);
        is_picture_live.then(|| {
            let is_missing = |last: &AtomicI64| {
                let since = last.load(Ordering::Relaxed).max(picture_since);
                now.saturating_sub(since.max(0) as u64) > SOUND_LOST_AFTER_MS
            };
            let tracks = self.last_sound_ms.iter().enumerate();
            tracks
                .filter(|(_, last)| last.as_ref().is_some_and(is_missing))
                .map(|(track, _)| track)
                .collect()
        })
    }

    fn mark_frame(&self) {
        let now = self.clock.now_ms();
        let is_back = self
            .last_frame_ms()
            .is_none_or(|at| now.saturating_sub(at) >= LOST_AFTER_MS);
        if is_back {
            self.mark(&self.picture_since_ms);
        }
        self.mark(&self.last_frame_ms);
    }

    fn mark_sound(&self, track: usize) {
        if let Some(Some(last)) = self.last_sound_ms.get(track) {
            self.mark(last);
        }
    }

    fn mark(&self, cell: &AtomicI64) {
        cell.store(self.clock.now_ms() as i64, Ordering::Relaxed);
    }

    fn is_clock_settling(&self) -> bool {
        let young = self.clock_young_ms.load(Ordering::Relaxed);
        young != NEVER && self.clock.now_ms() as i64 - young < SETTLED_SOUND_MS
    }

    fn set_degraded(&self, reason: Option<String>) {
        *lock(&self.degraded) = reason;
    }
}

pub struct Ingest {
    endpoint: InputSource,
    latency_ms: u32,
    reserve_ms: u32,
    expected: bme_core::VideoFormat,
    interlaced: bool,
    deinterlace: bool,
    routes: Vec<Vec<Route>>,
    bus_channels: usize,
    clock: ProgramClock,
    feed: Arc<ProgramFeed>,
    monitor: Arc<IngestMonitor>,
}

impl Ingest {
    pub fn new(
        cfg: &ProgramConfig,
        endpoint: InputSource,
        clock: ProgramClock,
        feed: Arc<ProgramFeed>,
        monitor: Arc<IngestMonitor>,
    ) -> Self {
        Self {
            endpoint,
            latency_ms: cfg.input.latency_ms,
            reserve_ms: cfg.input.reserve_ms,
            expected: cfg.input.video.format.clone(),
            interlaced: cfg.input.video.is_interlaced(),
            deinterlace: cfg.input.video.is_interlaced() && !cfg.output_interlaced(),
            routes: group_routes(&cfg.input.audio_map),
            bus_channels: usize::from(cfg.declared_channel_count()),
            clock,
            feed,
            monitor,
        }
    }

    pub fn spawn(self, shutdown: Arc<AtomicBool>) -> Result<thread::JoinHandle<()>> {
        let handle = thread::Builder::new()
            .name("ingest".into())
            .spawn(move || Arc::new(self).run(&shutdown))?;
        Ok(handle)
    }

    fn run(self: Arc<Self>, shutdown: &AtomicBool) {
        let mut attempt = 0;
        while !shutdown.load(Ordering::Relaxed) {
            let session = self.monitor.sessions.fetch_add(1, Ordering::Relaxed) + 1;
            let started = Instant::now();
            let frame_before = self.monitor.last_frame_ms();
            let reason = match self.run_session(shutdown) {
                Ok(()) => return,
                Err(err) => match &self.endpoint {
                    InputSource::Srt(peer) => peer.redactor.apply(&format!("{err:#}")),
                    InputSource::Decklink(_) => format!("{err:#}"),
                },
            };
            release_freed_memory();
            let had_video = started.elapsed() > Duration::from_secs(5)
                && self.monitor.last_frame_ms() != frame_before;
            attempt = if had_video { 1 } else { attempt + 1 };
            let wait = match &self.endpoint {
                InputSource::Srt(peer) => peer.retry_wait(CALLER_RETRY, attempt, 0.5),
                InputSource::Decklink(_) => Duration::from_secs(2),
            };
            log_event(
                Level::Warn,
                "ingest_session_ended",
                json!({ "session": session, "reason": reason, "retry_ms": wait.as_millis() as u64 }),
            );
            let retry_at = Instant::now() + wait;
            while Instant::now() < retry_at && !shutdown.load(Ordering::Relaxed) {
                thread::sleep(SHUTDOWN_POLL.min(wait));
            }
        }
    }

    /// Runs one connection to its end. `Ok` means shutdown was requested.
    fn run_session(self: &Arc<Self>, shutdown: &AtomicBool) -> Result<()> {
        self.monitor.last_bytes_ms.store(NEVER, Ordering::Relaxed);
        self.monitor.client_since_ms.store(NEVER, Ordering::Relaxed);
        self.monitor.set_degraded(None);
        *lock(&self.monitor.srt) = None;
        let pipeline = match &self.endpoint {
            InputSource::Srt(peer) => self.build_session(peer)?,
            InputSource::Decklink(device) => self.build_decklink(*device)?,
        };
        let _teardown = NullOnDrop(pipeline.clone());
        pipeline
            .set_state(gst::State::Playing)
            .context("ingest pipeline rejected PLAYING")?;
        let bus = pipeline.bus().context("ingest bus")?;
        let kinds = [
            gst::MessageType::Error,
            gst::MessageType::Application,
            gst::MessageType::Eos,
        ];
        let mut first_bytes_ms = None;
        let mut link_read_ms = 0;
        loop {
            if shutdown.load(Ordering::Relaxed) {
                return Ok(());
            }
            if let Some(message) = bus.timed_pop_filtered(POLL, &kinds) {
                match message.view() {
                    gst::MessageView::Error(err) => bail!("{}", describe_error(err)),
                    _ => bail!("sender disconnected"),
                }
            }
            if matches!(self.endpoint, InputSource::Decklink(_)) {
                continue;
            }
            let last_bytes = self.monitor.last_bytes_ms.load(Ordering::Relaxed);
            let now = self.clock.now_ms() as i64;
            if last_bytes == NEVER {
                let client_since = self.monitor.client_since_ms.load(Ordering::Relaxed);
                if client_since != NEVER && now - client_since > FIRST_BYTES_TIMEOUT_MS {
                    bail!("client connected but sent nothing for {FIRST_BYTES_TIMEOUT_MS} ms");
                }
                continue;
            }
            if now - last_bytes > NO_BYTES_TIMEOUT_MS {
                bail!("sender silent for {NO_BYTES_TIMEOUT_MS} ms");
            }
            let connected_ms = *first_bytes_ms.get_or_insert(now);
            if now - link_read_ms > LINK_INTERVAL_MS {
                link_read_ms = now;
                *lock(&self.monitor.srt) = pipeline
                    .by_name(SRT_SOURCE)
                    .and_then(|source| srt_link::read(&source, Side::Receiver));
            }
            let last_frame = self.monitor.last_frame_ms.load(Ordering::Relaxed);
            if now - last_frame.max(connected_ms) > NO_VIDEO_TIMEOUT_MS {
                bail!("connected but no decodable video for {NO_VIDEO_TIMEOUT_MS} ms");
            }
        }
    }

    // DeckLink SDI capture

    fn build_decklink(self: &Arc<Self>, device: u16) -> Result<gst::Pipeline> {
        let pipeline = gst::Pipeline::with_name("decklink");
        self.clock.attach(&pipeline);
        let canvas = self.feed.video_caps().context("program canvas caps")?;
        let (video, audio) = decklink_sources(device, self.deinterlace)?;
        video
            .by_name("canvas")
            .context("DeckLink canvas")?
            .set_property("caps", &canvas);
        let source = video.by_name("capture").context("DeckLink input")?;
        let feed = self.feed.clone();
        let expected = self.expected.clone();
        let monitor = self.monitor.clone();
        let recovery = feed.clone();
        let compatible = AtomicBool::new(false);
        source
            .static_pad("src")
            .context("DeckLink video output")?
            .add_probe(
                gst::PadProbeType::EVENT_DOWNSTREAM | gst::PadProbeType::BUFFER,
                move |_, info| {
                    if let Some(gst::EventView::Caps(event)) = info.event().map(|e| e.view()) {
                        let matches = matches_format(event.caps(), &expected);
                        compatible.store(matches, Ordering::Relaxed);
                        *lock(&monitor.format_error) = (!matches)
                            .then(|| format!("expected {expected}, received {}", event.caps()));
                        if !matches {
                            recovery.reset_recovery();
                        }
                    }
                    if !compatible.load(Ordering::Relaxed) && info.buffer().is_some() {
                        return gst::PadProbeReturn::Drop;
                    }
                    gst::PadProbeReturn::Ok
                },
            );
        source.connect_notify(Some("signal"), move |source, _| {
            if !source.property::<bool>("signal") {
                feed.reset_recovery();
            }
        });
        pipeline.add_many([&video, &audio])?;
        self.receive_video(&video)?;
        self.receive_audio(&audio, || Some(0))?;
        Ok(pipeline)
    }

    // SRT session and transport probe

    fn build_session(self: &Arc<Self>, peer: &Endpoint) -> Result<gst::Pipeline> {
        let pipeline = gst::Pipeline::with_name("ingest");
        self.clock.attach(&pipeline);
        let source = gst::ElementFactory::make("srtsrc")
            .name(SRT_SOURCE)
            .property("uri", &peer.uri)
            .property("latency", self.latency_ms as i32)
            .property("auto-reconnect", false)
            .build()
            .context("create srtsrc")?;
        if let Some(passphrase) = &peer.passphrase {
            source.set_property("passphrase", passphrase);
        }
        let demux = gst::ElementFactory::make("tsdemux")
            .build()
            .context("create tsdemux")?;
        let monitor = self.monitor.clone();
        source.connect("caller-added", false, move |_| {
            monitor.mark(&monitor.client_since_ms);
            None
        });
        pipeline.add_many([&source, &demux])?;
        source.link(&demux)?;

        let audio_pids = Arc::new(Mutex::new(Vec::new()));
        self.watch_transport(&source, audio_pids.clone())?;
        let ingest = Arc::downgrade(self);
        let weak_pipeline = pipeline.downgrade();
        demux.connect_pad_added(move |demux, pad| {
            let (Some(ingest), Some(pipeline)) = (ingest.upgrade(), weak_pipeline.upgrade()) else {
                return;
            };
            if let Err(err) = ingest.attach_stream(&pipeline, pad, &audio_pids) {
                gst::element_error!(demux, gst::StreamError::Failed, ["attach stream: {err:#}"]);
            }
        });
        let weak_pipeline = pipeline.downgrade();
        demux.connect_pad_removed(move |_, pad| {
            if let Some(pipeline) = weak_pipeline.upgrade() {
                remove_branch(&pipeline, pad);
            }
        });
        Ok(pipeline)
    }

    /// Reads the transport ahead of the demuxer: declared audio PIDs, which senders may announce
    /// one by one, and the clock, whose smoothed arrival replaces the real one.
    fn watch_transport(
        self: &Arc<Self>,
        source: &gst::Element,
        audio_pids: Arc<Mutex<Vec<u16>>>,
    ) -> Result<()> {
        let monitor = self.monitor.clone();
        let feed = self.feed.clone();
        let late_limit_ms = self
            .reserve_ms
            .saturating_sub(DECODING_MS)
            .max(MIN_LATE_LIMIT_MS);
        let input_clock = InputClock::new(i64::from(late_limit_ms) * 1_000_000);
        let state = Mutex::new((ProgramMapReader::default(), input_clock));
        let pad = source.static_pad("src").context("srtsrc src pad")?;
        let ended_source = source.downgrade();
        pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
            let event = info.event().map(|event| event.type_());
            if let (Some(gst::EventType::Eos), Some(source)) = (event, ended_source.upgrade()) {
                let structure = gst::Structure::new_empty("sender-disconnected");
                let _ = source.post_message(gst::message::Application::new(structure));
            }
            gst::PadProbeReturn::Ok
        });
        pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
            monitor.mark(&monitor.last_bytes_ms);
            let Some(buffer) = info.buffer_mut() else {
                return gst::PadProbeReturn::Ok;
            };
            let (reader, clock) = &mut *lock(&state);
            let Some(found) = buffer
                .map_readable()
                .ok()
                .map(|m| reader.push(m.as_slice()))
            else {
                return gst::PadProbeReturn::Ok;
            };
            if let Some(pids) = found.audio_pids {
                *lock(&audio_pids) = pids;
            }
            let arrival = buffer
                .dts_or_pts()
                .and_then(|t| i64::try_from(t.nseconds()).ok());
            let jumps = clock.jumps();
            if found.discontinuity {
                clock.reset();
            }
            if let Some(arrived) = arrival {
                for pcr in found.references {
                    clock.observe(pcr, arrived);
                }
                feed.sync
                    .clock_observed(clock.jitter_ns(), clock.jumps() - jumps);
            }
            monitor
                .clock_delay_ns
                .store(clock.delay_ns(), Ordering::Relaxed);
            if clock.is_young() || clock.jumps() > jumps {
                monitor.mark(&monitor.clock_young_ms);
            }
            let smoothed = arrival.and_then(|_| clock.packet_time());
            if let Some(at) = smoothed.map(gst::ClockTime::from_nseconds) {
                let buffer = buffer.make_mut();
                buffer.set_pts(at);
                buffer.set_dts(at);
            }
            gst::PadProbeReturn::Ok
        });
        Ok(())
    }

    fn attach_stream(
        self: &Arc<Self>,
        pipeline: &gst::Pipeline,
        pad: &gst::Pad,
        audio_pids: &Arc<Mutex<Vec<u16>>>,
    ) -> Result<()> {
        let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
        let structure = caps.structure(0).context("demuxed pad without caps")?;
        let mpeg_version = structure.get::<i32>("mpegversion").unwrap_or(0);
        let kind = structure.name().as_str();
        let pid = pad
            .name()
            .rsplit('_')
            .next()
            .and_then(|hex| u16::from_str_radix(hex, 16).ok())
            .with_context(|| format!("no PID in pad name {}", pad.name()))?;
        self.remove_stray_stamps(pad, pid);
        match (kind, mpeg_version) {
            ("video/x-h264", _) => self.attach_video(pipeline, pad, "h264parse", &VIDEO_DECODERS),
            ("video/x-h265", _) => self.attach_video(pipeline, pad, "h265parse", &HEVC_DECODERS),
            // The usual form of AAC in ISDB-T and DVB-T2, which `avdec_aac` refuses.
            ("audio/mpeg", 4) if structure.get::<&str>("stream-format") == Ok("loas") => {
                let decode = "aacparse ! audio/mpeg,stream-format=loas ! avdec_aac_latm";
                self.attach_audio(pipeline, pad, pid, decode, audio_pids)
            }
            ("audio/mpeg", 2 | 4) => {
                self.attach_audio(pipeline, pad, pid, "aacparse ! avdec_aac", audio_pids)
            }
            ("audio/mpeg", 1) => self.attach_audio(
                pipeline,
                pad,
                pid,
                "mpegaudioparse ! mpg123audiodec",
                audio_pids,
            ),
            _ => {
                let reason = format!("unsupported stream {kind} on PID 0x{pid:04x} ignored");
                self.monitor.set_degraded(Some(reason));
                link_branch(pipeline, pad, "fakesink sync=false async=false").map(drop)
            }
        }
    }

    /// The unit stays in the stream without its time, which the decoder then counts on its own.
    fn remove_stray_stamps(&self, pad: &gst::Pad, pid: u16) {
        let clock = self.clock.clone();
        let guard = Mutex::new(StampGuard::default());
        let monitor = self.monitor.clone();
        pad.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
            let segment = pad
                .sticky_event::<gst::event::Segment>(0)
                .and_then(|event| event.segment().downcast_ref::<gst::ClockTime>().cloned());
            let (Some(segment), Some(buffer)) = (segment, info.buffer_mut()) else {
                return gst::PadProbeReturn::Ok;
            };
            let delay_ns = monitor.clock_delay_ns.load(Ordering::Relaxed);
            let moved = |at: gst::ClockTime| {
                at.nseconds()
                    .checked_add_signed(delay_ns)
                    .map(gst::ClockTime::from_nseconds)
            };
            let (pts, dts) = (buffer.pts().and_then(moved), buffer.dts().and_then(moved));
            let writable = buffer.make_mut();
            writable.set_pts(pts);
            writable.set_dts(dts);
            let running_time = buffer
                .pts()
                .and_then(|pts| segment.to_running_time(pts))
                .and_then(|at| i64::try_from(at.nseconds()).ok());
            let Some(lead_ns) = running_time.map(|at| at - clock.now_ns()) else {
                return gst::PadProbeReturn::Ok;
            };
            let mut guard = lock(&guard);
            if guard.is_plausible(lead_ns) {
                return gst::PadProbeReturn::Ok;
            }
            if guard.has_just_strayed() {
                log_event(
                    Level::Warn,
                    "stray_timestamp",
                    json!({ "pid": pid, "ahead_ms": lead_ns / 1_000_000 }),
                );
            }
            let buffer = buffer.make_mut();
            buffer.set_pts(gst::ClockTime::NONE);
            buffer.set_dts(gst::ClockTime::NONE);
            gst::PadProbeReturn::Ok
        });
    }

    // Video and audio branch wiring

    fn attach_video(
        self: &Arc<Self>,
        pipeline: &gst::Pipeline,
        pad: &gst::Pad,
        parser: &str,
        decoders: &'static [&'static str],
    ) -> Result<()> {
        let canvas = self.feed.video_caps().context("program canvas caps")?;
        let raster = canvas.structure(0).context("canvas structure")?;
        let deinterlace = if self.deinterlace {
            "deinterlace fields=all !"
        } else {
            ""
        };
        let coded = link_branch(
            pipeline,
            pad,
            &format!(
                "queue max-size-buffers=0 max-size-bytes={MAX_CODED_QUEUE_BYTES} max-size-time=2000000000 \
                 ! {parser} ! capsfilter name=coded"
            ),
        )?;
        // GPU decoders negotiate system memory through the raw caps below.
        let branch = gst::parse::bin_from_description(
            &format!(
                "{deinterlace} videoconvert name=convert ! videoscale \
                 ! capsfilter name=canvas ! videobalance name=range \
                 ! appsink name=out sync=false async=false"
            ),
            true,
        )?;
        decode_when_known(&coded, &branch, decoders)?;
        let canvas = gst::Caps::builder("video/x-raw")
            .field("format", raster.get::<&str>("format")?)
            .field("width", raster.get::<i32>("width")?)
            .field("height", raster.get::<i32>("height")?)
            .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
            .build();
        normalize_color(&branch, canvas)?;
        self.receive_video(&branch)
    }

    fn receive_video(self: &Arc<Self>, branch: &gst::Bin) -> Result<()> {
        let ingest = self.clone();
        let mut checked_caps: Option<gst::Caps> = None;
        on_sample(branch, move |sample| {
            if checked_caps.as_ref().map(|c| c.as_ref()) != sample.caps() {
                checked_caps = sample.caps_owned();
                ingest.check_scan_type(sample);
            }
            let (Some(buffer), Some(pts)) =
                (sample.buffer(), sample.buffer().and_then(|b| b.pts()))
            else {
                return;
            };
            if let Some(at) = running_time_ns(sample, pts) {
                if ingest.feed.push_video(buffer, at) {
                    ingest.monitor.mark_frame();
                }
            }
        })
    }

    fn check_scan_type(&self, sample: &gst::Sample) {
        let info = sample
            .caps()
            .and_then(|caps| gst_video::VideoInfo::from_caps(caps).ok());
        let Some(info) = info else { return };
        let expects_interlaced = self.interlaced && !self.deinterlace;
        if info.is_interlaced() != expects_interlaced {
            self.monitor.set_degraded(Some(format!(
                "input is {}, configuration expects {}",
                if info.is_interlaced() {
                    "interlaced"
                } else {
                    "progressive"
                },
                if expects_interlaced {
                    "interlaced"
                } else {
                    "progressive"
                },
            )));
        }
    }

    fn attach_audio(
        self: &Arc<Self>,
        pipeline: &gst::Pipeline,
        pad: &gst::Pad,
        pid: u16,
        decode: &str,
        audio_pids: &Arc<Mutex<Vec<u16>>>,
    ) -> Result<()> {
        let branch = link_branch(
            pipeline,
            pad,
            &format!(
                "queue max-size-buffers=0 max-size-bytes={MAX_CODED_QUEUE_BYTES} max-size-time=2000000000 \
                 ! {decode} ! audioconvert ! audioresample \
                 ! audio/x-raw,format=F32LE,layout=interleaved,rate=48000 \
                 ! appsink name=out sync=false async=false"
            ),
        )?;
        let audio_pids = audio_pids.clone();
        // A PMT update can move a PID to another track during a session.
        self.receive_audio(&branch, move || {
            lock(&audio_pids).iter().position(|&known| known == pid)
        })
    }

    fn receive_audio(
        self: &Arc<Self>,
        branch: &gst::Bin,
        track_index: impl Fn() -> Option<usize> + Send + 'static,
    ) -> Result<()> {
        let ingest = self.clone();
        let mut playing = AudioPlayback::default();
        on_sample(branch, move |sample| {
            let channels = sample
                .caps()
                .and_then(|caps| caps.structure(0)?.get::<i32>("channels").ok())
                .and_then(|n| usize::try_from(n).ok());
            let (Some(buffer), Some(channels)) = (sample.buffer(), channels) else {
                return;
            };
            let track = track_index();
            let Some((track, routes)) = track
                .and_then(|t| Some((t, ingest.routes.get(t)?)))
                .filter(|(_, routes)| !routes.is_empty())
            else {
                return;
            };
            let stamp = buffer.pts().and_then(|pts| running_time_ns(sample, pts));
            if let (Some(at), Some(samples)) = (stamp, read_f32(buffer)) {
                let is_settling = ingest.monitor.is_clock_settling();
                let Some(mut block) = playing.push((track, channels), &samples, at, is_settling)
                else {
                    gst::warning!(gst::CAT_DEFAULT, "Ignoring malformed PCM on track {track}");
                    return;
                };
                block.samples = route_to_bus(&block.samples, channels, routes, ingest.bus_channels);
                if ingest.feed.push_audio(track, block) {
                    ingest.monitor.mark_sound(track);
                }
            }
        })
    }
}

/// Groups the audio map by input track: `routes[track] = [(source channel, bus channel)]`.
fn group_routes(map: &[AudioMapEntry]) -> Vec<Vec<Route>> {
    let tracks = map
        .iter()
        .map(|e| usize::from(e.track) + 1)
        .max()
        .unwrap_or(0);
    let mut routes = vec![Vec::new(); tracks];
    for entry in map {
        routes[usize::from(entry.track)]
            .push((usize::from(entry.channel), usize::from(entry.to) - 1));
    }
    routes
}

#[derive(Default)]
struct AudioPlayback(Option<((usize, usize), ClockServo)>);
impl AudioPlayback {
    fn push(
        &mut self,
        key: (usize, usize),
        samples: &[f32],
        at: i64,
        is_settling: bool,
    ) -> Option<crate::input::servo::ServoBlock> {
        let channels = key.1;
        if channels == 0 || samples.is_empty() || !samples.len().is_multiple_of(channels) {
            return None;
        }
        self.0 = self.0.take().filter(|(current, _)| *current == key);
        let (_, servo) = self
            .0
            .get_or_insert_with(|| (key, ClockServo::new(channels)));
        Some(servo.push(samples, at, is_settling))
    }
}

fn matches_format(caps: &gst::CapsRef, expected: &bme_core::VideoFormat) -> bool {
    let Ok(info) = gst_video::VideoInfo::from_caps(caps) else {
        return false;
    };
    let rate = expected.frame_rate;
    info.width() == expected.resolution.width
        && info.height() == expected.resolution.height
        && info.is_interlaced() == expected.interlaced
        && info.fps() == gst::Fraction::new(rate.num as i32, rate.den as i32)
}

fn decklink_sources(device: u16, deinterlace: bool) -> Result<(gst::Bin, gst::Bin)> {
    let fields = if deinterlace {
        "deinterlace fields=all !"
    } else {
        ""
    };
    let video = gst::parse::bin_from_description(&format!(
        "decklinkvideosrc name=capture device-number={device} connection=sdi mode=auto drop-no-signal-frames=true \
         ! queue ! {fields} videoconvert ! capsfilter name=canvas ! appsink name=out sync=false async=false"
    ), false)?;
    let audio = gst::parse::bin_from_description(&format!(
        "decklinkaudiosrc device-number={device} connection=embedded channels=16 \
         ! queue ! audioconvert ! audio/x-raw,channels=16,format=F32LE,rate=48000,layout=interleaved,channel-mask=(bitmask)0x0 \
         ! appsink name=out sync=false async=false"
    ), false)?;
    Ok((video, audio))
}

/// glibc keeps the memory of a closed session's frames. Reconnections spread over a long event
/// would make the process grow (120 MB after 24 of them in 8 h).
fn release_freed_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: `malloc_trim` is thread-safe and only returns pages that are already free.
    unsafe {
        libc::malloc_trim(0);
    }
}

// Color normalization and dynamic decoder helpers

/// Brings any input to BT.709 limited range, which is what every encoder is told it gets.
///
/// `videoconvert` translates the matrix, but GStreamer 1.28 relabels full range as limited without
/// touching a pixel. So the range stays as it came, and `videobalance` scales it afterwards.
fn normalize_color(branch: &gst::Bin, canvas: gst::Caps) -> Result<()> {
    let element = |name: &str| branch.by_name(name).with_context(|| format!("find {name}"));
    let (canvas_filter, range) = (element("canvas")?, element("range")?);
    let input = element("convert")?
        .static_pad("sink")
        .context("converter sink pad")?;
    let apply = move |is_full_range: bool| {
        let colorimetry = if is_full_range { "1:3:5:1" } else { "bt709" };
        let mut caps = canvas.clone();
        caps.make_mut().set("colorimetry", colorimetry);
        canvas_filter.set_property("caps", caps);
        let (contrast, brightness, saturation) = if is_full_range {
            // The element computes 16 + (Y - 16) * contrast + 255 * brightness.
            let contrast = 219.0 / 255.0;
            (contrast, 16.0 * contrast / 255.0, 224.0 / 255.0)
        } else {
            (1.0, 0.0, 1.0)
        };
        range.set_property("contrast", contrast);
        range.set_property("brightness", brightness);
        range.set_property("saturation", saturation);
    };
    apply(false);
    input.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
        if let Some(gst::EventView::Caps(event)) = info.event().map(|event| event.view()) {
            if let Ok(video) = gst_video::VideoInfo::from_caps(event.caps()) {
                apply(video.colorimetry().range() == gst_video::VideoColorRange::Range0_255);
            }
        }
        gst::PadProbeReturn::Ok
    });
    Ok(())
}

struct NullOnDrop(gst::Pipeline);

impl Drop for NullOnDrop {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

fn branch_name(pad: &gst::Pad) -> String {
    format!("branch_{}_{:p}", pad.name(), pad.as_ptr())
}

fn remove_branch(pipeline: &gst::Pipeline, pad: &gst::Pad) {
    if let Some(branch) = pipeline.by_name(&branch_name(pad)) {
        // The demuxer may still own a stream lock. Keep the pad identity reserved until teardown.
        let retired = pad.clone();
        pipeline.call_async(move |pipeline| {
            // Otherwise a pipeline that is closing meanwhile sets it back to its own state.
            branch.set_locked_state(true);
            if branch.set_state(gst::State::Null).is_err() || pipeline.remove(&branch).is_err() {
                gst::warning!(gst::CAT_DEFAULT, "Cannot retire {}", retired.name());
            }
        });
    }
}

/// The first decoder that takes this exact stream. GPUs refuse 4:2:2 and 10-bit H.264, which
/// contribution encoders send all the time.
fn pick_decoder(decoders: &[&str], coded: &gst::CapsRef) -> Option<gst::ElementFactory> {
    decoders
        .iter()
        .filter_map(|name| gst::ElementFactory::find(name))
        .find(|factory| factory.can_sink_any_caps(coded))
}

/// Links `coded` to `decoded` through a decoder once the parser has told what the stream is.
fn decode_when_known(
    coded: &gst::Bin,
    decoded: &gst::Bin,
    decoders: &'static [&'static str],
) -> Result<()> {
    let ghost = coded.static_pad("src").context("parsed video pad")?;
    coded.remove_pad(&ghost)?;
    coded.add(decoded)?;
    decoded.sync_state_with_parent()?;
    let output = coded
        .by_name("coded")
        .and_then(|filter| filter.static_pad("src"))
        .context("parsed video pad")?;
    let (coded, decoded) = (coded.downgrade(), decoded.downgrade());
    output.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |output, info| {
        let caps = match info.event().map(|event| event.view()) {
            Some(gst::EventView::Caps(event)) if !output.is_linked() => event.caps_owned(),
            _ => return gst::PadProbeReturn::Ok,
        };
        let (Some(coded), Some(decoded)) = (coded.upgrade(), decoded.upgrade()) else {
            return gst::PadProbeReturn::Ok;
        };
        if let Err(err) = plug_decoder(&coded, output, &decoded, decoders, &caps) {
            gst::element_error!(coded, gst::StreamError::Decode, ["decode {caps}: {err:#}"]);
        }
        gst::PadProbeReturn::Remove
    });
    Ok(())
}

fn plug_decoder(
    coded: &gst::Bin,
    output: &gst::Pad,
    decoded: &gst::Bin,
    decoders: &[&str],
    caps: &gst::CapsRef,
) -> Result<()> {
    let decoder = pick_decoder(decoders, caps)
        .with_context(|| format!("none of {decoders:?} takes this stream"))?
        .create()
        .build()?;
    coded.add(&decoder)?;
    let result = (|| -> Result<()> {
        decoder.link(decoded)?;
        output.link(&decoder.static_pad("sink").context("decoder sink pad")?)?;
        decoder.sync_state_with_parent()?;
        Ok(())
    })();
    if result.is_err() {
        coded.remove(&decoder)?;
        decoder.call_async(|element| {
            if element.set_state(gst::State::Null).is_err() {
                gst::warning!(gst::CAT_DEFAULT, "Decoder cleanup failed");
            }
        });
    }
    result
}

fn link_branch(pipeline: &gst::Pipeline, pad: &gst::Pad, description: &str) -> Result<gst::Bin> {
    let branch = gst::parse::bin_from_description(description, true)?;
    branch.set_property("name", branch_name(pad));
    // The demuxer ends a pad whenever the program map changes. A parser that gets EOS before
    // its first frame raises an error, which would kill the healthy replacement branch too.
    pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, |_, info| {
        let is_eos = info
            .event()
            .is_some_and(|event| event.type_() == gst::EventType::Eos);
        if is_eos {
            gst::PadProbeReturn::Drop
        } else {
            gst::PadProbeReturn::Ok
        }
    });
    pipeline.add(&branch)?;
    branch.sync_state_with_parent()?;
    pad.link(&branch.static_pad("sink").context("branch sink pad")?)?;
    Ok(branch)
}

fn on_sample(
    branch: &gst::Bin,
    mut handle: impl FnMut(&gst::Sample) + Send + 'static,
) -> Result<()> {
    let sink = branch
        .by_name("out")
        .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
        .ok_or_else(|| anyhow!("branch without appsink"))?;
    let callbacks = gst_app::AppSinkCallbacks::builder()
        .new_sample(move |sink| {
            let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
            handle(&sample);
            Ok(gst::FlowSuccess::Ok)
        })
        .build();
    sink.set_callbacks(callbacks);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restarts_audio_on_layout_changes_and_rejects_partial_frames() {
        let mut source = AudioPlayback::default();
        for channels in [2, 1, 6, 2] {
            assert!(
                source
                    .push((0, channels), &vec![0.0; channels * 480], 0, false)
                    .unwrap()
                    .is_restart
            );
        }
        assert!(source.push((0, 2), &[1.0], 0, false).is_none());
        assert!(source.push((0, 0), &[], 0, false).is_none());
    }
    #[test]
    fn rejects_a_different_capture_rate_before_conversion() {
        gst::init().unwrap();
        let cfg = ProgramConfig::from_yaml_str(include_str!(
            "../../../../config/examples/program-4x-8ch-cbr.yaml"
        ))
        .unwrap();
        for (num, den, ok) in [(60000, 1001, true), (60, 1, false)] {
            let caps = gst::Caps::builder("video/x-raw")
                .field("format", "UYVY")
                .field("width", 1920i32)
                .field("height", 1080i32)
                .field("framerate", gst::Fraction::new(num, den))
                .build();
            assert_eq!(matches_format(&caps, &cfg.input.video.format), ok);
        }
    }
    #[test]
    fn retires_a_demux_branch_without_reusing_its_name() {
        gst::init().unwrap();
        let pipeline = gst::Pipeline::new();
        let make_pad = || {
            gst::Pad::builder(gst::PadDirection::Src)
                .name("audio_0101")
                .build()
        };
        let pad = make_pad();
        let old = link_branch(&pipeline, &pad, "fakesink").unwrap();
        remove_branch(&pipeline, &pad);
        let replacement = make_pad();
        let new = link_branch(&pipeline, &replacement, "fakesink").unwrap();
        assert_ne!(old.name(), new.name());
        for _ in 0..100 {
            if old.parent().is_none() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(old.parent().is_none());
        assert!(new.parent().is_some());
    }
    #[test]
    fn routes_sixteen_embedded_channels_from_one_interleaved_track() {
        let map = (0..16)
            .map(|channel| AudioMapEntry {
                track: 0,
                channel,
                to: 16 - channel,
            })
            .collect::<Vec<_>>();
        let routes = group_routes(&map);
        let input = (0..32).map(|sample| sample as f32).collect::<Vec<_>>();
        let bus = route_to_bus(&input, 16, &routes[0], 16);
        assert_eq!(
            bus[..16],
            input[..16].iter().rev().copied().collect::<Vec<_>>()
        );
        assert_eq!(
            bus[16..],
            input[16..].iter().rev().copied().collect::<Vec<_>>()
        );
    }

    #[test]
    #[ignore = "requires the GStreamer DeckLink plugin"]
    fn builds_decklink_capture_branches() {
        gst::init().unwrap();
        for deinterlace in [false, true] {
            let (video, audio) = decklink_sources(2, deinterlace).unwrap();
            let capture = video.by_name("capture").unwrap();
            assert!(capture.property::<bool>("drop-no-signal-frames"));
            assert_eq!(capture.property::<i32>("device-number"), 2);
            assert!(capture.has_property("signal"));
            assert!(audio.by_name("out").is_some());
        }
    }

    #[test]
    fn picks_the_first_decoder_that_takes_the_profile() {
        gst::init().unwrap();
        let picked = |profile: &str| {
            let coded = gst::Caps::builder("video/x-h264")
                .field("stream-format", "byte-stream")
                .field("alignment", "au")
                .field("profile", profile)
                .build();
            pick_decoder(&["missing", "openh264dec", "avdec_h264"], &coded)
                .map(|factory| factory.name().to_string())
        };
        assert_eq!(picked("high").as_deref(), Some("openh264dec"));
        assert_eq!(picked("high-4:2:2").as_deref(), Some("avdec_h264"));
        assert_eq!(picked("high-10").as_deref(), Some("avdec_h264"));
    }

    #[test]
    fn reports_only_the_used_tracks_that_went_quiet_under_a_live_picture() {
        gst::init().unwrap();
        let entry = |track, to| AudioMapEntry {
            track,
            channel: 0,
            to,
        };
        let monitor = IngestMonitor::new(ProgramClock::start(), &[entry(0, 1), entry(2, 2)]);
        assert_eq!(monitor.tracks_without_sound(), None);
        thread::sleep(Duration::from_millis(1_200));
        monitor.mark_frame();
        assert_eq!(monitor.tracks_without_sound(), Some(vec![]));
        for _ in 0..12 {
            thread::sleep(Duration::from_millis(100));
            monitor.mark_frame();
            monitor.mark_sound(2);
        }
        assert_eq!(monitor.tracks_without_sound(), Some(vec![0]));
        assert!(matches!(monitor.health(), IngestHealth::Degraded { .. }));
        monitor.mark_sound(0);
        assert_eq!(monitor.health(), IngestHealth::Locked);
    }

    #[test]
    fn groups_audio_map_by_track_keeping_gaps() {
        let entry = |track, channel, to| AudioMapEntry { track, channel, to };
        let routes = group_routes(&[entry(2, 0, 5), entry(0, 0, 1), entry(0, 1, 2)]);
        assert_eq!(routes, [vec![(0, 0), (1, 1)], vec![], vec![(0, 4)]]);
    }
}
