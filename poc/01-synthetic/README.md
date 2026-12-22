# PoC 01 — 16-Channel Synthetic Source

This proof of concept validates the preservation of 16 discrete audio channel identities during the generation of a lossless reference file and its conversion to the H1 transport format. Each channel contains an exclusive tone with no surround semantics and no downmixing. The analyzer uses FFT to detect channel swaps, unwanted summing, signal loss, gain errors, and inter-channel leakage.

## Generated Artifacts

For each format, the generator creates:

- `out/ref_16ch_<format>.mkv`: H.264 video and a 16-channel PCM S24LE audio track;
- `out/ts_8x2_<format>.ts`: H.264 video and eight stereo AAC tracks at 192 kbit/s carrying pairs 1–2, 3–4, …, 15–16;
- `out/expected_ref.json` and `out/expected_ts.json`: expected topologies and levels consumed by the analyzer.

The frequencies, the −20 dBFS level, and both expectation files come from `channels.py`. Progressive video is 1080p59.94. Interlaced video receives progressive frames at 60000/1001, applies a 1:1 field pattern, and produces 1080i59.94 at 30000/1001 frames per second, top-field-first. `colorimetry=bt709` signals the limited range used by the BT.709 profile.

## How to Run

From the repository root, build the image:

```bash
docker build \
  -f docker/Dockerfile.engine \
  -t broadcast-multiencoder:dev \
  --build-arg GIT_REVISION="$(git rev-parse HEAD)" \
  .
```

Create the output directory and generate the progressive version:

```bash
mkdir -p out
docker run --rm \
  -v "$PWD/out:/app/out" \
  broadcast-multiencoder:dev \
  poc/01-synthetic/generate.sh --format p
```

For 1080i59.94 or a custom duration:

```bash
docker run --rm \
  -v "$PWD/out:/app/out" \
  broadcast-multiencoder:dev \
  poc/01-synthetic/generate.sh --format i --duration 10
```

The generator prints each pipeline in full and exits with a non-zero code if `gst-launch-1.0` fails. It always generates both the reference and TS files for the selected format.

Analyze the TS file:

```bash
docker run --rm \
  -v "$PWD/out:/app/out" \
  broadcast-multiencoder:dev \
  python3 poc/tools/analyze_channels.py \
    out/ts_8x2_p.ts out/expected_ts.json \
    --json out/analysis_ts_p.json
```

Also analyze the reference file:

```bash
docker run --rm \
  -v "$PWD/out:/app/out" \
  broadcast-multiencoder:dev \
  python3 poc/tools/analyze_channels.py \
    out/ref_16ch_p.mkv out/expected_ref.json
```

The exit code is `0` when all channels pass, `1` when the media fails the acceptance criteria, and `2` for usage, read, or decoding errors. `--tolerance-db` overrides the gain tolerance; without it, the limit is ±0.5 dB for PCM and ±1.0 dB for AAC. `--leakage-db` defaults to −60 dBFS.

## Acceptance Criteria

- the reference contains one 16-channel PCM track; the TS contains eight 2-channel AAC tracks;
- all 16 expected tones appear in the channels and pairs defined by `expected_*.json`;
- each expected tone stays within the codec gain tolerance;
- any of the other 15 frequencies stays below −60 dBFS in each channel;
- the analyzer reports no swap, unwanted sum, loss, or out-of-range gain;
- both analyses exit with code `0`.

## Inspecting with ffprobe

Check video topology, cadence, field order, and color signaling:

```bash
ffprobe -v error -select_streams v:0 \
  -show_entries stream=codec_name,width,height,r_frame_rate,avg_frame_rate,field_order,color_range,color_space,color_transfer,color_primaries \
  -of default=noprint_wrappers=1 \
  out/ts_8x2_p.ts
```

For `p`, the expected values are `60000/1001`, `field_order=progressive`, `color_range=tv`, and BT.709 color fields. For `i`, run the same command against `out/ts_8x2_i.ts`; expect `30000/1001` and top-field-first order, typically displayed by ffprobe as `field_order=tt`.

Check the TS audio PIDs and tracks:

```bash
ffprobe -v error -select_streams a \
  -show_entries stream=index,id,codec_name,channels,sample_rate,bit_rate \
  -of compact=p=0:nk=0 \
  out/ts_8x2_p.ts
```

Eight AAC lines are expected, each with 2 channels at 48 kHz. The generator requests PIDs `0x101` through `0x108`; video uses `0x100`.

Check the reference PCM track:

```bash
ffprobe -v error -select_streams a \
  -show_entries stream=index,codec_name,channels,sample_rate \
  -of default=noprint_wrappers=1 \
  out/ref_16ch_p.mkv
```

The expected output is a `pcm_s24le` track with 16 channels at 48 kHz.

## Limitations

- this PoC uses CPU x264; the swap point for `nvh264enc` is isolated in the `VIDEO_ENCODER` variable in `generate.sh`;
- there is no dedicated marker yet to measure A/V sync;
- `matroskamux` advertises support for interleaved PCM with more than 16 channels, but discrete 16-channel usage with `channel-mask=0` still needs to be confirmed via image build and the `ffprobe` check above;
- audio duration is rounded up to the next 10 ms buffer to match the fractional 60000/1001 video duration.
