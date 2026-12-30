//! Which discrete program channels feed each stereo output track, for every destination.
//!
//! A discrete channel is one independent mono audio channel (`1..=64`) on the 48 kHz
//! internal bus. Each destination carries one or more stereo tracks mixed from those
//! channels. `bme-engine` validates live updates with this module before persisting
//! them via `MappingStore` and ramping mixer gains without clicks.

use serde::{Deserialize, Serialize};

use crate::config::{AudioTrackMix, ChannelContribution, ProgramConfig};
use crate::contracts::{validate_gain_db, validate_ramp_ms, AudioGainMatrix};
use crate::error::CoreError;

/// Default gain-ramp (ms) for `ResetAudioMapping` and omitted `AudioMappingUpdate.ramp_ms`.
pub const DEFAULT_RAMP_MS: u32 = 20;

/// Channels mixed into the two positions of one stereo track, as in the YAML `tracks`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackMapping {
    #[serde(rename = "L")]
    pub left: Vec<ChannelContribution>,
    #[serde(rename = "R")]
    pub right: Vec<ChannelContribution>,
}

/// Complete audio track mapping for one destination.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DestinationMapping {
    pub id: String,
    /// Stereo tracks in configured order; length is fixed while encoders are running.
    pub tracks: Vec<TrackMapping>,
}

/// Replaces the whole mapping of each destination listed; the others keep theirs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioMappingUpdate {
    /// Non-empty list of destinations to replace, each appearing at most once.
    pub destinations: Vec<DestinationMapping>,
    /// Linear crossfade duration in ms (`0..=MAX_RAMP_MS`); defaults to `DEFAULT_RAMP_MS` (20 ms).
    #[serde(default = "default_ramp_ms")]
    pub ramp_ms: u32,
}

fn default_ramp_ms() -> u32 {
    DEFAULT_RAMP_MS
}

/// Whether persisted state would survive a restart.
///
/// Reused for both live audio mappings (`AudioMappingStatus.storage`, via `MappingStore`)
/// and stopped destinations (`RecoveryStatus.stops`, via `StopStore`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MappingStorage {
    /// The engine runs without a state directory (`BME_STATE_DIR` unset or empty).
    Disabled,
    /// A snapshot is queued or being written on the background state-writer thread.
    Saving,
    /// The latest snapshot has been atomically written to disk.
    Saved,
    /// The last write failed, or an existing state file could not be read at startup.
    Failed,
}

/// Persistence state and current live audio mappings reported in `EngineStatus`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioMappingStatus {
    /// Disk persistence status for the audio mapping file.
    pub storage: MappingStorage,
    /// Current mapping of every destination in configuration order.
    pub destinations: Vec<DestinationMapping>,
}

/// The mapping of a whole program. Always valid for the configuration it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioMapping {
    channels: u16,
    destinations: Vec<DestinationMapping>,
}

/// The YAML may name a channel twice on one side, and both gains add up.
fn merge_repeated(side: &[ChannelContribution]) -> Vec<ChannelContribution> {
    let mut merged: Vec<ChannelContribution> = Vec::with_capacity(side.len());
    for next in side {
        match merged.iter_mut().find(|c| c.channel == next.channel) {
            Some(first) => {
                // Convert dB to linear amplitude to add gains, then convert back to dB.
                let sum = 10f64.powf(first.gain_db / 20.0) + 10f64.powf(next.gain_db / 20.0);
                first.gain_db = 20.0 * sum.log10();
            }
            None => merged.push(next.clone()),
        }
    }
    merged
}

impl From<&AudioTrackMix> for TrackMapping {
    fn from(mix: &AudioTrackMix) -> Self {
        Self {
            left: merge_repeated(&mix.left),
            right: merge_repeated(&mix.right),
        }
    }
}

fn validate_side(side: &[ChannelContribution], channels: u16) -> Result<(), CoreError> {
    for (index, contribution) in side.iter().enumerate() {
        let channel = contribution.channel;
        if !(1..=channels).contains(&channel) {
            return Err(CoreError::InvalidChannelNumber {
                channel,
                max: channels,
            });
        }
        validate_gain_db("gain_db", contribution.gain_db)?;
        if side[..index].iter().any(|c| c.channel == channel) {
            return Err(CoreError::invalid_field(
                "tracks",
                format!("channel {channel} appears twice on the same side"),
            ));
        }
    }
    Ok(())
}

