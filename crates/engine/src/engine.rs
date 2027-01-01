//! Wire ingest, composition, encoding and delivery into one supervised program.
//! The fan-out thread schedules encoded media for all destinations.
//! Each destination can reconnect while the program keeps encoding.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use bme_core::{
    alarms, validate_delays, AlarmBook, AlarmChange, AudioMapping, AudioMappingStatus, CoreError,
    DelayConfig, DestinationAction, EngineCommand, EngineStatus, FrameRate, LivenessMetrics,
    MappingStorage, PreviousRun, ProgramConfig, RecoveryStatus, RestartPolicy, Severity, SyncLevel,
    VideoProfile, AAC_FRAME_SAMPLES, CANONICAL_AUDIO_SAMPLE_RATE_HZ, DEFAULT_RAMP_MS,
};
use bme_service::events::unix_ms;
use bme_service::{log_event, Level};
use gstreamer as gst;
use serde_json::json;

use crate::input::ingest::{Ingest, IngestMonitor};
use crate::output::destination::{self, DestinationCommand, DestinationHandle, DestinationSpec};
use crate::output::fanout::{Audience, Fanout, FanoutInput, UnitConsumer};
use crate::output::output_meter::OutputMeter;
use crate::program::av_sync::SyncAlarm;
use crate::program::clock::ProgramClock;
use crate::program::contingency::OnAir;
use crate::program::pipeline::{self, lock, ProgramPipeline, StreamKey, TrackSpec};
use crate::settings::{self, EnvLookup};
use crate::state::mapping_store::MappingStore;
use crate::state::stop_store::StopStore;

const SUPERVISOR_TICK: gst::ClockTime = gst::ClockTime::from_mseconds(20);
const ALARM_INTERVAL_MS: u64 = 250;
/// The encoder is clock-driven: silence this long means it is wedged.
const ENCODER_STALL_MS: u64 = 5_000;
/// Warm-up grace before the first encoded unit is due from each stream.
const ENCODER_START_GRACE_MS: u64 = 15_000;
/// Encoded units waiting for the fan-out: about 10 s of four outputs with 16 channels each.
const DISTRIBUTION_UNITS: usize = 16_384;

/// Shared control and supervision state for one running program.
pub struct Engine {
    config: ProgramConfig,
    previous_run: PreviousRun,
    clock: ProgramClock,
    program: Arc<ProgramPipeline>,
    on_air: Mutex<OnAir>,
    sync_alarm: Mutex<SyncAlarm>,
    /// Input tracks that the log last named as missing.
    missing_tracks: Mutex<Vec<usize>>,
    delays: Mutex<DelayConfig>,
    output_meter: Arc<OutputMeter>,
    /// Keep the order of queued snapshots and mixer updates identical.
    audio_mapping: Mutex<AudioMapping>,
    mapping_store: MappingStore,
    stop_store: StopStore,
    alarms: Mutex<AlarmBook>,
    alarms_checked_ms: AtomicU64,
    /// Locked around send and status update so concurrent delay/buffer changes stay ordered.
    fanout: Mutex<SyncSender<FanoutInput>>,
    ingest: Arc<IngestMonitor>,
    ingest_thread: thread::JoinHandle<()>,
    destinations: Vec<DestinationHandle>,
    /// Last received unit time per stream in program ms, or -1 before the first unit.
    progress: Arc<HashMap<StreamKey, AtomicI64>>,
    fanout_thread: Mutex<Option<thread::JoinHandle<()>>>,
    overflow: Arc<AtomicBool>,
    slate_switches: AtomicU64,
    shutdown: Arc<AtomicBool>,
}

