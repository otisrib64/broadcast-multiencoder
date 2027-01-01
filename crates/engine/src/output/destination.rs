//! Isolated destination: its own thread, its own pipeline, its own failures.
//!
//! Fan-out takes the session lock to queue encoded units. For SRT it also writes them into
//! transport stream packets there (`ts_mux.rs`), and one streaming thread sends the result. For
//! RTMP, and for SRT at a fixed rate, streaming threads feed a muxer element, which combines
//! picture and sound for the network sink.
//! The destination worker monitors bytes sent and reconnects after a stall.

#[cfg(test)]
mod costs;

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use bme_core::{
    DestinationAction, DestinationProtocol, DestinationState, DestinationStatus, ReconnectPolicy,
    SrtLinkStatus, VideoCodec,
};
use bme_service::{log_event, Level};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use serde_json::json;

use crate::output::enhanced_flv;
use crate::output::fanout::UnitConsumer;
use crate::output::ts_mux::TsMux;
use crate::program::pipeline::{describe_error, lock, AccessUnit, StreamKey};
use crate::program::timeline::{Gate, Stamp, UnitKind};
use crate::settings::Endpoint;
use crate::srt_link::{self, Side};

const LINK_INTERVAL: Duration = Duration::from_secs(1);
const POLL: gst::ClockTime = gst::ClockTime::from_mseconds(100);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Our own delay may hold back what a connection needs to begin, but not for this long. Longer than
/// the longest delay and a group of pictures (GOP) together.
const STARVED_CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
/// Connected but no byte accepted by the peer for this long.
const STALL_TIMEOUT: Duration = Duration::from_secs(5);
/// Streaming this long proves the destination healthy and resets the backoff.
const HEALTHY_AFTER: Duration = Duration::from_secs(20);
/// The default of 128 splits a picture into hundreds of pieces. OBS Studio also sends 4096.
const RTMP_CHUNK_BYTES: u32 = 4_096;
const EOS_TIMEOUT: Duration = Duration::from_millis(1500);
/// Video uses PID 256; audio tracks take ascending PIDs starting here.
const FIRST_AUDIO_PID: usize = 257;

/// An operator action can end a session. Shutdown also ends the worker.
pub enum DestinationCommand {
    Action(DestinationAction),
    Shutdown,
}

/// One resolved endpoint and its selection of encoded program streams.
pub struct DestinationSpec {
    pub id: String,
    pub protocol: DestinationProtocol,
    pub endpoint: Endpoint,
    /// Video profile shared by all destinations that reference it.
    pub video: StreamKey,
    /// Program audio stream keys in this destination’s muxer input order.
    pub audio: Vec<StreamKey>,
    pub codec: VideoCodec,
    /// Fixed SRT transport rate including overhead. None allows a variable rate.
    pub transport_bitrate_kbps: Option<u32>,
    pub reconnect: ReconnectPolicy,
}

impl DestinationSpec {
    /// The codec that goes under an Enhanced RTMP header.
    fn enhanced(&self) -> Option<VideoCodec> {
        let is_enhanced =
            self.protocol != DestinationProtocol::Srt && self.codec != VideoCodec::H264;
        is_enhanced.then_some(self.codec)
    }
}

struct Session {
    /// Takes the pictures, or the whole transport stream if there is a `ts`.
    video: gst_app::AppSrc,
    /// Empty if there is a `ts`.
    audio: Vec<gst_app::AppSrc>,
    /// Muxes here, and not in an element, for SRT without a fixed rate.
    ts: Option<TsMux>,
    gate: Gate,
    /// First decoding timestamp (DTS) of an RTMP session. Each FLV connection starts near zero.
    origin_ns: Option<i64>,
    /// How the muxer sees Enhanced RTMP video, known from the first keyframe on.
    enhanced_caps: Option<gst::Caps>,
}

impl Session {
    fn queue_pressure(&self) -> i64 {
        let queued_bytes = std::iter::once(&self.video)
            .chain(&self.audio)
            .map(|s| s.current_level_bytes())
            .sum::<u64>();
        let (held_ns, held_bytes) = self.ts.as_ref().map_or((0, 0), TsMux::held);
        // The byte limit covers all streams even when video duration is unavailable.
        queue_pressure(
            self.video.current_level_time().nseconds() + held_ns,
            queued_bytes + held_bytes,
        )
    }