impl AudioMapping {
    /// Builds the initial live mapping from `cfg`. Sums duplicate channels via `merge_repeated`
    /// (unlike API updates via `replace`, which reject duplicates).
    pub fn from_config(cfg: &ProgramConfig) -> Self {
        let destinations = cfg
            .destinations
            .iter()
            .map(|dest| DestinationMapping {
                id: dest.id.clone(),
                tracks: cfg
                    .destination_tracks(dest)
                    .iter()
                    .map(TrackMapping::from)
                    .collect(),
            })
            .collect();
        Self {
            channels: cfg.declared_channel_count(),
            destinations,
        }
    }

    pub fn destinations(&self) -> &[DestinationMapping] {
        &self.destinations
    }

    /// Every track of every destination, in configuration order.
    pub fn tracks(&self) -> impl Iterator<Item = &TrackMapping> {
        self.destinations.iter().flat_map(|d| &d.tracks)
    }

    /// The mapping after `update`, or why the update cannot be applied as a whole.
    pub fn updated(&self, update: &AudioMappingUpdate) -> Result<Self, CoreError> {
        validate_ramp_ms(update.ramp_ms)?;
        if update.destinations.is_empty() {
            return Err(CoreError::invalid_field("destinations", "empty"));
        }
        let mut next = self.clone();
        for (index, wanted) in update.destinations.iter().enumerate() {
            let earlier = &update.destinations[..index];
            if earlier.iter().any(|d| d.id == wanted.id) {
                return Err(CoreError::invalid_field(
                    "destinations",
                    format!("'{}' appears twice", wanted.id),
                ));
            }
            next.replace(wanted)?;
        }
        Ok(next)
    }

    /// Replaces one destination, whose track count is fixed by the running encoders.
    pub fn replace(&mut self, wanted: &DestinationMapping) -> Result<(), CoreError> {
        let channels = self.channels;
        let current = self.destination_mut(&wanted.id)?;
        let (running, got) = (current.tracks.len(), wanted.tracks.len());
        if running != got {
            return Err(CoreError::invalid_field(
                "tracks",
                format!("'{}' has {running} tracks, got {got}", wanted.id),
            ));
        }
        for track in &wanted.tracks {
            validate_side(&track.left, channels)?;
            validate_side(&track.right, channels)?;
        }
        current.tracks.clone_from(&wanted.tracks);
        Ok(())
    }

    /// The mapping after changing one gain. A muted channel leaves the mapping.
    ///
    /// `gain_db` is validated even when `muted` is `true`, and has no lower bound.
    pub fn with_gain(&self, update: &AudioGainMatrix) -> Result<Self, CoreError> {
        update.validate()?;
        if update.input_channel > self.channels {
            return Err(CoreError::InvalidChannelNumber {
                channel: update.input_channel,
                max: self.channels,
            });
        }
        let mut next = self.clone();
        let destination = next.destination_mut(&update.destination_id)?;
        let Some(track) = destination.tracks.get_mut(update.track) else {
            return Err(CoreError::invalid_field(
                "track",
                format!("no track {} in '{}'", update.track, update.destination_id),
            ));
        };
        let side = if update.output_channel == 1 {
            &mut track.left
        } else {
            &mut track.right
        };
        let found = side.iter().position(|c| c.channel == update.input_channel);
        match (found, update.muted) {
            (Some(index), true) => {
                side.remove(index);
            }
            (Some(index), false) => side[index].gain_db = update.gain_db,
            (None, true) => {}
            (None, false) => side.push(ChannelContribution {
                channel: update.input_channel,
                gain_db: update.gain_db,
            }),
        }
        Ok(next)
    }

