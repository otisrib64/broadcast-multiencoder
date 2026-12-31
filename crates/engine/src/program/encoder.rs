//! Turn each used profile into a video encoder after scaling and rate conversion.
//! A group of pictures (GOP) starts with a picture that can be decoded independently.
//! The video buffering verifier (VBV) models how much coded data a decoder can hold.

use anyhow::{anyhow, bail, Context, Result};
use bme_core::{RateControlMode, VideoCodec, VideoEncoder, VideoProfile};
use gstreamer as gst;
use gstreamer::prelude::*;
use serde_json::json;

const DEFAULT_VBV_MS: u32 = 1000;

/// Native raw input format of each backend, to avoid a conversion per frame.
pub fn preferred_raw_format(encoder: VideoEncoder) -> &'static str {
    match encoder {
        VideoEncoder::Nvenc => "NV12",
        VideoEncoder::X264 | VideoEncoder::Openh264 => "I420",
    }
}

fn candidates(encoder: VideoEncoder, codec: VideoCodec) -> &'static [&'static str] {
    match (encoder, codec) {
        (VideoEncoder::Nvenc, VideoCodec::H264) => &["nvcudah264enc", "nvh264enc"],
        (VideoEncoder::Nvenc, VideoCodec::H265) => &["nvcudah265enc", "nvh265enc"],
        (VideoEncoder::X264, VideoCodec::H264) => &["x264enc"],
        (VideoEncoder::Openh264, VideoCodec::H264) => &["openh264enc"],
        (VideoEncoder::Nvenc, VideoCodec::Av1) => &["nvav1enc"],
        (_, VideoCodec::H265 | VideoCodec::Av1) => &[],
    }
}

/// None leaves the codec profile unconstrained.
/// Left to choose, NVENC settles for constrained baseline or main, which look worse at the same rate.
pub fn required_profile(profile: &VideoProfile) -> Option<&'static str> {
    match (profile.encoder, profile.codec) {
        (VideoEncoder::Nvenc, VideoCodec::H264) => Some("high"),
        _ => None,
    }
}

/// Return the first registered factory for this pair, or an error listing the candidates.
pub fn find_factory(encoder: VideoEncoder, codec: VideoCodec) -> Result<&'static str> {
    let names = candidates(encoder, codec);
    names
        .iter()
        .find(|name| gst::ElementFactory::find(name).is_some())
        .copied()
        .ok_or_else(|| anyhow!("no {encoder:?} {codec:?} encoder available (tried {names:?})"))
}

/// List registered encoder and codec pairs without opening an encoding session.
pub fn available() -> Vec<serde_json::Value> {
    let encoders = [
        VideoEncoder::Nvenc,
        VideoEncoder::Openh264,
        VideoEncoder::X264,
    ];
    let codecs = [VideoCodec::H264, VideoCodec::H265, VideoCodec::Av1];
    let pairs = encoders
        .iter()
        .flat_map(|encoder| codecs.iter().map(move |codec| (*encoder, *codec)));
    pairs
        .filter(|(encoder, codec)| find_factory(*encoder, *codec).is_ok())
        .map(|(encoder, codec)| json!({ "encoder": encoder, "codec": codec }))
        .collect()
}

/// Setting a number out of range ends the process without a word, and the range differs between cards.
fn is_in_range(pspec: &gst::glib::ParamSpec, value: &str) -> bool {
    let range = pspec.downcast_ref::<gst::glib::ParamSpecUInt>();
    let number = value.parse::<u32>().ok();
    range
        .zip(number)
        .is_none_or(|(range, number)| (range.minimum()..=range.maximum()).contains(&number))
}

/// Sets the first property that exists; property names differ across encoder generations.
fn set_any(element: &gst::Element, names: &[&str], value: &str) -> Result<()> {
    let name = names
        .iter()
        .find(|name| element.find_property(name).is_some())
        .with_context(|| format!("{} has none of {names:?}", element.name()))?;
    let pspec = element.find_property(name).context("property vanished")?;
    gst::glib::Value::deserialize_with_pspec(value, &pspec)
        .ok()
        .filter(|_| is_in_range(&pspec, value))
        .with_context(|| format!("{}: '{value}' is invalid for {name}", element.name()))?;
    element.set_property_from_str(name, value);
    Ok(())
}

