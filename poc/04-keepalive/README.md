# PoC 04 — Stage 7: Input Keep-Alive (`fallbackswitch`)

Proves that when a live primary input stalls or drops mid-stream, the pipeline keeps downstream encoding and destinations alive continuously using `fallbackswitch` (black video + silence audio) and recovers automatically with strictly monotonic timestamps once primary buffers return.

## Files

- `keepalive_poc.py` — Runs a live GStreamer pipeline with independent video and audio `fallbackswitch` elements (`priority=0` primary, `priority=1` black/silence fallback), followed by `videorate`/`audiorate` (`tolerance=0` on `audiorate` because its 40 ms default allows `fallbackswitch`'s ~16 ms recovery overlap to leak as a backward audio PTS jump). A timed buffer-drop probe simulates a multi-second primary outage and emits structured JSONL transition events (`fallbackswitch_active`).
- `pts_continuity.py` — Validates the recorded MPEG-TS output with `ffprobe`: unwraps 33-bit PTS wraparound, asserts **zero backward PTS jumps**, asserts **maximum inter-packet gap ≤ threshold** (proving fallback bridged the outage), verifies minimum duration, and confirms both video and audio completed a `primary -> fallback -> primary` cycle.
- `test_pts_continuity.py` — Pure-Python unit tests (run in `pytest` without requiring `gi`/GStreamer).
- `run_stage7.sh` — End-to-end Stage 7 runner executed in GitHub Actions CI and periodic regression runs.

## Usage

Inside the QA container (`docker/Dockerfile.qa`):

```bash
poc/04-keepalive/run_stage7.sh
```

Custom outage duration (e.g. 60 s outage proof on a local host):

```bash
poc/04-keepalive/run_stage7.sh --duration 75 --drop-start 5 --drop-end 65 --timeout-ms 1000
```