impl Engine {
    /// Resolve endpoints, read restart state and start the media workers. Setup can
    /// block on files and pipeline construction. An error aborts startup. Output
    /// workers wait for a separate start command.
    pub fn start(
        cfg: &ProgramConfig,
        lookup: EnvLookup,
        state_dir: Option<&Path>,
        previous_run: PreviousRun,
    ) -> Result<Arc<Self>> {
        settings::ensure_supported(cfg)?;
        gst::init().context("initialize GStreamer")?;
        pipeline::check_elements(cfg)?;
        let input = settings::input_endpoint(cfg, lookup)?;
        let clock = ProgramClock::start();
        let profiles = used_profiles(cfg);
        let (specs, tracks) = plan_destinations(cfg, &profiles, lookup)?;
        let (mapping_store, audio_mapping) =
            MappingStore::open(state_dir, &cfg.program.id, AudioMapping::from_config(cfg))?;
        let ids: Vec<String> = cfg.destinations.iter().map(|d| d.id.clone()).collect();
        let stop_store = StopStore::open(state_dir, &cfg.program.id, &ids)?;

        // Encoder callbacks must never wait for a destination. A refused unit marks the
        // whole distribution path unhealthy for the supervisor.
        let (sender, receiver) = sync_channel(DISTRIBUTION_UNITS);
        let overflow = Arc::new(AtomicBool::new(false));
        let failed = overflow.clone();
        let progress = Arc::new(
            (0..profiles.len())
                .map(StreamKey::Video)
                .chain((0..tracks.len()).map(StreamKey::Audio))
                .map(|key| (key, AtomicI64::new(-1)))
                .collect::<HashMap<_, _>>(),
        );
        let unit_sender = sender.clone();
        let raw_profiles: Vec<&VideoProfile> = profiles.iter().map(|(_, p)| *p).collect();
        let program = Arc::new(ProgramPipeline::build(
            cfg,
            &raw_profiles,
            tracks,
            &audio_mapping,
            clock.clone(),
            Arc::new(move |unit| {
                if unit_sender.try_send(FanoutInput::Unit(unit)).is_err() {
                    failed.store(true, Ordering::Relaxed);
                }
            }),
        )?);

        let destinations = specs
            .into_iter()
            .map(|spec| {
                let requester = keyframe_requester(&program, Some(spec.video));
                destination::spawn(spec, requester)
            })
            .collect::<Result<Vec<_>>>()?;
        let output_meter = Arc::new(OutputMeter::new(cfg.output_buffer));
        let shutdown = Arc::new(AtomicBool::new(false));
        let fanout = Fanout {
            shutdown: shutdown.clone(),
            clock: clock.clone(),
            delays: cfg.delays,
            buffer: cfg.output_buffer,
            readiness_ms: readiness_ms(
                cfg.input.reserve_ms,
                cfg.program_frame_rate(),
                &raw_profiles,
            ),
            meter: output_meter.clone(),
            audience: Audience::new(
                destinations
                    .iter()
                    .map(|d| d.inlet.clone() as Arc<dyn UnitConsumer>)
                    .collect(),
            ),
            request_keyframe: keyframe_requester(&program, None),
            progress: progress.clone(),
        };
        let fanout_thread = thread::Builder::new()
            .name("fanout".into())
            .spawn(move || fanout.run(receiver))?;

        program.play()?;
        let monitor = Arc::new(IngestMonitor::new(clock.clone(), &cfg.input.audio_map));
        let ingest_thread = Ingest::new(
            cfg,
            input,
            clock.clone(),
            program.feed.clone(),
            monitor.clone(),
        )
        .spawn(shutdown.clone())?;

        let engine = Arc::new(Self {
            config: cfg.clone(),
            previous_run,
            clock,
            program,
            on_air: Mutex::new(OnAir::Slate),
            sync_alarm: Mutex::new(SyncAlarm::new(frame_ns(cfg.program_frame_rate()))),
            missing_tracks: Mutex::default(),
            delays: Mutex::new(cfg.delays),
            output_meter,
            audio_mapping: Mutex::new(audio_mapping),
            mapping_store,
            stop_store,
            alarms: Mutex::default(),
            alarms_checked_ms: AtomicU64::new(0),
            fanout: Mutex::new(sender),
            ingest: monitor,
            ingest_thread,
            destinations,
            progress,
            overflow,
            fanout_thread: Mutex::new(Some(fanout_thread)),
            slate_switches: AtomicU64::new(0),
            shutdown,
        });
        Ok(engine)
    }

