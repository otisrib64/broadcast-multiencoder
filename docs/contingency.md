# Contingency: when the input fails

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/input-loss-dark.svg">
  <img src="images/input-loss-light.svg" alt="The camera is unplugged for four seconds. Three destinations go from live to slate to live and never stop.">
</picture>

- **Confirmed input loss** (no new frame for `failover_confirm_ms`) → hard cut to the slate (PNG, or black) and silence. Resolution, frame rate, and timestamps continue unchanged.
- **Recovery** when frames arrive without gaps for `recovery_confirm_ms`. A gap longer than 250 ms restarts the window, so an unstable link does not flap on air.
- With `recovery: manual`, the slate stays until an operator sends `force_live`.
- Operators can force the slate or the live input at any time through the API. `auto` returns the decision to the state machine.
- An engine starts on the slate: the live input has to prove itself first.
- Black video or silent audio is **not** a signal failure.

Implementation: `crates/engine/src/contingency.rs` decides; `program.rs` applies the decision to the compositor and mixer pads. The live and slate branches are always running, so the cut never waits for anything.

Acceptance test: `tests/e2e/run.py input_loss` kills a real SRT sender and starts another. No video frame or AAC unit is missing from the outputs.

## Freeze and recovery

To freeze on confirmed loss, use this section in the program file and restart the engine.

```json
{
  "contingency": {
    "failover_confirm_ms": 1000,
    "recovery_confirm_ms": 3000,
    "recovery": "automatic",
    "audio": "silence",
    "freeze": { "frame": 2, "recovery_frames": 5 }
  }
}
```

With `"freeze": {}` the same defaults apply. The compositor holds the most recent picture during the confirmation window. Once loss is confirmed, the engine mutes audio and holds the selected picture. Frame 1 is the latest, 2 the previous one, and 10 the oldest in the ten-frame history. If the history is shorter, the oldest available frame is used.

The initial slate still uses `recovery_confirm_ms`. After a freeze, automatic recovery displays the Nth new input frame (1–10). A gap of 250 ms or the loss timeout, whichever is shorter, restarts the count. Repeated output pictures do not count. Manual recovery waits for `force_live`, which overrides the frame count. DeckLink drops frames marked as missing signal and resets the count on signal loss. Hardware validation is pending.

## What contingency does not cover

A failed **output destination** is handled by that destination's reconnection policy ([outputs](outputs-srt-rtmp.md#recovery)).
