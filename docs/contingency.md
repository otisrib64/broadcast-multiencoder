# Video Contingency

## Behavior

- **Confirmed input loss** → hard cut to the configured slate (e.g., "Be Right Back") + silence across all 16 channels (optional alternate audio). The output preserves resolution, frame rate, interlacing, and continuous timestamps.
- Loss detection combines two signals:
  1. **input state** (SRT error/disconnect, missing DeckLink signal, `no-signal`);
  2. **frame arrival**: no new video frame received for `failure_confirm_ms` (e.g., 1000 ms).
- Black video or silent audio alone is **not** treated as a signal failure.
- Recovery: triggered once frames return continuously for `recovery_confirm_ms` (e.g., 3000 ms). Recovery can be automatic or manual.
- Manual override: operators can force the slate on or release recovery via the API (Companion) and the Web UI.

## Planned implementation [E]

`fallbackswitch` (`gst-plugins-rs`) configured with `timeout` = failure confirmation duration and hysteresis (`restore-delay`) for recovery. The slate is generated in the exact output format (`imagefreeze` + fixed caps). Manual mode forces the active pad to the slate branch.

## What contingency does NOT cover

A failure on an **output destination** (dropped RTMP/SRT connection) is handled by that destination's reconnection policy. Contingency only substitutes for a lost **input**.