    /// Run on a blocking worker until shutdown. Pipeline errors, distribution failure
    /// or a stalled encoder end supervision with an error. Ingest reconnects on its
    /// own thread and does not end supervision.
    pub fn supervise(&self) -> Result<()> {
        while !self.shutdown.load(Ordering::Relaxed) {
            if let Some(error) = self.program.poll_error(SUPERVISOR_TICK) {
                bail!("program pipeline: {error}");
            }
            self.program.send_owed_keyframes();
            self.update_contingency();
            self.update_sync_alarm();
            self.update_sound_alarm();
            self.update_alarms();
            self.check_encoder_progress()?;
        }
        Ok(())
    }

    fn update_contingency(&self) {
        let mut previous = lock(&self.on_air);
        let on_air = self.program.feed.update_contingency(*previous);
        if *previous == on_air {
            return;
        }
        if *previous == OnAir::Live {
            // The next sender must not be measured against the last block of this one.
            self.program.feed.sync.forget_shifts();
        }
        *previous = on_air;
        self.program.set_on_air(on_air);
        let switches = self.slate_switches.fetch_add(1, Ordering::Relaxed) + 1;
        let (level, on_air) = match on_air {
            OnAir::Live => (Level::Info, "live"),
            OnAir::Slate => (Level::Warn, "slate"),
            OnAir::Freeze => (Level::Warn, "freeze"),
        };
        log_event(
            level,
            "contingency",
            json!({ "on_air": on_air, "switches": switches }),
        );
    }

    fn update_sync_alarm(&self) {
        let meter = &self.program.feed.sync;
        let is_live = *lock(&self.on_air) == OnAir::Live;
        let mut alarm = lock(&self.sync_alarm);
        let change = if is_live {
            alarm.tick(self.clock.now_ms(), meter)
        } else {
            // Nobody sees the input, and the next sender must not inherit the alarm of this one.
            alarm.reset()
        };
        drop(alarm);
        let Some(level) = change else {
            return;
        };
        let severity = if level == SyncLevel::Steady {
            Level::Info
        } else {
            Level::Warn
        };
        log_event(severity, "input_sync", json!(meter.status(level)));
    }

    fn update_sound_alarm(&self) {
        let Some(missing) = self.ingest.tracks_without_sound() else {
            return;
        };
        let mut known = lock(&self.missing_tracks);
        if *known == missing {
            return;
        }
        let severity = if missing.is_empty() {
            Level::Info
        } else {
            Level::Warn
        };
        log_event(
            severity,
            "input_sound",
            json!({ "missing_tracks": missing }),
        );
        *known = missing;
    }

    fn update_alarms(&self) {
        let now = self.clock.now_ms();
        if now.saturating_sub(self.alarms_checked_ms.load(Ordering::Relaxed)) < ALARM_INTERVAL_MS {
            return;
        }
        self.alarms_checked_ms.store(now, Ordering::Relaxed);
        let conditions = alarms::conditions(&self.status(), unix_ms());
        let changes = lock(&self.alarms).update(now, conditions);
        for change in changes {
            log_alarm(change);
        }
    }

    /// Age of the least recent video profile in program ms, or `None` if any profile has not emitted yet (`-1`).
    fn encoded_age_ms(&self) -> Option<u64> {
        let last = u64::try_from(
            self.progress
                .iter()
                .filter(|(key, _)| matches!(key, StreamKey::Video(_)))
                .map(|(_, at)| at.load(Ordering::Relaxed))
                .min()?,
        )
        .ok()?;
        Some(self.clock.now_ms().saturating_sub(last))
    }

    fn check_encoder_progress(&self) -> Result<()> {
        if self.overflow.load(Ordering::Relaxed) {
            bail!("encoded distribution queue exhausted or closed");
        }
        let now = self.clock.now_ms();
        for (key, at) in self.progress.iter() {
            if stalled(now, at.load(Ordering::Relaxed)) {
                bail!("encoder {key:?} stopped producing packets");
            }
        }
        Ok(())
    }