    /// Queues a unit for the streaming threads, through the muxer of this session if it has one.
    fn send(
        &mut self,
        stream: usize,
        unit: &AccessUnit,
        stamp: Stamp,
        enhanced: Option<VideoCodec>,
    ) -> Result<()> {
        if let Some(ts) = &mut self.ts {
            let messages = ts.push(stream, &unit.buffer, &unit.caps, stamp, unit.is_keyframe)?;
            if let Some(messages) = messages {
                // Only fails while the session is being torn down; errors arrive on its bus.
                let _ = self.video.push_buffer(messages);
            }
            return Ok(());
        }
        let (mut buffer, caps) = self.muxable(unit, enhanced)?;
        if let Some(writable) = buffer.get_mut() {
            writable.set_pts(gst::ClockTime::from_nseconds(stamp.pts.unsigned_abs()));
            writable.set_dts(gst::ClockTime::from_nseconds(stamp.dts.unsigned_abs()));
        }
        let sample = gst::Sample::builder().buffer(&buffer).caps(&caps).build();
        let source = match stream {
            0 => &self.video,
            track => &self.audio[track - 1],
        };
        // Fails like the one above.
        let _ = source.push_sample(&sample);
        Ok(())
    }

    /// What the muxer still holds, before the end of the stream.
    fn send_rest(&mut self) {
        if let Some(Ok(Some(messages))) = self.ts.as_mut().map(TsMux::finish) {
            let _ = self.video.push_buffer(messages);
        }
    }

    /// The unit as this session's muxer takes it.
    fn muxable(
        &mut self,
        unit: &AccessUnit,
        enhanced: Option<VideoCodec>,
    ) -> Result<(gst::Buffer, gst::Caps)> {
        let Some(codec) = enhanced.filter(|_| matches!(unit.stream, StreamKey::Video(_))) else {
            return Ok((unit.buffer.copy(), unit.caps.clone()));
        };
        let form = unit.enhanced.get(&unit.buffer, unit.is_keyframe, codec);
        let (buffer, caps) = form.as_ref().map_err(|reason| anyhow!("{reason}"))?;
        if let Some(caps) = caps {
            self.enhanced_caps = Some(caps.clone());
        }
        let caps = self
            .enhanced_caps
            .clone()
            .context("video before its first keyframe")?;
        // Shares the bytes. Each destination sets times of its own.
        Ok((buffer.copy(), caps))
    }
}

/// Fan-out entry point and status shared across this destination’s reconnects.
pub struct Inlet {
    id: String,
    video: StreamKey,
    audio: Vec<StreamKey>,
    enhanced: Option<VideoCodec>,
    is_rebased: bool,
    session: Mutex<Option<Session>>,
    state: Mutex<DestinationState>,
    bytes_finished_sessions: AtomicU64,
    bytes_this_session: AtomicU64,
    failures: AtomicU64,
    dropped_units: AtomicU64,
    srt: Mutex<Option<SrtLinkStatus>>,
}

impl Inlet {
    /// Read connection state and counters without waiting for a network reply.
    /// The worker can update individual counters between reads.
    pub fn status(&self) -> DestinationStatus {
        let finished = self.bytes_finished_sessions.load(Ordering::Relaxed);
        DestinationStatus {
            id: self.id.clone(),
            state: lock(&self.state).clone(),
            bytes_sent_total: finished + self.bytes_this_session.load(Ordering::Relaxed),
            failures_total: self.failures.load(Ordering::Relaxed),
            dropped_units_total: self.dropped_units.load(Ordering::Relaxed),
            srt: *lock(&self.srt),
        }
    }

    fn set_state(&self, state: DestinationState) {
        let level = match state {
            DestinationState::Reconnecting { .. } => Level::Warn,
            _ => Level::Info,
        };
        log_event(
            level,
            "destination_state",
            json!({ "destination": self.id, "status": state }),
        );
        *lock(&self.state) = state;
    }

    fn close(&self) -> Option<Session> {
        lock(&self.session).take()
    }
}

impl UnitConsumer for Inlet {
    fn streams(&self) -> Vec<StreamKey> {
        std::iter::once(&self.video)
            .chain(&self.audio)
            .copied()
            .collect()
    }

