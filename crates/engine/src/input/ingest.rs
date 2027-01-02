//! SRT and DeckLink ingest: a disposable pipeline per session, supervised by one thread.
//!
//! A disconnect or pipeline error ends a session. A new program map can
//! replace individual streams within it. Streaming threads hand decoded
//! samples to the program, which keeps running across reconnects.

mod color;
mod decklink;
mod direct;
mod srt;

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

use crate::input::servo::ClockServo;
use crate::program::clock::{running_time_ns, ProgramClock};
use crate::program::mixer::{route_to_bus, Route};
use crate::program::pipeline::{describe_error, lock, read_f32, ProgramFeed};
use crate::settings::InputSource;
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
/// Bound the wait for an SRT caller to try the sender again.
const CALLER_RETRY: ReconnectPolicy = ReconnectPolicy {
    initial_backoff_ms: 500,
    max_backoff_ms: 2_000,
};
/// By then the sound that was still in the decoder when the clock settled has come out.
const SETTLED_SOUND_MS: i64 = 500;
const SHUTDOWN_POLL: Duration = Duration::from_millis(50);

/// Session and signal health shared by ingest, streaming threads and the engine.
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
    /// Smoothed `arrived_ns - sent_ns` offset added to demuxed timestamps to reach program time.
    clock_delay_ns: AtomicI64,
    sessions: AtomicU64,
    degraded: Mutex<Option<String>>,
    scan_mismatch: Mutex<Option<String>>,
    format_error: Mutex<Option<String>>,
    srt: Mutex<Option<SrtLinkStatus>>,
}

impl IngestMonitor {
    /// Watch only tracks routed to the program. The clock runs across sessions.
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
            scan_mismatch: Mutex::new(None),
            format_error: Mutex::new(None),
            srt: Mutex::default(),
        }
    }

    /// Program time of the last picture accepted into a frame slot, or None before the first.
    pub fn last_frame_ms(&self) -> Option<u64> {
        u64::try_from(self.last_frame_ms.load(Ordering::Relaxed)).ok()
    }

    /// Latest receiver statistics, or None for capture cards or unavailable statistics.
    pub fn srt_link(&self) -> Option<SrtLinkStatus> {
        *lock(&self.srt)
    }

    /// Counts connection attempts, including the current attempt and setup errors.
    pub fn sessions(&self) -> u64 {
        self.sessions.load(Ordering::Relaxed)
    }

    /// Report a capture format error first. For a lost picture, `since_ms` is the
    /// elapsed time since the last accepted frame or since the program clock started.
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
            .chain(lock(&self.scan_mismatch).clone())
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

    fn check_scan_type(&self, is_interlaced: bool, expects_interlaced: bool) {
        *lock(&self.scan_mismatch) = (is_interlaced != expects_interlaced).then(|| {
            format!(
                "input is {}, configuration expects {}",
                if is_interlaced {
                    "interlaced"
                } else {
                    "progressive"
                },
                if expects_interlaced {
                    "interlaced"
                } else {
                    "progressive"
                },
            )
        });
    }
}