    /// Configured ID used to check that an API command targets this program.
    pub fn program_id(&self) -> &str {
        &self.config.program.id
    }

    /// The program file as loaded: it names the variables that hold secrets, never their values.
    pub fn config(&self) -> &ProgramConfig {
        &self.config
    }

    /// True while the stop list is being saved. Check storage status for the outcome.
    pub fn is_saving_stops(&self) -> bool {
        self.stop_store.storage() == MappingStorage::Saving
    }

    /// Whether anything that a restart must find is still on its way to the disk.
    pub fn is_saving(&self) -> bool {
        self.is_saving_stops() || self.mapping_store.storage() == MappingStorage::Saving
    }

    /// Sample live state for HTTP or alarms. Reads take separate locks, so streaming
    /// can advance between fields. Video age follows the least recent used profile.
    pub fn status(&self) -> EngineStatus {
        let now = self.clock.now_ms();
        let air = *lock(&self.on_air);
        let (open_fds, rss_bytes) = process_usage();
        EngineStatus {
            program_id: self.config.program.id.clone(),
            uptime_ms: now,
            delays: *lock(&self.delays),
            output_buffer: self.output_meter.status(),
            contingency_mode: self.program.feed.contingency_mode(),
            ingest_health: self.ingest.health(),
            liveness: LivenessMetrics {
                input_last_frame_age_ms: self
                    .ingest
                    .last_frame_ms()
                    .map(|at| now.saturating_sub(at)),
                encoded_last_packet_age_ms: self.encoded_age_ms(),
                contingency_slate_active: air == OnAir::Slate,
                contingency_freeze_active: air == OnAir::Freeze,
                ingest_sessions_total: self.ingest.sessions(),
                ingest_frames_dropped_total: self.program.feed.dropped_frames(),
                ingest_audio_late_total: self.program.feed.late_audio_blocks(),
                audio_encoder_drops_total: self.program.dropped_audio(),
                audio_clipped_samples_total: self.program.clipped_samples(),
                process_open_fds: open_fds,
                process_rss_bytes: rss_bytes,
            },
            input_sync: self
                .program
                .feed
                .sync
                .status(lock(&self.sync_alarm).level()),
            destinations: self.destinations.iter().map(|d| d.inlet.status()).collect(),
            audio_peak_dbfs: self.program.audio_peak_dbfs(),
            audio_mapping: AudioMappingStatus::new(
                self.mapping_store.storage(),
                &lock(&self.audio_mapping),
            ),
            recovery: RecoveryStatus {
                on_restart: self.config.on_restart,
                stops: self.stop_store.storage(),
                previous_run: self.previous_run.clone(),
            },
            input_srt: self.ingest.srt_link(),
            alarms: lock(&self.alarms).active(),
        }
    }

    /// Queue startup for destinations allowed by restart policy and saved stops.
    /// Success includes waiting for an operator and does not confirm connections.
    pub fn go_on_air(&self) -> Result<(), CoreError> {
        if self.config.on_restart == RestartPolicy::StayOffAir {
            log_event(Level::Warn, "waiting_for_operator", json!({}));
            return Ok(());
        }
        let ids = self.destinations.iter().map(|d| d.inlet.status().id);
        let (held, wanted): (Vec<_>, Vec<_>) = ids.partition(|id| self.stop_store.is_stopped(id));
        if !held.is_empty() {
            log_event(
                Level::Warn,
                "still_stopped",
                json!({ "destinations": held }),
            );
        }
        // Nothing to start is no decision of the operator: a damaged file must stay as it is.
        if !wanted.is_empty() {
            self.command_destinations(&wanted, DestinationAction::Start)?;
        }
        Ok(())
    }