/// Create and configure one encoder before playback. `interlaced` applies only to
/// x264; NVENC and OpenH264 take progressive input. Unsupported settings can fail
/// here or during format negotiation when the pipeline starts.
pub fn build(profile: &VideoProfile, interlaced: bool) -> Result<gst::Element> {
    let factory = find_factory(profile.encoder, profile.codec)?;
    let element = gst::ElementFactory::make(factory)
        .build()
        .with_context(|| format!("create {factory}"))?;
    match profile.encoder {
        VideoEncoder::Nvenc => configure_nvenc(&element, profile)?,
        VideoEncoder::X264 => configure_x264(&element, profile, interlaced)?,
        VideoEncoder::Openh264 => configure_openh264(&element, profile)?,
    }
    Ok(element)
}

fn configure_nvenc(element: &gst::Element, profile: &VideoProfile) -> Result<()> {
    let vbv_ms = u64::from(profile.vbv_buffer_ms.unwrap_or(DEFAULT_VBV_MS));
    // NVENC takes bitrate in kbps and VBV size in kilobits, unlike x264's millisecond capacity.
    let vbv_kbits = u64::from(profile.bitrate_kbps) * vbv_ms / 1000;
    let tune = match profile.tune.as_str() {
        "hq" => "high-quality",
        "ll" => "low-latency",
        "ull" => "ultra-low-latency",
        other => other,
    };
    let rate_control = match profile.rate_control {
        RateControlMode::Cbr => "cbr",
        RateControlMode::Vbr => "vbr",
        RateControlMode::Cqp => "constqp",
    };
    set_any(element, &["preset"], &profile.preset)?;
    set_any(element, &["tune"], tune)?;
    set_any(element, &["rc-mode", "rate-control"], rate_control)?;
    set_any(element, &["bitrate"], &profile.bitrate_kbps.to_string())?;
    set_any(element, &["vbv-buffer-size"], &vbv_kbits.to_string())?;
    set_any(element, &["gop-size"], &profile.gop_frames.to_string())?;
    set_any(
        element,
        &["b-frames", "bframes"],
        &profile.bframes.to_string(),
    )?;
    if profile.lookahead > 0 {
        set_any(element, &["rc-lookahead"], &profile.lookahead.to_string())?;
    }
    Ok(())
}

fn configure_x264(element: &gst::Element, profile: &VideoProfile, interlaced: bool) -> Result<()> {
    if profile.rate_control != RateControlMode::Cbr {
        bail!("x264 is supported in CBR only");
    }
    // x264enc takes bitrate in kbps and VBV capacity in ms.
    element.set_property("bitrate", profile.bitrate_kbps);
    element.set_property(
        "vbv-buf-capacity",
        profile.vbv_buffer_ms.unwrap_or(DEFAULT_VBV_MS),
    );
    element.set_property("key-int-max", profile.gop_frames);
    element.set_property("bframes", u32::from(profile.bframes));
    element.set_property("rc-lookahead", i32::from(profile.lookahead));
    element.set_property("interlaced", interlaced);
    // Threads that work on whole frames hold several of them back, which no other encoder here does.
    element.set_property("sliced-threads", true);
    element.set_property_from_str("speed-preset", "superfast");
    // Disable scene-cut keyframes to keep GOP cadence steady; force-cfr holds frame timing.
    element.set_property_from_str("option-string", "scenecut=0:force-cfr=1");
    // Signal CBR buffering parameters (HRD, Hypothetical Reference Decoder) and pad to constant rate.
    element.set_property_from_str("nal-hrd", "cbr");
    Ok(())
}

fn configure_openh264(element: &gst::Element, profile: &VideoProfile) -> Result<()> {
    if profile.bframes > 0 {
        bail!("openh264 cannot encode B-frames: set bframes: 0");
    }
    // openh264enc takes bitrate in bits per second and ignores vbv_buffer_ms.
    element.set_property("bitrate", profile.bitrate_kbps * 1000);
    element.set_property("gop-size", profile.gop_frames);
    element.set_property("multi-thread", 0u32);
    element.set_property("scene-change-detection", false);
    element.set_property_from_str("rate-control", "bitrate");
    element.set_property_from_str("complexity", "low");
    Ok(())
}