    fn destination_mut(&mut self, id: &str) -> Result<&mut DestinationMapping, CoreError> {
        self.destinations
            .iter_mut()
            .find(|d| d.id == id)
            .ok_or_else(|| CoreError::invalid_field("destination", format!("unknown '{id}'")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mapping() -> AudioMapping {
        let yaml = include_str!("../../../config/examples/program-4x-8ch-cbr.yaml");
        AudioMapping::from_config(&ProgramConfig::from_yaml_str(yaml).expect("valid example"))
    }

    /// The destination that carries the eight channels in four pairs.
    fn discrete_id(mapping: &AudioMapping) -> String {
        let found = mapping.destinations().iter().find(|d| d.tracks.len() == 4);
        found.expect("discrete destination").id.clone()
    }

    fn cell(channel: u16) -> ChannelContribution {
        ChannelContribution {
            channel,
            gain_db: 0.0,
        }
    }

    fn reversed(id: &str) -> DestinationMapping {
        let pair = |n: u16| TrackMapping {
            left: vec![cell(8 - 2 * n)],
            right: vec![cell(7 - 2 * n)],
        };
        DestinationMapping {
            id: id.into(),
            tracks: (0..4).map(pair).collect(),
        }
    }

    fn update(destinations: Vec<DestinationMapping>) -> AudioMappingUpdate {
        AudioMappingUpdate {
            destinations,
            ramp_ms: 20,
        }
    }

    #[test]
    fn sends_any_channel_to_any_position_and_leaves_other_destinations_alone() {
        let before = mapping();
        let id = discrete_id(&before);
        let after = before.updated(&update(vec![reversed(&id)])).unwrap();
        for (old, new) in before.destinations().iter().zip(after.destinations()) {
            let expected = if new.id == id {
                reversed(&id)
            } else {
                old.clone()
            };
            assert_eq!(*new, expected);
        }
    }

    #[test]
    fn refuses_an_invalid_update_as_a_whole() {
        let mapping = mapping();
        let id = discrete_id(&mapping);
        let last_left = |cells: Vec<ChannelContribution>| {
            let mut destination = reversed(&id);
            destination.tracks[3].left = cells;
            vec![destination]
        };
        let mut short = reversed(&id);
        short.tracks.pop();
        let mut loud = cell(1);
        loud.gain_db = 60.0;
        let cases = [
            vec![],
            vec![reversed("nope")],
            vec![reversed(&id), reversed(&id)],
            vec![short],
            last_left(vec![cell(9)]),
            last_left(vec![cell(0)]),
            last_left(vec![cell(1), cell(1)]),
            last_left(vec![loud]),
        ];
        for destinations in cases {
            let update = update(destinations);
            assert!(mapping.updated(&update).is_err(), "{update:?}");
        }
        let too_slow = AudioMappingUpdate {
            ramp_ms: 60_000,
            ..update(vec![reversed(&id)])
        };
        assert!(mapping.updated(&too_slow).is_err());
    }

    #[test]
    fn requires_both_sides_so_a_forgotten_one_never_goes_silent() {
        let parse = |track| {
            let body = json!({ "destinations": [{ "id": "a", "tracks": [track] }] });
            serde_json::from_value::<AudioMappingUpdate>(body)
        };
        assert!(parse(json!({ "L": [{ "channel": 8, "gain_db": 0 }], "R": [] })).is_ok());
        assert!(parse(json!({ "L": [] })).is_err());
        assert!(parse(json!({ "l": [], "R": [] })).is_err());
    }

    #[test]
    fn follows_single_gain_changes() {
        let mapping = mapping();
        let id = discrete_id(&mapping);
        let gain = |track, gain_db, muted| AudioGainMatrix {
            destination_id: id.clone(),
            track,
            input_channel: 8,
            output_channel: 1,
            gain_db,
            muted,
            ramp_ms: 0,
        };
        let added = mapping.with_gain(&gain(0, -6.0, false)).unwrap();
        let destination = added.destinations().iter().find(|d| d.id == id).unwrap();
        let left = &destination.tracks[0].left;
        assert_eq!((left.len(), left[1].gain_db), (2, -6.0));
        assert_eq!(added.with_gain(&gain(0, 0.0, true)).unwrap(), mapping);
        assert!(mapping.with_gain(&gain(9, 0.0, false)).is_err());
    }

    #[test]
    fn adds_up_a_channel_repeated_in_the_yaml() {
        let merged = merge_repeated(&[cell(1), cell(2), cell(1)]);
        assert_eq!(merged.len(), 2);
        assert!((merged[0].gain_db - 6.0206).abs() < 1e-4);
    }
}
