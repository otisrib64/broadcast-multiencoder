//! Split the incoming SRT transport stream into decoder branches.
//! A packet identifier (PID) tells the demuxer which stream a packet belongs to.
//! We number audio tracks by ascending PID in the program map (PMT).
//! A program clock reference (PCR) samples the sender clock.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use bme_service::{log_event, Level};
use gstreamer as gst;
use gstreamer::prelude::*;
use serde_json::json;

use super::color::normalize_color;
use super::direct::bypass_conversion;
use super::{Ingest, PictureReceiver, SRT_SOURCE};
use crate::input::input_clock::InputClock;
use crate::input::psi::ProgramMapReader;
use crate::input::stamp_guard::StampGuard;
use crate::program::card::{is_on_card, on_card};
use crate::program::pipeline::lock;
use crate::settings::Endpoint;

/// Longest time from the timestamp to the decoded frame, measured at 1080i with three B-frames.
const DECODING_MS: u32 = 70;
const MIN_LATE_LIMIT_MS: u32 = 30;
/// Two seconds of 128 Mbit/s: the bound for units without a time, which `max-size-time` ignores.
const MAX_CODED_QUEUE_BYTES: u32 = 32 * 1024 * 1024;
/// Preference order: hardware NVDEC first, then CPU decoders.
const VIDEO_DECODERS: [&str; 3] = ["nvh264dec", "avdec_h264", "openh264dec"];
const HEVC_DECODERS: [&str; 2] = ["nvh265dec", "avdec_h265"];

impl Ingest {
    /// Create the SRT pipeline on the ingest thread. Decoder branches follow on
    /// streaming threads as the demuxer exposes each stream.
    pub(super) fn build_session(self: &Arc<Self>, peer: &Endpoint) -> Result<gst::Pipeline> {
        let pipeline = gst::Pipeline::with_name("ingest");
        self.clock.attach(&pipeline);
        if let Some(card) = &self.feed.card {
            card.attach(&pipeline);
        }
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
    /// one by one, and the clock. Replaces packet arrival times with the sender's even clock;
    /// the smoothed offset is added after demuxing in `remove_stray_stamps`.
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
        // Branch probes suppress end-of-stream events during map changes. Signal a real
        // disconnect here so the supervisor can still see it on the pipeline message bus.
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
            // Include a reset in this buffer’s jump count when an arrival time is available.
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
        // `tsdemux` names output pads `<kind>_<hex-pid>`.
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
            // LATM/LOAS AAC framing common in ISDB-T and DVB-T2 digital TV, which `avdec_aac` refuses.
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

    /// PTS tells when to present a unit and DTS when to decode it. Move both by the
    /// same clock correction. Strip implausible times so the decoder can infer them.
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
        // What needs converting does so in main memory. GPU decoders deliver there through the
        // raw caps below, unless the canvas is on the card.
        let upload = if is_on_card(&canvas) {
            "! cudaupload ! video/x-raw(memory:CUDAMemory)"
        } else {
            ""
        };
        let branch = gst::parse::bin_from_description(
            &format!(
                "{deinterlace} videoconvert name=convert ! videoscale \
                 ! capsfilter name=canvas ! videobalance name=range {upload} \
                 ! appsink name=out sync=false async=false"
            ),
            true,
        )?;
        let direct = Direct {
            canvas: canvas.clone(),
            receiver: self.receive_video(&branch)?,
        };
        decode_when_known(&coded, &branch, decoders, direct)?;
        let canvas = gst::Caps::builder("video/x-raw")
            .field("format", raster.get::<&str>("format")?)
            .field("width", raster.get::<i32>("width")?)
            .field("height", raster.get::<i32>("height")?)
            .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
            .build();
        normalize_color(&branch, canvas)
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
}

/// Includes the pad pointer so a replacement branch stays distinct while an old one tears down asynchronously.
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

/// Use the first decoder that advertises this format. Hardware support can vary
/// with the color sampling and bit depth even for the same codec.
fn pick_decoder(decoders: &[&str], coded: &gst::CapsRef) -> Option<gst::ElementFactory> {
    decoders
        .iter()
        .filter_map(|name| gst::ElementFactory::find(name))
        .find(|factory| factory.can_sink_any_caps(coded))
}

/// Where pictures go that need no conversion.
struct Direct {
    canvas: gst::Caps,
    receiver: Arc<PictureReceiver>,
}

/// Links `coded` to `decoded` through a decoder once the parser reports stream caps,
/// because supported chroma subsampling and bit depth vary by decoder.
fn decode_when_known(
    coded: &gst::Bin,
    decoded: &gst::Bin,
    decoders: &'static [&'static str],
    direct: Direct,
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
        if let Err(err) = plug_decoder(&coded, output, &decoded, decoders, &caps, &direct) {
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
    direct: &Direct,
) -> Result<()> {
    let factory = pick_decoder(decoders, caps)
        .with_context(|| format!("none of {decoders:?} takes this stream"))?;
    let decoder = factory.create().build()?;
    let mut added = vec![decoder.clone()];
    if is_on_card(&direct.canvas) && factory.can_src_any_caps(&on_card(&any_picture())) {
        // For the pictures that need converting after all.
        added.push(gst::ElementFactory::make("cudadownload").build()?);
    }
    coded.add_many(&added)?;
    let result = (|| -> Result<()> {
        if added.len() > 1 {
            bypass_conversion(&decoder, &direct.canvas, direct.receiver.clone())?;
        }
        gst::Element::link_many(&added)?;
        added[added.len() - 1].link(decoded)?;
        output.link(&decoder.static_pad("sink").context("decoder sink pad")?)?;
        for element in added.iter().rev() {
            element.sync_state_with_parent()?;
        }
        Ok(())
    })();
    if result.is_err() {
        coded.remove_many(&added)?;
        // Pad probes run on streaming threads, where synchronous state teardown can deadlock.
        for element in &added {
            element.call_async(|element| {
                if element.set_state(gst::State::Null).is_err() {
                    gst::warning!(gst::CAT_DEFAULT, "Decoder cleanup failed");
                }
            });
        }
    }
    result
}

fn any_picture() -> gst::Caps {
    gst::Caps::new_empty_simple("video/x-raw")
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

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
}