    /// Accept a command on the API worker or return a validation, queue or shutdown error.
    /// Destination actions and disk writes can still be pending on success.
    pub fn execute(&self, command: EngineCommand) -> Result<(), CoreError> {
        log_event(Level::Info, "command", json!({ "request": command }));
        // Accepted now, a stop could miss the disk, and the next run would undo it.
        if self.shutdown.load(Ordering::Relaxed) {
            return Err(CoreError::ShuttingDown);
        }
        match command {
            EngineCommand::Start => self.command_all(DestinationAction::Start)?,
            EngineCommand::Stop => self.command_all(DestinationAction::Stop)?,
            EngineCommand::SetContingency { mode } => self.program.feed.set_contingency_mode(mode),
            EngineCommand::SetDelays { delays } => {
                validate_delays(delays)?;
                let fanout = lock(&self.fanout);
                fanout
                    .try_send(FanoutInput::SetDelays(delays))
                    .map_err(|_| CoreError::invalid_field("delays", "distribution unavailable"))?;
                *lock(&self.delays) = delays;
            }
            EngineCommand::SetOutputBuffer { output_buffer } => {
                output_buffer.validate()?;
                let fanout = lock(&self.fanout);
                // Shown here and not in the fan-out, so that the answer already has it, and under
                // the lock, so that two commands at once end with the same setting on both sides.
                fanout
                    .try_send(FanoutInput::SetOutputBuffer(output_buffer))
                    .map_err(|_| {
                        CoreError::invalid_field("output_buffer", "distribution unavailable")
                    })?;
                self.output_meter.show(output_buffer);
            }
            EngineCommand::SetGain { update } => {
                let mut mapping = lock(&self.audio_mapping);
                // Queue persistence first so a refused change cannot reach the mixer.
                let next = mapping.with_gain(&update)?;
                self.mapping_store.save(&next)?;
                *mapping = next;
                self.program.apply_gain(&update);
            }
            EngineCommand::SetAudioMapping { update } => {
                let mut mapping = lock(&self.audio_mapping);
                let next = mapping.updated(&update)?;
                self.mapping_store.save(&next)?;
                *mapping = next;
                let is_changed = |id: &str| update.destinations.iter().any(|d| d.id == id);
                self.program
                    .apply_mapping(&mapping, update.ramp_ms, is_changed);
            }
            EngineCommand::ResetAudioMapping => {
                let mut mapping = lock(&self.audio_mapping);
                let configured = self.mapping_store.configured();
                self.mapping_store.save(configured)?;
                mapping.clone_from(configured);
                self.program
                    .apply_mapping(&mapping, DEFAULT_RAMP_MS, |_| true);
            }
            EngineCommand::Destination { id, action } => {
                if !self.destinations.iter().any(|d| d.inlet.status().id == id) {
                    return Err(CoreError::invalid_field(
                        "destination",
                        format!("unknown '{id}'"),
                    ));
                }
                self.command_destinations(&[id], action)?;
            }
        }
        Ok(())
    }

    fn command_all(&self, action: DestinationAction) -> Result<(), CoreError> {
        let ids: Vec<String> = self
            .destinations
            .iter()
            .map(|d| d.inlet.status().id)
            .collect();
        self.command_destinations(&ids, action)
    }

    fn command_destinations(
        &self,
        ids: &[String],
        action: DestinationAction,
    ) -> Result<(), CoreError> {
        let send = || {
            let targets = self.destinations.iter();
            for target in targets.filter(|d| ids.contains(&d.inlet.status().id)) {
                let _ = target.commands.send(DestinationCommand::Action(action));
            }
        };
        let is_stopped = match action {
            DestinationAction::Start => false,
            DestinationAction::Stop => true,
            // Neither puts a stopped destination on air nor takes one off.
            DestinationAction::Reconnect => {
                send();
                return Ok(());
            }
        };
        self.stop_store
            .record(ids.iter().map(String::as_str), is_stopped, send)
    }

    /// Refuses commands from now on: one accepted while the process ends could miss the disk.
    pub fn refuse_commands(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }

