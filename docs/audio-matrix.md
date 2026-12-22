# Audio Matrix

## Model

Each program has **N input channels** (N ≥ 16), identified by index (`1..N`) and by a human-readable name. Each destination has one or more **tracks**; each track has M output channels (RTMP: M = 2). A track is defined by an `M × N` matrix of **contributions**:

```
output[m] = Σ_n  linear_gain(m, n) · input[n]     (muted cell ⇒ 0)
```

- Stereo pair 3–4: `L ← 3 (0 dB)`, `R ← 4 (0 dB)`.
- Mono 5 duplicated to stereo: `L ← 5 (0 dB)`, `R ← 5 (0 dB)`.
- International feed + PT commentary: `L ← 1 (0 dB) + 7 (−3 dB)`, `R ← 2 (0 dB) + 7 (−3 dB)`.

Planned implementation: GStreamer's `audiomixmatrix` with `matrix` set to linear gain coefficients; updating the matrix at runtime does not restart the pipeline. *[E: confirm glitch-free switching; otherwise apply a short gain ramp]*

## Gain and saturation rules

- All internal processing runs in 32-bit floating point; no internal clipping occurs.
- Final conversion into the audio encoder **hard-clips** at ±1.0. Every clipping event increments a per-track counter exposed via the API and logged at `WARN` level with rate limiting.
- **No** compressor, limiter, or loudness normalization is applied unless explicitly configured.
- Summed channels are never auto-normalized: the operator configuring the matrix has full control over gains.

## Persistence

Channel maps and mixes are stored in the program's YAML configuration (see `config/examples/`) with stable channel names. Mix "presets" can be saved and reapplied to other destinations within the same program.

## Validation

`poc/tools/analyze_channels.py` + a per-destination `expected.json`: each output channel must contain the exact configured tone frequencies at the expected levels.