    fn deliver(&self, unit: &AccessUnit) {
        let mut guard = lock(&self.session);
        let Some(session) = guard.as_mut() else {
            return;
        };
        let (stream, kind) = if unit.stream == self.video {
            let kind = if unit.is_keyframe {
                UnitKind::Keyframe
            } else {
                UnitKind::DeltaFrame
            };
            (0, kind)
        } else if let Some(index) = self.audio.iter().position(|&key| key == unit.stream) {
            (1 + index, UnitKind::Audio)
        } else {
            return;
        };
        // Reading the levels locks every queue, so not for a unit that a closed gate refuses anyway.
        let queued_ns = if session.gate.depends_on_level(&kind) {
            session.queue_pressure()
        } else {
            0
        };
        if !session.gate.admit(&kind, queued_ns) {
            self.dropped_units.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let previous_origin = session.origin_ns;
        let origin = if self.is_rebased {
            *session.origin_ns.get_or_insert(unit.stamp.dts)
        } else {
            0
        };
        let stamp = unit.stamp.shifted(-origin);
        // Pre-keyframe audio was dropped by `Gate::AwaitingKeyframe` above; this drops
        // units after the first keyframe whose shifted PTS or DTS would go negative.
        if stamp.pts < 0 || stamp.dts < 0 {
            self.dropped_units.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if let Err(err) = session.send(stream, unit, stamp, self.enhanced) {
            // Nothing can follow a refused picture until the next keyframe. An open gate would
            // log every frame, and queue sound for a muxer that waits for the picture.
            session.gate = Gate::AwaitingKeyframe;
            session.origin_ns = previous_origin;
            self.dropped_units.fetch_add(1, Ordering::Relaxed);
            let reason = format!("{err:#}");
            log_event(
                Level::Error,
                "unit_refused",
                json!({ "destination": self.id, "reason": reason }),
            );
        }
    }
}

fn queue_pressure(ns: u64, bytes: u64) -> i64 {
    if bytes >= 64 * 1024 * 1024 {
        return crate::program::timeline::CONGESTED_LEVEL_NS;
    }
    i64::try_from(ns).unwrap_or(i64::MAX)
}

/// What the supervisor thread watches while a session runs.
struct Monitored<'a> {
    pipeline: &'a gst::Pipeline,
    sink: &'a gst::Element,
    sources: &'a [gst_app::AppSrc],
    receivers: Option<Arc<AtomicI64>>,
    /// Held back until a receiver connects to our listener.
    waiting: Option<Session>,
}

impl Monitored<'_> {
    /// The muxer waits for the emptiest stream, so with one of them dry nothing can be sent. That
    /// is our own delay line filling up, not a peer that stopped reading. A closed gate dries up
    /// a source as well, so then only a session with nothing left to send counts.
    fn is_starved(&self, inlet: &Inlet) -> bool {
        let session = lock(&inlet.session);
        let is_open = session.as_ref().is_some_and(|s| s.gate == Gate::Open);
        // What a muxer in the session still holds waits for another stream, as in a queue.
        let is_holding = || {
            let ts = session.as_ref().and_then(|s| s.ts.as_ref());
            ts.is_some_and(TsMux::is_backed_up)
        };
        is_starved(is_open, self.sources) && (is_open || !is_holding())
    }
}

fn is_starved(is_open: bool, sources: &[gst_app::AppSrc]) -> bool {
    let mut dry = sources.iter().map(|s| s.current_level_buffers() == 0);
    if is_open {
        dry.any(|is_dry| is_dry)
    } else {
        dry.all(|is_dry| is_dry)
    }
}

enum SessionEnd {
    Failed(String),
    Command(DestinationCommand),
}

/// Worker that owns one connection at a time and waits for Start when stopped.
pub struct Destination {
    spec: DestinationSpec,
    inlet: Arc<Inlet>,
    commands: Receiver<DestinationCommand>,
    request_keyframe: Box<dyn Fn() + Send>,
}

/// Engine access to the worker and its separately shared media inlet.
pub struct DestinationHandle {
    /// Receives media on the fan-out thread even while the worker is reconnecting.
    pub inlet: Arc<Inlet>,
    /// Queue actions for this worker. Sending does not wait for a connection.
    pub commands: Sender<DestinationCommand>,
    /// Join after shutdown to wait for pipeline release.
    pub thread: thread::JoinHandle<()>,
}

/// Start a stopped worker named for the destination. Thread creation can fail here.
/// The first Start command triggers connection setup.
pub fn spawn(
    spec: DestinationSpec,
    request_keyframe: Box<dyn Fn() + Send>,
) -> Result<DestinationHandle> {
    let inlet = Arc::new(Inlet {
        id: spec.id.clone(),
        video: spec.video,
        audio: spec.audio.clone(),
        enhanced: spec.enhanced(),
        is_rebased: spec.protocol != DestinationProtocol::Srt,
        session: Mutex::new(None),
        state: Mutex::new(DestinationState::Stopped),
        bytes_finished_sessions: AtomicU64::new(0),
        bytes_this_session: AtomicU64::new(0),
        failures: AtomicU64::new(0),
        dropped_units: AtomicU64::new(0),
        srt: Mutex::default(),
    });
    let (sender, commands) = std::sync::mpsc::channel();
    let worker = Destination {
        spec,
        inlet: inlet.clone(),
        commands,
        request_keyframe,
    };
    let thread = thread::Builder::new()
        .name(format!("dest-{}", inlet.id))
        .spawn(move || worker.run())?;
    Ok(DestinationHandle {
        inlet,
        commands: sender,
        thread,
    })
}

/// Pseudo-random unit value for backoff jitter; no cryptographic use.
fn jitter_unit() -> f64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    f64::from(nanos % 1000) / 999.0
}

impl Destination {
    fn run(self) {
        while let Ok(command) = self.commands.recv() {
            match command {
                DestinationCommand::Action(
                    DestinationAction::Stop | DestinationAction::Reconnect,
                ) => {}
                DestinationCommand::Action(DestinationAction::Start) => {
                    if self.stay_on_air().is_err() {
                        return;
                    }
                }
                DestinationCommand::Shutdown => return,
            }
        }
    }