    /// Request shutdown and report whether the workers finished within the grace check.
    /// Stopping the program pipeline afterwards can still block. The main thread
    /// uses a watchdog because a normal exit could race a stuck library thread.
    pub fn stop(&self, grace: Duration) -> bool {
        self.refuse_commands();
        for destination in &self.destinations {
            let _ = destination.commands.send(DestinationCommand::Shutdown);
        }
        let savers = [self.mapping_store.close(), self.stop_store.close()];
        let worker = lock(&self.fanout_thread).take();
        let _ = lock(&self.fanout).try_send(FanoutInput::Shutdown);
        let has_finished = || {
            self.has_finished()
                && worker.as_ref().is_none_or(|t| t.is_finished())
                && savers.iter().flatten().all(|thread| thread.is_finished())
        };
        let deadline = std::time::Instant::now() + grace;
        while !has_finished() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let is_complete = has_finished();
        if !is_complete {
            let grace_ms = grace.as_millis() as u64;
            log_event(
                Level::Warn,
                "shutdown_incomplete",
                json!({ "grace_ms": grace_ms }),
            );
        }
        // Only join a finished worker; a stuck C library thread must not block stop() before the watchdog exits.
        if let Some(worker) = worker.filter(|w| w.is_finished()) {
            if worker.join().is_err() {
                log_event(Level::Error, "fanout_panic", json!({}));
            }
        }
        self.program.stop();
        is_complete
    }

    fn has_finished(&self) -> bool {
        self.ingest_thread.is_finished() && self.destinations.iter().all(|d| d.thread.is_finished())
    }
}

fn stalled(now: u64, last: i64) -> bool {
    u64::try_from(last).map_or(now > ENCODER_START_GRACE_MS, |at| {
        now.saturating_sub(at) > ENCODER_STALL_MS
    })
}

fn log_alarm(change: AlarmChange) {
    match change {
        AlarmChange::Raised(alarm) => {
            let level = match alarm.severity {
                Severity::Warning => Level::Warn,
                Severity::Critical => Level::Error,
            };
            log_event(level, "alarm_raised", json!(alarm));
        }
        AlarmChange::Cleared { alarm, duration_ms } => {
            let mut details = json!(alarm);
            details["duration_ms"] = json!(duration_ms);
            log_event(Level::Info, "alarm_cleared", details);
        }
    }
}

fn frame_ns(rate: FrameRate) -> i64 {
    i64::from(rate.den) * 1_000_000_000 / i64::from(rate.num).max(1)
}

/// Budget from decoding time (DTS) to encoder output. Reordered pictures can
/// need decoding before their presentation time (PTS).
fn readiness_ms(reserve_ms: u32, program_rate: FrameRate, profiles: &[&VideoProfile]) -> u32 {
    // One block to mix, one held by the encoder, and one for priming (64 ms + 1 ms = 65 ms at 48 kHz).
    const AUDIO_MS: u32 = 3 * 1_000 * AAC_FRAME_SAMPLES / CANONICAL_AUDIO_SAMPLE_RATE_HZ + 1;
    let video_ms = |profile: &&VideoProfile| {
        // One B-frame span for reordering, one for DTS-to-PTS offset, plus lookahead.
        let held_frames = 2 * i64::from(profile.bframes) + i64::from(profile.lookahead);
        // One frame to compose, plus videorate holdback. Example (59.94p, bframes=2, lookahead=0): (2 + 4) frames = 101 ms.
        let program_frames = if profile.fps == program_rate { 2 } else { 3 };
        let held_ns = program_frames * frame_ns(program_rate) + held_frames * frame_ns(profile.fps);
        held_ns.div_euclid(1_000_000) as u32 + 1
    };
    reserve_ms + profiles.iter().map(video_ms).fold(AUDIO_MS, u32::max)
}

/// Profiles actually referenced by a destination, in stable order.
fn used_profiles(cfg: &ProgramConfig) -> Vec<(&str, &VideoProfile)> {
    cfg.video_profiles
        .iter()
        .filter(|(name, _)| cfg.destinations.iter().any(|d| &d.video_profile == *name))
        .map(|(name, profile)| (name.as_str(), profile))
        .collect()
}

