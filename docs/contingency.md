# Contingency: when the input fails

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/input-loss-dark.svg">
  <img src="images/input-loss-light.svg" alt="The camera is unplugged for four seconds. Three destinations go from live to slate to live and never stop.">
</picture>

- **Confirmed input loss** (no new frame for `failover_confirm_ms`) → freeze the selected picture. Set `freeze: null` for the slate shown above. Resolution, frame rate, and timestamps continue unchanged.
- **Slate recovery** when frames arrive without gaps for `recovery_confirm_ms`. The window starts with a fresh frame. A gap of 250 ms or `failover_confirm_ms`, whichever is shorter, restarts it. After DeckLink reports signal loss, the previous frame cannot start a new window.
- With `recovery: manual`, the slate or freeze stays until the operator sends `force_live`. Once live input is available, the mode returns to automatic monitoring. A new outage requires another release.
- Operators can force the slate or the live input at any time through the API. `auto` returns the decision to the state machine.
- An engine starts on the slate: the live input has to prove itself first.
- Black video or silent audio is **not** a signal failure.

Implementation: `crates/engine/src/contingency.rs` decides; `program.rs` applies the decision to the compositor and mixer pads. The live and slate branches are always running, so the cut never waits for anything.

Acceptance test: `tests/e2e/run.py input_loss` kills a real SRT sender and starts another. No video frame or AAC unit is missing from the outputs.

## Rapid cuts

The audio and video mixers can be at different positions in the program. A cut takes effect after the latest position either mixer has already produced. If another command arrives before either mixer crosses the cut, it replaces the pending command. Once one mixer has crossed, the other follows the same sequence at the same media times.

## Freeze and recovery

Omitting the freeze setting now selects the last picture. To use the previous picture, configure the program as follows and restart the engine.

```json
{
  "contingency": {
    "failover_confirm_ms": 1000,
    "recovery_confirm_ms": 3000,
    "recovery": "automatic",
    "audio": "preserve",
    "freeze": { "frame": 2, "recovery_frames": 5 }
  }
}
```

An empty freeze object selects frame 1 and recovery count 5. The compositor holds the most recent picture during the confirmation window. Once loss is confirmed, the engine holds the selected picture. Audio continues by default, even during a forced slate. Explicit `audio: silence` mutes in either contingency. Missing samples can still result in silence. Frame 1 is the latest, 2 the previous one, and 10 the oldest in the ten-frame history. If the history is shorter, the oldest available frame is used.

The initial slate still uses `recovery_confirm_ms`. After a freeze, automatic recovery displays the Nth new input frame (1–10). A gap of 250 ms or the loss timeout, whichever is shorter, restarts the count. Repeated output pictures do not count. Manual recovery waits for `force_live`, which overrides the frame count. DeckLink drops frames marked as missing signal and resets the count on signal loss. Hardware validation is pending.

## What contingency does not cover

A failed **output destination** is handled by that destination's reconnection policy ([outputs](outputs-srt-rtmp.md#recovery)).