    /// Reconnects until told to stop. `Err` means process shutdown.
    fn stay_on_air(&self) -> Result<(), ()> {
        let mut attempt = 0;
        loop {
            let mut healthy = false;
            // A stop that came while the last session ended must not open another one.
            let end = match self.commands.try_recv() {
                Ok(command) => SessionEnd::Command(command),
                Err(_) => self.connect(&mut healthy),
            };
            let command = match end {
                SessionEnd::Command(command) => Some(command),
                SessionEnd::Failed(reason) => {
                    attempt = if healthy { 1 } else { attempt + 1 };
                    self.back_off(attempt, &reason)
                }
            };
            match command {
                None => {}
                Some(DestinationCommand::Action(DestinationAction::Stop)) => {
                    self.inlet.set_state(DestinationState::Stopped);
                    return Ok(());
                }
                Some(DestinationCommand::Action(_)) => attempt = 0,
                Some(DestinationCommand::Shutdown) => {
                    self.inlet.set_state(DestinationState::Stopped);
                    return Err(());
                }
            }
        }
    }

    fn connect(&self, healthy: &mut bool) -> SessionEnd {
        self.inlet.set_state(DestinationState::Connecting);
        let end = self
            .run_session(healthy)
            .unwrap_or_else(|err| SessionEnd::Failed(format!("{err:#}")));
        self.finish_session_counters();
        end
    }

    fn finish_session_counters(&self) {
        let bytes = self.inlet.bytes_this_session.swap(0, Ordering::Relaxed);
        self.inlet
            .bytes_finished_sessions
            .fetch_add(bytes, Ordering::Relaxed);
    }

    /// Waits before the next attempt; an operator command interrupts the wait.
    fn back_off(&self, attempt: u32, reason: &str) -> Option<DestinationCommand> {
        self.inlet.failures.fetch_add(1, Ordering::Relaxed);
        let endpoint = &self.spec.endpoint;
        let wait = endpoint.retry_wait(self.spec.reconnect, attempt, jitter_unit());
        self.inlet.set_state(DestinationState::Reconnecting {
            attempt,
            next_retry_ms: wait.as_millis() as u64,
            last_error_redacted: endpoint.redactor.apply(reason),
        });
        match self.commands.recv_timeout(wait) {
            Ok(command) => Some(command),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(DestinationCommand::Shutdown),
        }
    }

    fn run_session(&self, healthy: &mut bool) -> Result<SessionEnd> {
        let (pipeline, sink, session) = self.build_pipeline()?;
        let sources: Vec<gst_app::AppSrc> = std::iter::once(&session.video)
            .chain(&session.audio)
            .cloned()
            .collect();
        let receivers = self.watch_receivers(&sink);
        let mut waiting = Some(session);
        if receivers.is_none() {
            self.open_inlet(&mut waiting);
        }
        let started = pipeline.set_state(gst::State::Playing);
        // A listener asks when a receiver comes. Asking at every attempt to open a taken port would
        // cost quality to the destinations that share the encoder.
        if started.is_ok() && receivers.is_none() {
            (self.request_keyframe)();
        }
        let end = match started {
            Ok(_) => {
                let mut session = Monitored {
                    pipeline: &pipeline,
                    sink: &sink,
                    sources: &sources,
                    receivers,
                    waiting,
                };
                self.monitor(&mut session, healthy)
            }
            Err(_) => SessionEnd::Failed(
                self.pop_error(&pipeline, gst::ClockTime::ZERO)
                    .unwrap_or_else(|| "pipeline rejected PLAYING".into()),
            ),
        };
        let session = self.inlet.close();
        *lock(&self.inlet.srt) = None;
        if let SessionEnd::Command(_) = &end {
            self.inlet.set_state(DestinationState::Stopping);
            if let Some(mut session) = session {
                session.send_rest();
            }
            finish_stream(&pipeline, &sources);
        }
        // How the session ended still counts: an error here would put a stopped destination back on air.
        if pipeline.set_state(gst::State::Null).is_err() {
            log_event(
                Level::Warn,
                "destination_release_failed",
                json!({ "destination": self.spec.id }),
            );
        }
        Ok(end)
    }

    fn open_inlet(&self, waiting: &mut Option<Session>) {
        if let Some(session) = waiting.take() {
            *lock(&self.inlet.session) = Some(session);
        }
    }

    /// Counts the receivers connected to a listener; `None` when we are the one calling.
    fn watch_receivers(&self, sink: &gst::Element) -> Option<Arc<AtomicI64>> {
        if !self.spec.endpoint.is_srt_listener() {
            return None;
        }
        let receivers = Arc::new(AtomicI64::new(0));
        for (signal, change) in [("caller-added", 1), ("caller-removed", -1)] {
            let receivers = receivers.clone();
            sink.connect(signal, false, move |_| {
                receivers.fetch_add(change, Ordering::Relaxed);
                None
            });
        }
        Some(receivers)
    }