/// Owns the input settings and the connection to one continuous program.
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
    /// Prepare routing and scan conversion. The worker opens the input after spawn.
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

    /// Start the ingest supervisor. Setup and retries run on that thread.
    /// An error here means the thread could not start.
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
        *lock(&self.monitor.scan_mismatch) = None;
        *lock(&self.monitor.srt) = None;
        let pipeline = match &self.endpoint {
            InputSource::Srt(peer) => self.build_session(peer)?,
            InputSource::Decklink(device) => self.build_decklink(*device)?,
        };
        // Every exit must stop streaming before the next session takes over the input.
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
            // DeckLink reports signal loss via its property rather than closing the stream; contingency handles missing frames.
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

    fn receive_video(self: &Arc<Self>, branch: &gst::Bin) -> Result<Arc<PictureReceiver>> {
        let receiver = Arc::new(PictureReceiver {
            ingest: self.clone(),
            checked_caps: Mutex::new(None),
        });
        let receive = receiver.clone();
        on_sample(branch, move |sample| receive.take(sample))?;
        Ok(receiver)
    }

    fn check_scan_type(&self, sample: &gst::Sample) {
        let info = sample
            .caps()
            .and_then(|caps| gst_video::VideoInfo::from_caps(caps).ok());
        let Some(info) = info else { return };
        // Runs after deinterlacing, so deinterlaced 1080i is expected to be progressive here.
        let expects_interlaced = self.interlaced && !self.deinterlace;
        self.monitor
            .check_scan_type(info.is_interlaced(), expects_interlaced);
    }

    fn receive_audio(
        self: &Arc<Self>,
        branch: &gst::Bin,
        track_index: impl Fn() -> Option<usize> + Send + 'static,
    ) -> Result<()> {
        let ingest = self.clone();
        // Resampling history belongs to this decoder and its current track layout.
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

/// Passes the decoded pictures of one video stream to the program.
struct PictureReceiver {
    ingest: Arc<Ingest>,
    checked_caps: Mutex<Option<gst::Caps>>,
}

impl PictureReceiver {
    fn take(&self, sample: &gst::Sample) {
        let mut checked_caps = lock(&self.checked_caps);
        if checked_caps.as_ref().map(|c| c.as_ref()) != sample.caps() {
            *checked_caps = sample.caps_owned();
            self.ingest.check_scan_type(sample);
        }
        // The frame lock needs a presentation timestamp (PTS) to choose a program slot.
        let (Some(buffer), Some(pts)) = (sample.buffer(), sample.buffer().and_then(|b| b.pts()))
        else {
            return;
        };
        if let Some(at) = running_time_ns(sample, pts) {
            if self.ingest.feed.push_video(buffer, at) {
                self.ingest.monitor.mark_frame();
            }
        }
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

/// Keyed by `(track, channels)` so `ClockServo` restarts when either changes.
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

/// glibc keeps the memory of a closed session's frames. Reconnections spread over a long event
/// would make the process grow (120 MB after 24 of them in 8 h).
fn release_freed_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: `malloc_trim` is thread-safe and only returns pages that are already free.
    unsafe {
        libc::malloc_trim(0);
    }
}

struct NullOnDrop(gst::Pipeline);

impl Drop for NullOnDrop {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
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
    fn clears_scan_mismatch_while_preserving_other_warnings() {
        gst::init().unwrap();
        let monitor = IngestMonitor::new(ProgramClock::start(), &[]);
        let other = "unsupported stream data ignored";
        let mismatch = "input is interlaced, configuration expects progressive";
        monitor.mark_frame();
        monitor.set_degraded(Some(other.into()));
        monitor.check_scan_type(true, false);
        assert_eq!(
            monitor.health(),
            IngestHealth::Degraded {
                reason: format!("{other}; {mismatch}"),
            }
        );
        monitor.check_scan_type(false, false);
        assert_eq!(
            monitor.health(),
            IngestHealth::Degraded {
                reason: other.into()
            }
        );
        monitor.set_degraded(None);
        monitor.check_scan_type(true, false);
        assert_eq!(
            monitor.health(),
            IngestHealth::Degraded {
                reason: mismatch.into()
            }
        );
        monitor.check_scan_type(false, false);
        assert_eq!(monitor.health(), IngestHealth::Locked);
    }

    #[test]
    fn groups_audio_map_by_track_keeping_gaps() {
        let entry = |track, channel, to| AudioMapEntry { track, channel, to };
        let routes = group_routes(&[entry(2, 0, 5), entry(0, 0, 1), entry(0, 1, 2)]);
        assert_eq!(routes, [vec![(0, 0), (1, 1)], vec![], vec![(0, 4)]]);
    }
}
