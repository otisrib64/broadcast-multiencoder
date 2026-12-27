# Broadcast integration review · 27 December 2026

**Review candidate.** Keep production approval separate from code acceptance. The [Gemini dossier](https://github.com/otisrib64/broadcast-multiencoder/tree/28372c3/docs/reviews/2026-12-26-antigravity-multiagent) contains nine documents and no executable patch. Its charter and synthesis primarily examine ae04a92. The questions also mention the later HEVC branch. This review uses main at 050534a and the integrated code. Scores, schedules and hypothetical capacities in the dossier are proposals.

## History and integration decisions

| Branches and PRs | Disposition |
|---|---|
| #1–4, #6–15 and #22 | Already on main, including live engine, audio changes, licensing, NVENC reports, AV1, routing and cover. #5 closed unmerged. Retain the adopted licensing history. Local main was behind origin/main |
| test/combinations, feat/single-input-clock #16 | Shared ancestry. Keep remote peer tests, telemetry, reserve and corrected PCR handling. Verify real senders before qualification |
| fix/missing-tracks-add-latency #17 | Retain missing-track detection. Replace direct event injection with queued PCM gaps |
| feat/output-buffer #18 | Preserve existing API and disabled default. Treat live changes as disruptive. A documented 264 ms cost in one setup cannot be extrapolated |
| test/one-hour-battery #19 | Keep media tests and queue naming. Exclude sibling thread suspension in production-image CI. The same-process QA disturbance remains |
| fix/fixed-rate-off-in-example #20 | Independent change integrated once. Keep explicit opt-in for existing configurations and warn |
| feat/h265-over-rtmp #21 | Includes #16–19. Keep HEVC adapter and the later long-run test adjustment. No separate replay of ancestors |
| Local feat/configurable-freeze-frame, feat/audio-levels-and-sdi-routing, docs/broadcast-qualification | One stack. Update defaults to the latest operating policy. Preserve demo slate with explicit null |
| docs/antigravity-multiagent-review | Reference only. Reconcile charter, audit, creative and operations papers, three debates, synthesis and questions below |

No textual conflict with the newer cover, #20 or the HEVC test extension. Semantic conflicts concerned default slate, fixed transport rate, audio policy and claims of validation. Leave upstream PRs and branches untouched pending review.

## Findings against the integrated tree

IDs follow the critical audit, not the separate question numbers. The risk column describes the consequence if triggered. A code-level fix does not imply field validation.

| ID and risk | Evidence, action and remaining test |
|---|---|
| H1 high · input time | The old probe reused the last PCR time on every packet. Parse all references, reset at signaled clock discontinuities and keep the smoothed time of the last reference for the packets between two of them: their own arrival brought the jitter back. Unit tests cover multiple PCRs, wrap and reset. Verify against hardware senders |
| H2 high · missing tracks | GAP events could bypass queued PCM. Queue sized, timestamped zero samples marked GAP. Count shifts only after return confirmation. Test pulls the block through GStreamer and verifies duration, flag and zeros. Concurrent return under load still needs endurance testing |
| H3 high · shared distribution | Bound the producer channel at 16384 units, about 10 s of four outputs with 16 channels. Overload is a visible program failure. This is an engineering safeguard, not a destination limit. Serial dispatch, the timed heap, shared readiness and live hold changes remain. Shortening a hold can skip to the next GOP. Independent asynchronous queues require explicit ordering, overload and keyframe policy |
| H4 A/B/C high · stalled receiver | An empty queue no longer excuses a closed gate. Use RTMP outbound bytes instead of received bytes. Check aggregate appsrc bytes before each admission in addition to video time. The 64 MiB threshold may overshoot by one unit and excludes downstream buffers. Gate test, stalled RTMP and 8 s differential delay exercise different cases. Outbound bytes alone cannot prove remote decoding |
| H5 medium · Enhanced FLV | #21 already replaced the old module. Pass AAC and other unchanged tags by reference. HEVC CodedFrames carries the three composition-time bytes and adjusts lengths. Unit fixtures cover HEVC and AV1. Narrow AMF matching, optional AV1 headers and fourCcList negotiation remain interoperability work. No YouTube or Twitch claim |
| H6 critical · fixed transport | Reproduced late PES even with clean continuity. Keep the explicit fixed-rate option with a warning. Example and normal tests omit it. Reduce variable-rate PCR interval to 1800 ticks before frame rounding. No custom pacer. Fixed-rate output remains unsuitable for qualification pending mux and IRD evidence |
| H7 A/B high · demux lifecycle | Synchronous NULL under demux locks is unsafe. Defer removal, retain unique pad identity across rapid replacements, remove the decoder probe and clean up failed links. Replacement and growing-input tests cover lifecycle. No original deadlock reproduced. Unsupported mid-session decoder changes can still require reconnect |
| H8 high · control | Volatile status forces continuous changes. Coalesce at the socket, retaining current REST values. Bound subscribers, incoming sizes and send time. Check program identity again at command application. Keep status preflight for compatibility with old engines. Browser ticket auth, server-wide slow request deadlines and durable events remain open |
| H9 high · watchdog and stop | Check each video profile and AAC track independently. Signal shutdown even when the bounded queue is full and join a finished dispatcher within the grace policy. A stalled required encoder still affects the entire program. Test deadlines and SIGTERM. No forced thread termination |
| H10 high · packaging | Pin Ubuntu index and FFmpeg source. Check reviewed license expressions including three GCC runtime exceptions. No host PID namespace or SYS_PTRACE for production tests. Docker socket access still grants runner authority. Use disposable runners. Package repositories, dynamically loaded libraries, duplicate Rust version declarations and distribution review remain separate risks |
| A1 disputed · AV1 order | No evidence of inevitable GOP loss. AV1 temporal units may contain hidden frames. Keep the existing TU path and B-frame coverage. Validate display order on the selected NVENC and receiver |
| A2 high · PCM layout | Reset servo on track or channel count changes. Reject partial PCM frames. Exercise stereo, mono, six channels, stereo and malformed input. Original abort not reproduced |
| A3 medium · RTMP startup | Gate waits for video keyframe and rebase excludes earlier timestamps. Count negative-time drops. Delays affect both arrival and timestamp, so a guaranteed ten-second loss was not established. Preserving earlier sound requires pre-roll and a decision on audio before decodable video |
| A4 high · saved mapping | A file that cannot be read is never overwritten at startup. After an edit the configuration wins and is saved. Test invalid, unknown-version and changed configurations. Unsupported directory sync warns. Durability under power loss on remote mounts remains untested |
| A5 medium · mixer | Reuse per-track stereo vectors, release the mixer lock before pushes and count pre-AAC drops. Buffer allocation and PCM copies remain. Bus peaks precede per-destination gain. No full post-mix meter yet |
| A6 high · secret exposure | Match mixed-case SRT keys, single-path RTMP and standalone configured secrets. Suppress a whole diagnostic when a short secret matches. Regression cases include userinfo and plain text |
| A7 high · analyzer blind spots | Check DTS or fallback PTS against the latest PCR modulo wrap on single-program TS. Check every AAC timeline and compare pair timestamps. The flashed marker exists on channel 1 only. Pair alignment and tone identity cannot prove per-channel acoustic lip sync. This is not a T-STD verifier |
| A8 high · contingency | Manual release re-arms failover after a live return. Cancel an unobserved cut without flashing the intermediate state. Test repeated requests and second loss. Automatic force-live is still a persistent override |
| A9 high · deployment | Validate runtime codec rules, IDs and mutually exclusive audio settings. Require separate SRT input credentials in the multi-program example. Validation does not probe hardware, drivers or network |

## Product decisions

The near-term product is an independent encoder service per program. Keep control and any fleet manager optional. Preserve the existing gain and routing API while studying shared AAC. Keep the output buffer opt-in. An external comparison receiver, fault history, alerting, CLI, OpenAPI and service packaging are useful follow-ups. Avoid unused cross-program schema fields. Decide media interface selection together with routing and control isolation.

Defer CUDA compositing pending a real runtime and memory benchmark. A previous upload/encode experiment does not verify GPU composition. A capture tap creates a shared failure domain. Prefer independent signal distribution for redundant hosts. A four-bit TS counter cannot uniquely identify redundant packets. Do not infer hitless operation from matching counters. Raw network outputs, loudness, hot changes and GPU migration remain separate studies. See the [roadmap](roadmap.md), [API](api.md), [hardware](hardware.md) and [architecture](architecture.md).

## Reproduction and evidence

Linux arm64 VM, GStreamer 1.28.2, x264 at 720p60000/1001, recorded source, local SRT and MediaMTX RTMP. Separate runs used different build profiles. These are diagnostic comparisons, not controlled estimates of a performance delta.

- Fixed-rate debug capture at 8000 kbps had zero continuity errors but 859 of 3053 timed PES starts behind PCR. Destination and input loss runs also found 857/5448 and 1802/4503 late. One input-loss run also failed the sound transition check. Reproduce with BME_TEST_FIXED_RATE=1 on baseline_progressive. This known failure remains visible.
- Variable-rate release run after the PCR interval change passed baseline_progressive, growing_input, input_loss, destination_loss, long_delay and freeze_16ch. The four scenarios that inspect transport found zero late PES in 23001 checks. The 16-channel case measured a maximum 33.4 ms PCR interval, 0/10237 late, eight continuous AAC tracks, all 16 tones before and after sender replacement and first-pair marker offsets of +2.9 and −2.8 ms respectively. Its roughly 30 s duration does not establish endurance.
- The follow-up operator_commands run rejected a mismatched program with HTTP 409 but failed RTMP end-of-recording sound timing and recorded 19 dropped frames. Keep this result even if an isolated replay passes. Do not infer a cause from VM load alone.

Run the suite with BME_ENGINE pointing to the release binary, BME_E2E_HEIGHT=720 and a dedicated BME_E2E_OUT. Use python3 tests/e2e/run.py followed by the scenario names. Keep the [earlier 1080p failure](measurements.md#16-channel-srt-pilot-on-cpu-26-december-2026) open. Physical SDI, NVENC saturation, high-density fan-out, remote playback, NIC latency and prolonged 16-channel operation remain unqualified.

## Follow-up and reproducibility

The isolated repeats of operator_commands and freeze_16ch passed with zero reported input drops, and clock_rollover passed. A concurrent-build repeat of freeze_16ch reported 27 input drops. It also exposed one unmatched last AAC packet at capture termination. All 1111 common timestamps matched across tracks. The analyzer now reports the signed end delta and accepts only an incomplete final multiplex group of at most one packet. A shift, internal missing packet or larger tail fails. This test rule is not a broadcast loss allowance. Keep the observed drops and earlier 19-drop run open until the workload is reproduced on isolated hardware.

Local checks passed with 135 workspace tests, the separate DeckLink element construction test, 27 Python analyzer tests, formatting, Clippy with warnings denied, shellcheck, both Compose configurations and all three example validations. No SDI card participated. The initial runtime license check missed the GCC exception for libatomic1 and libgcc-s1. The corrected arm64 production build passed the media gate for 91 files and refused startup with a required but absent GPU. After a DNS failure the build used a temporary copy of the Dockerfile supplying the local Cargo registry and --offline to the same locked Rust build. Verify the standard online build and negative codec injection in CI.

## Second review

A read-only critic went through the integrated branch, and each finding was then reproduced on the engine or in a unit test before it was changed. All runs: the same VM, 720p, x264.

| Finding | Before | After |
|---|---|---|
| Sound delay raised to 3 s, then 8 s, on air | Seconds without a byte, 4 reconnections | No reconnection, no gap longer than one AAC frame (`long_sound_delay`) |
| One picture dated 10 s ahead | Off air after 8 s, then the watchdog ended the engine | On air throughout (`stray_timestamp`) |
| Picture delay of 7 s from the start | RTMP reconnected after 5 s | On air at the first attempt (`start_under_delay`) |
| Pair alignment check | Failed on rounding by the tool that cuts the recording | Compares within 1 ms; one lost AAC frame is 21 ms |
| Demux branches retired while a session closes | GStreamer critical warnings | None |

## Two hours on the RTX 4070 Ti, 27 December 2026

NVENC and NVDEC, 1080p and 1080i, sender and receivers on another container. All 12 encoder sessions in use during the second part.

| Test | Result |
|---|---|
| Every scenario of `run.py` | 27 of 27 passed, `hanging_encoder` included: its failures in the VM came from the VM |
| Freeze on frame 1, 2, 5, and 10 | The picture held was the right one each time, never black |
| First 3 s after a freeze, with an even, an uneven, and a hesitating sender, and over a bad network | 24 returns: sound within 11.5 ms of the picture, no gap |
| 50 losses and returns | On air again in 3.4 s (median), no exit, memory +30 MB after the tenth |
| Sound delay of 3 and 9 s, at the start and on air, SRT caller and listener, and RTMP | No reconnection, bytes every second |
| Another raster and another number of tracks from the replacement sender | On air again in 3.4 s |
| Two programs in one stream | Only the first was used, picture and sound |
| 399 existing program files | All accepted without a change |
| Five programs for 95 min, a fault in the first every 3 min | 816 recorded minutes without a failed check. No lost frame and no reconnection in the other four |
| Median latency, buffer off and on | 487.5 and 773.5 ms, nothing late |

Two defects appeared, both older than this branch, and both are fixed:

- **An encoder that never returns kept the engine from ending.** The watchdog saw it after 5 s, and then the shutdown waited for the same encoder. Now the process ends after 7 s and the container is on air again after about 8.4 s (`stuck_encoder`).
- **After a sender hung for one to two seconds in the same session, the sound came back up to 90 ms away from the picture** and took up to 30 s to settle. Now it is within 12 ms from the first second (`long_stall`).

Notes:

- A program file with a `slate` and no `freeze` holds the last picture on input loss, by decision. `freeze: null` selects the slate, and `force_slate` shows it at any time. Alarms must also watch `contingency_freeze_active`.
- Over a bad network with a 120 ms SRT window, 2 of 24 recordings lost packets that SRT could not recover. Use a longer window on such links.

## Benchmark plan for one RTX 4070 Ti

Go to the next stage only when the previous one passes. The five long-run programs take 9 of the 12 encoder sessions that the driver allows, which leaves 3 for short tests.

**Stage 1, about 1 h: what the earlier batteries could not catch**

| Test | Passes when |
|---|---|
| Every scenario of `run.py --encoder nvenc` | None fails |
| Sound delay of 3 and 9 s, at the start and on air, for RTMP, SRT caller and SRT listener | No reconnection; bytes every second |
| Freeze on frame 1, 5 and 10 with NVDEC | The picture held is the right one, never black |
| First 3 s after a freeze, with even and uneven senders | Sound within 21 ms of the picture; no gap in the sound |
| 50 losses and returns | No exit; memory grows less than 50 MB after the tenth |
| Stray timestamp, unmarked loop, change of raster and of channel count | On air again within 2 s; within 5 s for a new raster |
| Latency with the buffer off and on | Median up to 520 and 790 ms (495 and 762 before); nothing late |

**Stage 2, 1 h: `far_end.py` with a fault every 3 min.** Five programs, two of them set to freeze, one with 3 s of sound delay. The programs without faults must show no reconnection, no late frame, and no continuity error. The faulty one must be back within 1.4 s for a lost receiver and 5 s for a replaced sender.

**Stage 3, 8 h: the same.** In addition, memory grows less than 5% from the first hour to the last, the median latency moves less than 20 ms, and the state never says live while the output is frozen or silent.