    fn pop_error(&self, pipeline: &gst::Pipeline, timeout: gst::ClockTime) -> Option<String> {
        let kinds = [gst::MessageType::Error, gst::MessageType::Eos];
        let message = pipeline.bus()?.timed_pop_filtered(timeout, &kinds)?;
        Some(match message.view() {
            gst::MessageView::Error(err) => describe_error(err),
            _ => "peer ended the stream".into(),
        })
    }

    fn monitor(&self, session: &mut Monitored, healthy: &mut bool) -> SessionEnd {
        let mut streaming_since: Option<Instant> = None;
        let mut last_bytes = 0;
        let mut last_progress = Instant::now();
        let opened_at = Instant::now();
        let mut link_read_at = Instant::now();
        loop {
            match self.commands.try_recv() {
                // Already on air: a repeated Start is idempotent.
                Ok(DestinationCommand::Action(DestinationAction::Start)) | Err(_) => {}
                Ok(command) => return SessionEnd::Command(command),
            }
            if let Some(reason) = self.pop_error(session.pipeline, POLL) {
                return SessionEnd::Failed(reason);
            }
            if let Some(receivers) = &session.receivers {
                let has_receiver = receivers.load(Ordering::Relaxed) > 0;
                match (has_receiver, session.waiting.is_some()) {
                    // Not before: media queued for nobody would reach the first receiver stale.
                    (true, true) => {
                        self.open_inlet(&mut session.waiting);
                        (self.request_keyframe)();
                    }
                    (false, false) => return SessionEnd::Failed("receiver disconnected".into()),
                    _ => {}
                }
            }
            let progress = sink_progress(session.sink, self.spec.protocol);
            self.inlet
                .bytes_this_session
                .store(progress.bytes_sent, Ordering::Relaxed);
            if progress.bytes_sent > last_bytes || session.is_starved(&self.inlet) {
                last_bytes = progress.bytes_sent;
                last_progress = Instant::now();
            }
            if progress.is_connected
                && self.spec.protocol == DestinationProtocol::Srt
                && link_read_at.elapsed() > LINK_INTERVAL
            {
                link_read_at = Instant::now();
                *lock(&self.inlet.srt) = srt_link::read(session.sink, Side::Sender);
            }
            match streaming_since {
                None if progress.is_connected => {
                    streaming_since = Some(Instant::now());
                    last_progress = Instant::now();
                    self.inlet.set_state(DestinationState::Streaming);
                }
                None if self.spec.endpoint.is_srt_listener() => {}
                None if last_progress.elapsed() > CONNECT_TIMEOUT
                    || opened_at.elapsed() > STARVED_CONNECT_TIMEOUT =>
                {
                    return SessionEnd::Failed("connect timeout".into());
                }
                None => {}
                Some(since) => {
                    *healthy = since.elapsed() > HEALTHY_AFTER;
                    if last_progress.elapsed() > STALL_TIMEOUT {
                        return SessionEnd::Failed("peer stopped accepting data".into());
                    }
                }
            }
        }
    }

    fn build_pipeline(&self) -> Result<(gst::Pipeline, gst::Element, Session)> {
        let pipeline = gst::Pipeline::new();
        // A fixed rate needs the padding of the muxer element.
        if self.spec.protocol == DestinationProtocol::Srt
            && self.spec.transport_bitrate_kbps.unwrap_or(0) == 0
        {
            return self.build_ts_pipeline(pipeline);
        }
        let (mux, sink) = match self.spec.protocol {
            DestinationProtocol::Srt => (self.build_ts_mux()?, self.build_srt_sink()?),
            DestinationProtocol::Rtmp | DestinationProtocol::Ertmp => self.build_rtmp_output()?,
        };
        pipeline.add_many([&mux, &sink])?;
        mux.link(&sink)?;
        let is_ts = self.spec.protocol == DestinationProtocol::Srt;
        let parser = match self.spec.codec {
            // Already in the form that `enhanced_flv` declares.
            _ if self.spec.enhanced().is_some() => "identity",
            VideoCodec::H265 => "h265parse",
            _ => "h264parse",
        };
        // In a transport stream each pad number becomes a packet identifier (PID).
        let video_pad = if is_ts { "sink_256" } else { "video" };
        let video = add_source(&pipeline, parser, &mux, video_pad)?;
        let audio = (0..self.spec.audio.len())
            .map(|index| {
                let pad = if is_ts {
                    format!("sink_{}", FIRST_AUDIO_PID + index)
                } else {
                    "audio".to_string()
                };
                add_source(&pipeline, "aacparse", &mux, &pad)
            })
            .collect::<Result<Vec<_>>>()?;
        let session = Session {
            video,
            audio,
            ts: None,
            gate: Gate::AwaitingKeyframe,
            origin_ns: None,
            enhanced_caps: None,
        };
        Ok((pipeline, sink, session))
    }

