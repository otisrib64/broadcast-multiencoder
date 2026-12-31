//! Each program has up to 64 independent mono channels. A stereo track mixes
//! some of those channels into the left speaker and some into the right.
//! The engine checks live edits here before saving and applying them.

use serde::{Deserialize, Serialize};

use crate::config::{AudioTrackMix, ChannelContribution, ProgramConfig};
use crate::contracts::{validate_gain_db, validate_ramp_ms, AudioGainMatrix};
use crate::error::CoreError;

/// Time in ms to ease into a reset or a replacement mix when no time is given.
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
    /// Track order and count follow the running encoders.
    pub tracks: Vec<TrackMapping>,
}

/// Replaces the whole mapping of each destination listed; the others keep theirs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioMappingUpdate {
    /// Non-empty list of destinations to replace, each appearing at most once.
    pub destinations: Vec<DestinationMapping>,
    /// Time to move from the old levels to the new ones, 0 to 5,000 ms. Defaults to 20.
    #[serde(default = "default_ramp_ms")]
    pub ramp_ms: u32,
    /// Refuse the update unless the current mapping still has this revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_revision: Option<String>,
}

fn default_ramp_ms() -> u32 {
    DEFAULT_RAMP_MS
}

/// Disk state for either the audio mix or the list of stopped destinations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MappingStorage {
    /// The engine runs without a state directory (`BME_STATE_DIR` unset or empty).
    Disabled,
    /// Waiting for a background write to finish.
    Saving,
    /// The latest snapshot has been atomically written to disk.
    Saved,
    /// The last write failed, or an existing state file could not be read at startup.
    Failed,
}

/// Current mix and whether it was saved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioMappingStatus {
    pub storage: MappingStorage,
    /// Changes whenever a channel or gain does. Older engines leave it empty.
    #[serde(default)]
    pub revision: String,
    /// Current mapping of every destination in configuration order.
    pub destinations: Vec<DestinationMapping>,
}

impl AudioMappingStatus {
    pub fn new(storage: MappingStorage, mapping: &AudioMapping) -> Self {
        Self {
            storage,
            revision: mapping.revision(),
            destinations: mapping.destinations.clone(),
        }
    }
}

/// All destination mixes for one program.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioMapping {
    channels: u16,
    destinations: Vec<DestinationMapping>,
}

/// Repeated channels combine by adding signal amplitudes, not decibels.
fn merge_repeated(side: &[ChannelContribution]) -> Vec<ChannelContribution> {
    let mut merged: Vec<ChannelContribution> = Vec::with_capacity(side.len());
    for next in side {
        match merged.iter_mut().find(|c| c.channel == next.channel) {
            Some(first) => {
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
    /// Combine repeated channels on each side when loading YAML. Live edits reject repeats.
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

    /// Comes from the content, so the same mapping keeps its revision after a restart.
    /// FNV-1a: it tells edits apart and protects against nothing else.
    pub fn revision(&self) -> String {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        let mut add = |bytes: &[u8]| {
            for byte in bytes {
                hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
            }
        };
        for destination in &self.destinations {
            add(destination.id.as_bytes());
            for side in destination.tracks.iter().flat_map(|t| [&t.left, &t.right]) {
                // The length keeps a channel that changes side from looking the same.
                add(&side.len().to_le_bytes());
                for contribution in side {
                    add(&contribution.channel.to_le_bytes());
                    add(&contribution.gain_db.to_le_bytes());
                }
            }
        }
        format!("{hash:016x}")
    }

    /// The mapping after `update`, or why the update cannot be applied as a whole.
    pub fn updated(&self, update: &AudioMappingUpdate) -> Result<Self, CoreError> {
        validate_ramp_ms(update.ramp_ms)?;
        let is_current = |wanted: &String| *wanted == self.revision();
        if !update.if_revision.as_ref().is_none_or(is_current) {
            return Err(CoreError::MappingChanged);
        }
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

    /// Muting removes the channel from this side. The supplied gain must still be valid.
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
            if_revision: None,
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
    fn refuses_an_edit_of_a_mapping_that_changed_meanwhile() {
        let before = mapping();
        let id = discrete_id(&before);
        let edit = |base: &AudioMapping| AudioMappingUpdate {
            if_revision: Some(base.revision()),
            ..update(vec![reversed(&id)])
        };
        let after = before.updated(&edit(&before)).unwrap();
        assert_ne!(after.revision(), before.revision());
        assert_eq!(
            after.updated(&edit(&before)),
            Err(CoreError::MappingChanged)
        );
        assert!(after.updated(&edit(&after)).is_ok());
        assert_eq!(mapping().revision(), before.revision());
    }

    #[test]
    fn gives_another_revision_when_a_channel_changes_side() {
        let mut mapping = mapping();
        let id = discrete_id(&mapping);
        let mut one_sided = reversed(&id);
        let mut revision_of = |left: Vec<ChannelContribution>, right| {
            one_sided.tracks[0] = TrackMapping { left, right };
            mapping.replace(&one_sided).unwrap();
            mapping.revision()
        };
        let left = revision_of(vec![cell(1)], vec![]);
        assert_ne!(left, revision_of(vec![], vec![cell(1)]));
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