/// `None` asks the encoders of every video stream.
fn keyframe_requester(
    program: &Arc<ProgramPipeline>,
    video: Option<StreamKey>,
) -> Box<dyn Fn() + Send> {
    // Weak reference so destination and fan-out threads do not keep the program pipeline alive.
    let program = Arc::downgrade(program);
    let profile = video.and_then(|stream| match stream {
        StreamKey::Video(index) => Some(index),
        StreamKey::Audio(_) => None,
    });
    Box::new(move || {
        if let Some(program) = program.upgrade() {
            program.request_keyframe(profile);
        }
    })
}

fn plan_destinations(
    cfg: &ProgramConfig,
    profiles: &[(&str, &VideoProfile)],
    lookup: EnvLookup,
) -> Result<(Vec<DestinationSpec>, Vec<TrackSpec>)> {
    let mut specs = Vec::with_capacity(cfg.destinations.len());
    let mut tracks = Vec::new();
    for dest in &cfg.destinations {
        let endpoint = settings::destination_endpoint(dest, lookup)
            .with_context(|| format!("destination '{}'", dest.id))?;
        let profile = profiles
            .iter()
            .position(|(name, _)| *name == dest.video_profile)
            .context("validated profile reference")?;
        // Each destination numbers its own tracks from zero. Fan-out needs one unique
        // key per encoder across all destinations.
        let mut audio = Vec::new();
        for (track_index, mix) in cfg.destination_tracks(dest).into_iter().enumerate() {
            audio.push(StreamKey::Audio(tracks.len()));
            tracks.push(TrackSpec {
                destination_id: dest.id.clone(),
                track_index,
                bitrate_kbps: mix.bitrate_kbps,
            });
        }
        specs.push(DestinationSpec {
            id: dest.id.clone(),
            protocol: dest.protocol,
            endpoint,
            video: StreamKey::Video(profile),
            audio,
            codec: profiles[profile].1.codec,
            transport_bitrate_kbps: dest.transport_bitrate_kbps,
            reconnect: dest.reconnect.unwrap_or_default(),
        });
    }
    Ok((specs, tracks))
}

/// Open descriptors and resident memory from procfs; zero where procfs is absent.
fn process_usage() -> (u64, u64) {
    // SAFETY: only reads a constant of the system.
    let page_bytes = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(4096);
    let fds = std::fs::read_dir(Path::new("/proc/self/fd")).map_or(0, |dir| dir.count() as u64);
    let rss_pages = std::fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|raw| raw.split_whitespace().nth(1)?.parse::<u64>().ok())
        .unwrap_or(0);
    (fds, rss_pages * page_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_startup_and_running_deadlines_independently() {
        assert!(!stalled(10000, -1));
        assert!(stalled(16000, -1));
        assert!(stalled(10000, 1000));
        assert!(!stalled(10000, 9000));
    }

    #[test]
    fn waits_for_reordered_frames_and_for_the_sound() {
        let yaml = include_str!("../../../config/examples/program-example.yaml");
        let cfg = ProgramConfig::from_yaml_str(yaml).expect("valid example");
        let mut profile = cfg.video_profiles.values().next().expect("profile").clone();
        let cases = [
            (FrameRate::new(60_000, 1001), 0, 0, 215),
            (FrameRate::new(25, 1), 0, 0, 215),
            (FrameRate::new(60_000, 1001), 2, 0, 251),
            (FrameRate::new(25, 1), 2, 10, 761),
        ];
        for (fps, bframes, lookahead, expected) in cases {
            (profile.fps, profile.bframes, profile.lookahead) = (fps, bframes, lookahead);
            let actual = readiness_ms(150, FrameRate::new(60_000, 1001), &[&profile]);
            assert_eq!(actual, expected, "{fps:?} {bframes}");
        }
    }
}