    /// One queue and one thread, which only sends: the session itself writes the transport stream.
    fn build_ts_pipeline(
        &self,
        pipeline: gst::Pipeline,
    ) -> Result<(gst::Pipeline, gst::Element, Session)> {
        let ts = TsMux::new(self.spec.codec, self.spec.audio.len())?;
        let source = unbounded_source();
        source.set_caps(Some(&ts.caps()));
        let sink = self.build_srt_sink()?;
        pipeline.add_many([source.upcast_ref(), &sink])?;
        source.link(&sink)?;
        let session = Session {
            video: source,
            audio: Vec::new(),
            ts: Some(ts),
            gate: Gate::AwaitingKeyframe,
            origin_ns: None,
            enhanced_caps: None,
        };
        Ok((pipeline, sink, session))
    }

    fn build_ts_mux(&self) -> Result<gst::Element> {
        let transport_bps = u64::from(self.spec.transport_bitrate_kbps.unwrap_or(0)) * 1000;
        gst::ElementFactory::make("mpegtsmux")
            // 7 × 188-byte TS packets (1316 bytes) fit inside a standard 1500-byte UDP MTU without fragmentation.
            .property("alignment", 7i32)
            // Program Clock Reference (PCR) in 90 kHz ticks (20 ms / 40 ms); VBR rounds the interval up to a whole picture.
            .property(
                "pcr-interval",
                if transport_bps == 0 { 1800u32 } else { 3600u32 },
            )
            .property("bitrate", transport_bps)
            .build()
            .context("create mpegtsmux")
    }

    fn build_srt_sink(&self) -> Result<gst::Element> {
        let sink = gst::ElementFactory::make("srtsink")
            .property("uri", &self.spec.endpoint.uri)
            .property("sync", false)
            // Without this, an unconnected srtsink spins at 100% CPU.
            .property("wait-for-connection", true)
            // This worker manages retries, backoff, redaction, and state transitions itself.
            .property("auto-reconnect", false)
            .build()
            .context("create srtsink")?;
        if let Some(passphrase) = &self.spec.endpoint.passphrase {
            sink.set_property("passphrase", passphrase);
        }
        Ok(sink)
    }

    fn build_rtmp_output(&self) -> Result<(gst::Element, gst::Element)> {
        let mux = gst::ElementFactory::make("flvmux")
            // Streamable mode omits seek-table backpatching for live RTMP output.
            .property("streamable", true)
            .build()
            .context("create flvmux")?;
        if let Some(codec) = self.spec.enhanced() {
            enhanced_flv::announce(&mux, codec)?;
        }
        let sink = gst::ElementFactory::make("rtmp2sink")
            .property("location", &self.spec.endpoint.uri)
            .property("chunk-size", RTMP_CHUNK_BYTES)
            .property("sync", false)
            .build()
            .context("create rtmp2sink")?;
        Ok((mux, sink))
    }
}

/// Lets the muxer and server see a clean end of stream, within a bounded wait.
fn finish_stream(pipeline: &gst::Pipeline, sources: &[gst_app::AppSrc]) {
    for source in sources {
        let _ = source.end_of_stream();
    }
    let timeout = gst::ClockTime::from_mseconds(EOS_TIMEOUT.as_millis() as u64);
    let kinds = [gst::MessageType::Error, gst::MessageType::Eos];
    if let Some(bus) = pipeline.bus() {
        bus.timed_pop_filtered(timeout, &kinds);
    }
}

/// The gate stops admission under pressure and waits for a fresh keyframe;
/// zero limits disable `appsrc`'s internal bounds so `Gate` alone governs admission.
/// Independent drops here could leave a picture without its references.
fn unbounded_source() -> gst_app::AppSrc {
    gst_app::AppSrc::builder()
        .format(gst::Format::Time)
        .max_buffers(0)
        .max_bytes(0)
        .max_time(gst::ClockTime::ZERO)
        .build()
}

fn add_source(
    pipeline: &gst::Pipeline,
    parser: &str,
    mux: &gst::Element,
    mux_pad: &str,
) -> Result<gst_app::AppSrc> {
    let source = unbounded_source();
    let parse = gst::ElementFactory::make(parser)
        .build()
        .context("create parser")?;
    pipeline.add_many([source.upcast_ref(), &parse])?;
    source.link(&parse)?;
    parse.link_pads(Some("src"), mux, Some(mux_pad))?;
    Ok(source)
}

struct Progress {
    is_connected: bool,
    bytes_sent: u64,
}

/// Reads proof of life from sink statistics, never from our own push count.
fn sink_progress(sink: &gst::Element, protocol: DestinationProtocol) -> Progress {
    let stats = sink.property::<Option<gst::Structure>>("stats");
    let read = |s: &gst::StructureRef, name: &str| s.get::<u64>(name).unwrap_or(0);
    let Some(stats) = stats else {
        return Progress {
            is_connected: false,
            bytes_sent: 0,
        };
    };
    if protocol != DestinationProtocol::Srt {
        return Progress {
            is_connected: read(&stats, "out-bytes-total") > 0,
            bytes_sent: read(&stats, "out-bytes-total"),
        };
    }
    let bytes_sent = read(&stats, "bytes-sent-total");
    Progress {
        is_connected: bytes_sent > 0,
        bytes_sent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closes_a_congested_gate_even_without_video_duration() {
        let mut gate = Gate::Open;
        assert!(!gate.admit(&UnitKind::Audio, queue_pressure(0, 64 * 1024 * 1024)));
        assert_ne!(gate, Gate::Open);
        assert!(!gate.admit(&UnitKind::Audio, 0));
        assert!(gate.admit(&UnitKind::Keyframe, 0));
    }

    #[test]
    fn waits_for_the_next_keyframe_after_a_refused_one() {
        gst::init().unwrap();
        let audio = gst_app::AppSrc::builder().build();
        let inlet = Inlet {
            id: "web".into(),
            video: StreamKey::Video(0),
            audio: vec![StreamKey::Audio(0)],
            enhanced: Some(VideoCodec::Av1),
            is_rebased: true,
            session: Mutex::new(Some(Session {
                video: gst_app::AppSrc::builder().build(),
                audio: vec![audio.clone()],
                ts: None,
                gate: Gate::AwaitingKeyframe,
                origin_ns: None,
                enhanced_caps: None,
            })),
            state: Mutex::new(DestinationState::Streaming),
            bytes_finished_sessions: AtomicU64::new(0),
            bytes_this_session: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            dropped_units: AtomicU64::new(0),
            srt: Mutex::default(),
        };
        let unit = |stream, is_keyframe| AccessUnit {
            stream,
            caps: gst::Caps::new_empty_simple("video/x-av1"),
            buffer: gst::Buffer::from_slice([0u8; 4]),
            stamp: crate::program::timeline::Stamp { pts: 7, dts: 7 },
            is_keyframe,
            enhanced: Default::default(),
        };
        inlet.deliver(&unit(StreamKey::Video(0), true));
        inlet.deliver(&unit(StreamKey::Video(0), false));
        inlet.deliver(&unit(StreamKey::Audio(0), false));
        assert_eq!(audio.current_level_buffers(), 0);
        assert_eq!(inlet.status().dropped_units_total, 3);
        assert_eq!(lock(&inlet.session).as_ref().unwrap().origin_ns, None);
    }

    #[test]
    fn tells_a_filling_delay_from_a_peer_that_stopped_reading() {
        gst::init().unwrap();
        let source = |buffers: usize| {
            let source = gst_app::AppSrc::builder().build();
            for _ in 0..buffers {
                source.push_buffer(gst::Buffer::new()).unwrap();
            }
            source
        };
        let cases = [
            (true, [3, 0], true),
            (true, [3, 3], false),
            (false, [0, 0], true),
            (false, [3, 0], false),
        ];
        for (is_open, queued, expected) in cases {
            let sources = queued.map(source);
            assert_eq!(
                is_starved(is_open, &sources),
                expected,
                "{is_open} {queued:?}"
            );
        }
    }

    /// An inlet whose session muxes by itself, and the element that receives the stream.
    fn ts_inlet(pipeline: &gst::Pipeline) -> (Inlet, gst_app::AppSink) {
        let ts = TsMux::new(VideoCodec::H264, 1).unwrap();
        let source = unbounded_source();
        source.set_caps(Some(&ts.caps()));
        let sink = gst_app::AppSink::builder().sync(false).build();
        pipeline
            .add_many([source.upcast_ref::<gst::Element>(), sink.upcast_ref()])
            .unwrap();
        source.link(&sink).unwrap();
        let inlet = Inlet {
            id: "ts".into(),
            video: StreamKey::Video(0),
            audio: vec![StreamKey::Audio(0)],
            enhanced: None,
            is_rebased: false,
            session: Mutex::new(Some(Session {
                video: source,
                audio: Vec::new(),
                ts: Some(ts),
                gate: Gate::AwaitingKeyframe,
                origin_ns: None,
                enhanced_caps: None,
            })),
            state: Mutex::new(DestinationState::Streaming),
            bytes_finished_sessions: AtomicU64::new(0),
            bytes_this_session: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            dropped_units: AtomicU64::new(0),
            srt: Mutex::default(),
        };
        (inlet, sink)
    }

    fn coded(stream: StreamKey, at_ms: i64, is_keyframe: bool, bytes: usize) -> AccessUnit {
        let caps = match stream {
            StreamKey::Video(_) => gst::Caps::new_empty_simple("video/x-h264"),
            StreamKey::Audio(_) => gst::Caps::builder("audio/mpeg")
                .field("codec_data", gst::Buffer::from_slice([0x11u8, 0x90]))
                .build(),
        };
        let at_ns = at_ms * crate::program::timeline::NS_PER_MS;
        AccessUnit {
            stream,
            caps,
            buffer: gst::Buffer::from_slice(vec![at_ms as u8; bytes]),
            stamp: Stamp {
                pts: at_ns,
                dts: at_ns,
            },
            is_keyframe,
            enhanced: Default::default(),
        }
    }

    #[test]
    fn joins_a_transport_stream_at_a_keyframe_behind_the_tables() {
        gst::init().unwrap();
        let pipeline = gst::Pipeline::new();
        let (inlet, sink) = ts_inlet(&pipeline);
        pipeline.set_state(gst::State::Playing).unwrap();
        for at_ms in (1_000..1_200).step_by(20) {
            inlet.deliver(&coded(StreamKey::Video(0), at_ms, at_ms == 1_100, 2_000));
            inlet.deliver(&coded(StreamKey::Audio(0), at_ms, false, 500));
        }
        // Five pictures and their sound came before the keyframe.
        assert_eq!(inlet.status().dropped_units_total, 10);
        let sample = sink.pull_sample().unwrap();
        let bytes = sample.buffer().unwrap().map_readable().unwrap();
        let pid = |packet: usize| {
            let at = packet * 188;
            (u16::from(bytes[at + 1]) & 0x1f) << 8 | u16::from(bytes[at + 2])
        };
        assert_eq!([pid(0), pid(1), pid(2)], [0, 0x20, 256]);
        // Random access and a clock reference, and the first byte of the picture sent at 1100 ms.
        assert_eq!(bytes[2 * 188 + 5], 0x50);
        assert_eq!(bytes[3 * 188 - 1], 1_100i64 as u8);
        pipeline.set_state(gst::State::Null).unwrap();
    }

    #[test]
    fn closes_the_gate_when_a_silent_track_holds_back_the_picture() {
        gst::init().unwrap();
        let (inlet, _sink) = ts_inlet(&gst::Pipeline::new());
        let is_backed_up = || {
            let session = lock(&inlet.session);
            session
                .as_ref()
                .unwrap()
                .ts
                .as_ref()
                .unwrap()
                .is_backed_up()
        };
        inlet.deliver(&coded(StreamKey::Video(0), 1_000, true, 100));
        assert!(!is_backed_up());
        for at_ms in (1_020..=3_000).step_by(20) {
            inlet.deliver(&coded(StreamKey::Video(0), at_ms, false, 100));
        }
        assert!(is_backed_up());
        assert_eq!(inlet.status().dropped_units_total, 0);
        inlet.deliver(&coded(StreamKey::Video(0), 3_020, false, 100));
        assert_eq!(inlet.status().dropped_units_total, 1);
        assert_eq!(
            lock(&inlet.session).as_ref().unwrap().gate,
            Gate::AwaitingKeyframe
        );
    }

    /// Sound decoded before the first picture can fill a message of its own. Without the time of
    /// the program it would make the queue look as long as the program has run.
    #[test]
    fn keeps_the_gate_open_when_sound_leaves_before_the_first_picture() {
        gst::init().unwrap();
        let pipeline = gst::Pipeline::new();
        let (inlet, sink) = ts_inlet(&pipeline);
        // Takes one message and then waits, like a sink that still connects.
        let pad = sink.static_pad("sink").unwrap();
        pad.add_probe(
            gst::PadProbeType::BLOCK | gst::PadProbeType::BUFFER,
            |_, _| gst::PadProbeReturn::Ok,
        );
        pipeline.set_state(gst::State::Playing).unwrap();
        inlet.deliver(&coded(StreamKey::Video(0), 31_100, true, 20_000));
        for at_ms in [31_020, 31_041, 31_062, 31_083, 31_105] {
            inlet.deliver(&coded(StreamKey::Audio(0), at_ms, false, 500));
        }
        for (picture_ms, sound_ms) in [(31_117, 31_127), (31_134, 31_148)] {
            std::thread::sleep(Duration::from_millis(100));
            inlet.deliver(&coded(StreamKey::Video(0), picture_ms, false, 2_000));
            inlet.deliver(&coded(StreamKey::Audio(0), sound_ms, false, 500));
        }
        let queued_ns = lock(&inlet.session).as_ref().unwrap().queue_pressure();
        assert!(queued_ns < 1_000_000_000, "{queued_ns} ns");
        inlet.deliver(&coded(StreamKey::Video(0), 31_150, false, 2_000));
        assert!(lock(&inlet.session).as_ref().unwrap().gate == Gate::Open);
        pipeline.set_state(gst::State::Null).unwrap();
    }
}
