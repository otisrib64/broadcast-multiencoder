#!/usr/bin/env python3
"""SDI scenarios against a simulated DeckLink: real engine, real GStreamer plugin, stand-in driver.

Usage: run.py --driver FOLDER [--jobs N] [scenario...]

FOLDER is what build.sh filled. Passing here is not proof with a card: the driver follows the SDK
manual, and docs/hardware.md lists what must be repeated on hardware.
"""
from __future__ import annotations

import argparse
import re
import signal
import subprocess
import sys
import time
import traceback
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Final

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "e2e"))
import run as e2e  # noqa: E402
from rig import CheckFailed, Rig, cut, expected_positions, expected_tracks  # noqa: E402

BASE_PORT: Final[int] = 23000
CONNECTOR_LUMA_STEP: Final[int] = 8
FIRST_LUMA: Final[int] = 40


class SdiRig(Rig):
    driver: Path

    def __init__(self, name: str, port: int, *, card: str = "duo_2", connector: int = 1, video: str = "720p5994",
                 cable: str | None = None, fields: str = "", reversed_audio: bool = False, ppm: int = 0,
                 ids: str = "", has_driver: bool = True, embedded: int = 16) -> None:
        interlaced = "i" in video
        super().__init__(name, port, "x264", interlaced=interlaced, deinterlace=interlaced, channels=embedded)
        self.embedded = embedded
        self.connector = connector
        self.card_dir = self.dir / "card"
        self.card_dir.mkdir(exist_ok=True)
        for stale in self.card_dir.iterdir():
            stale.unlink()
        self.card_env = {"FAKE_DECKLINK_CARD": card, "FAKE_DECKLINK_DIR": str(self.card_dir),
                         "FAKE_DECKLINK_CHANNELS": str(embedded), "FAKE_DECKLINK_PPM": str(ppm), "FAKE_DECKLINK_IDS": ids}
        if has_driver:
            self.card_env["LD_LIBRARY_PATH"] = str(self.driver)
        audio = "\n".join(f"    - {{ track: 0, channel: {15 - n if reversed_audio else n}, to: {n + 1} }}" for n in range(embedded))
        source = fields or f"card: {card}, connector: {connector}"
        text = re.sub(r"input:\n.*?(?=contingency:)", f"""input:
  type: decklink
  {source.replace(", ", chr(10) + "  ")}
  video: {{ format: {video}, field_order: tff, color: bt709-limited }}
  audio_map:
{audio}
""", self.config.read_text(), flags=re.S)
        self.config.write_text(text)
        self.plug(cable or f"{video} ok")

    def plug(self, cable: str, connector: int | None = None) -> None:
        target = self.card_dir / f"sdi{connector or self.connector}"
        partial = target.with_suffix(".partial")
        partial.write_text(cable + "\n")
        partial.rename(target)

    def _spawn(self, name: str, command: list[str], env: dict[str, str] | None = None) -> None:
        super()._spawn(name, command, {**(env or {}), **(self.card_env if name == "engine" else {})})

    def health(self) -> str:
        return str((self.status() or {}).get("ingest_health", {}))


def content(report: e2e.Report, capture: Path, start_s: float, expected: dict, name: str = "live.ts", seconds: float = 6) -> Path:
    live = cut(capture, start_s + e2e.SETTLE_S, seconds, name)
    e2e.check_sync(report, name, live)
    e2e.check_channels(report, name, live, expected)
    return live


def on_air(rig: SdiRig) -> Path:
    rig.start_rtmp_server()
    capture = rig.start_srt_receiver()
    time.sleep(0.5)
    rig.start_engine()
    rig.wait_streaming("srt", "rtmp")
    return capture


def baseline(rig: SdiRig, report: e2e.Report, expected: dict | None = None, seconds: float = 9) -> None:
    capture = on_air(rig)
    report.info("live on air after", f"{rig.wait_live():.2f} s")
    time.sleep(seconds)
    sync = rig.status()["input_sync"]
    report.info("input_sync", sync)
    e2e.finish(report, rig)
    e2e.check_transport(report, capture)
    e2e.check_continuous(report, "SRT", capture, pairs=rig.embedded // 2)
    live_at, _ = e2e.live_spans(report, "SRT", capture)[0]
    live = cut(capture, live_at + e2e.SETTLE_S, seconds - 2, "live.ts")
    if expected is None:
        # The beep is in the first embedded channel, which another map takes elsewhere.
        e2e.check_sync(report, "SRT", live)
    e2e.check_channels(report, "SRT", live, expected or expected_tracks(rig.embedded // 2))
    check_connector(report, rig, live)
    check_motion(report, live)
    report.check("one capture session", not rig.events("ingest_session_ended"), rig.events("ingest_session_ended"))


def picture_rows(live: Path, seconds: float = 2) -> list[bytes]:
    """The top line of each picture, one byte per 1/160 of the width."""
    raw = subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-i", str(live), "-t", str(seconds), "-map", "0:v:0",
                          "-vf", "crop=iw:ih/8:0:ih/16,scale=160:1:flags=area,format=gray", "-f", "rawvideo", "-"],
                         capture_output=True, check=True, timeout=60).stdout
    return [raw[at:at + 160] for at in range(0, len(raw) - 159, 160)]


def check_connector(report: e2e.Report, rig: SdiRig, live: Path) -> None:
    middle = sorted(sorted(row)[80] for row in picture_rows(live))
    painted = FIRST_LUMA + rig.connector * CONNECTOR_LUMA_STEP
    # ffmpeg shows limited-range luma as full-range gray.
    luma, expected = middle[len(middle) // 2], round((painted - 16) * 255 / 219)
    report.check(f"picture of SDI {rig.connector}", abs(luma - expected) <= 3, f"gray {luma}, expected {expected}")


def check_motion(report: e2e.Report, live: Path) -> None:
    """The bar advances once per picture. Swapped fields would make it go back and forth."""
    places = []
    for row in picture_rows(live):
        peak = max(row)
        lit = [at for at, luma in enumerate(row) if luma > peak - 40]
        places.append(sum(lit) / len(lit) if peak > 130 and len(lit) < 20 else None)
    steps = [after - before for before, after in zip(places, places[1:]) if before is not None and after is not None]
    back = sum(-80 < step < -0.5 for step in steps)
    still = sum(abs(step) <= 0.5 for step in steps)
    report.check("motion in order", len(steps) > 60 and back == 0 and still <= 1, f"{len(steps)} steps, {back} back, {still} still")


def short_gaps(rig: SdiRig, report: e2e.Report) -> None:
    """Cuts of a switched router. Sound and picture must be together from the first picture back."""
    capture = on_air(rig)
    rig.wait_live()
    time.sleep(3)
    for gap_s in (0.05, 0.1, 0.3, 0.6):
        rig.plug("720p5994 none")
        time.sleep(gap_s)
        rig.plug("720p5994 ok")
        time.sleep(3)
    e2e.finish(report, rig)
    e2e.check_continuous(report, "SRT", capture, pairs=8)
    volume = e2e._levels(capture, "0:a:0", "-af",
                         "astats=metadata=1:reset=1,ametadata=print:key=lavfi.astats.Overall.RMS_level", "RMS_level")
    spans = e2e._live_spans(volume, e2e.SILENCE_DB)
    silences = [round(after[0] - before[1], 2) for before, after in zip(spans, spans[1:])]
    report.check("sound is back with the picture", bool(silences) and max(silences) < 0.8, f"silences {silences} s")
    live_at = spans[0][0]
    live = cut(capture, live_at - volume[0][0] + e2e.SETTLE_S, 13, "gaps.ts")
    offsets = e2e.measure_offsets(live)
    report.check("together after every gap", len(offsets) >= 10 and max(map(abs, offsets)) < e2e.FRAME_MS[False],
                 [round(offset, 1) for offset in offsets])


def signal_loss(rig: SdiRig, report: e2e.Report) -> None:
    """The cable comes out twice: for five seconds, then for a moment."""
    capture = on_air(rig)
    rig.wait_live()
    time.sleep(3)
    rig.plug("720p5994 none")
    slate = rig.wait_for(lambda: rig.status()["liveness"]["contingency_slate_active"], 5, "slate on air")
    report.check("slate on air after the configured 1 s", 0.7 <= slate <= 2.0, f"{slate:.2f} s")
    time.sleep(4)
    report.check("loss is reported", "lost" in rig.health().lower(), rig.health())
    rig.plug("720p5994 ok")
    report.check("back within 2 s", (back := rig.wait_live()) < 2, f"{back:.2f} s")
    time.sleep(4)
    rig.plug("720p5994 none")
    time.sleep(0.3)
    rig.plug("720p5994 ok")
    time.sleep(8)
    e2e.finish(report, rig)
    e2e.check_continuous(report, "SRT", capture, pairs=8)
    spans = e2e.live_spans(report, "SRT", capture, pause_s=0.6)
    report.info("live spans", spans)
    content(report, capture, spans[-1][1] - 7.5, expected_tracks(8), "after.ts", 5)


def late_signal(rig: SdiRig, report: e2e.Report) -> None:
    """The engine starts with nothing plugged in."""
    capture = on_air(rig)
    time.sleep(5)
    report.check("no signal is reported", "lost" in rig.health().lower(), rig.health())
    rig.plug("720p5994 ok")
    report.check("on air within 2 s", (back := rig.wait_live()) < 2, f"{back:.2f} s")
    time.sleep(9)
    e2e.finish(report, rig)
    live_at, _ = e2e.live_spans(report, "SRT", capture)[0]
    content(report, capture, live_at, expected_tracks(8))


def wait_slate(rig: SdiRig) -> float:
    return rig.wait_for(lambda: rig.status()["liveness"]["contingency_slate_active"], 5, "slate on air")


def dead_capture(rig: SdiRig, report: e2e.Report) -> None:
    """The driver stops delivering without an error. Only opening the input again brings it back."""
    on_air(rig)
    rig.wait_live()
    time.sleep(2)
    rig.plug("720p5994 dead")
    wait_slate(rig)
    rig.plug("720p5994 ok")
    report.check("back within 10 s", (back := rig.wait_live(20)) < 10, f"{back:.2f} s")
    e2e.finish(report, rig)


def stopped_after_mismatch(rig: SdiRig, report: e2e.Report) -> None:
    """An old format warning must not hide a stalled capture."""
    on_air(rig)
    rig.wait_for(lambda: "1080" in rig.health(), 5, "unexpected signal format")
    rig.plug("1080p5994 dead")
    rig.wait_for(lambda: "lost" in rig.health().lower(), 2, "capture lost before reopening")
    rig.plug("720p5994 ok")
    rig.wait_live(15)
    e2e.finish(report, rig)


def neighbour_changes_mode(rig: SdiRig, report: e2e.Report) -> None:
    """Someone joins the connectors and separates them again. The SDK says this stops both streams."""
    on_air(rig)
    rig.wait_live()
    time.sleep(2)
    (rig.card_dir / "mode0").write_text("joined\n")
    wait_slate(rig)
    (rig.card_dir / "mode0").write_text("independent\n")
    report.check("back within 10 s", (back := rig.wait_live(20)) < 10, f"{back:.2f} s")
    e2e.finish(report, rig)


def applies_mode(rig: SdiRig, report: e2e.Report) -> None:
    (rig.card_dir / "mode0").write_text("joined\n")
    baseline(rig, report)
    mode = (rig.card_dir / "mode0").read_text().strip()
    report.check("connectors separated by the engine", mode == "independent", mode)


def other_format(rig: SdiRig, report: e2e.Report) -> None:
    """The cable brings another format, then the right one."""
    on_air(rig)
    time.sleep(4)
    liveness = rig.status()["liveness"]
    report.check("stays on the slate", liveness["contingency_slate_active"], liveness["contingency_slate_active"])
    report.check("says what arrives", "1080" in rig.health(), rig.health())
    rig.plug("720p5994 ok")
    report.check("on air within 3 s", (back := rig.wait_live()) < 3, f"{back:.2f} s")
    time.sleep(2)
    rig.plug("1080i5994 ok")
    rig.wait_for(lambda: rig.status()["liveness"]["contingency_slate_active"], 5, "slate after the format changed")
    report.check("says what arrives", "1080" in rig.health(), rig.health())
    rig.plug("720p5994 ok")
    report.check("back within 3 s", (back := rig.wait_live()) < 3, f"{back:.2f} s")
    e2e.finish(report, rig)


def mute_input(rig: SdiRig, report: e2e.Report) -> None:
    """Pictures keep coming without sound, then the sound returns."""
    capture = on_air(rig)
    rig.wait_live()
    time.sleep(3)
    rig.plug("720p5994 mute")
    time.sleep(3)
    liveness = rig.status()["liveness"]
    report.check("picture stays", not (liveness["contingency_slate_active"] or liveness["contingency_freeze_active"]))
    rig.plug("720p5994 ok")
    time.sleep(9)
    e2e.finish(report, rig)
    e2e.check_continuous(report, "SRT", capture, pairs=8)
    end = e2e._luma(capture)
    content(report, capture, end[-1][0] - end[0][0] - 7.5, expected_tracks(8), "after.ts", 5)


def refused_input(rig: SdiRig, report: e2e.Report, reason: str) -> None:
    """The input cannot be opened: the slate stays, and the log says why."""
    on_air(rig)
    time.sleep(4)
    ended = [event["reason"] for event in rig.events("ingest_session_ended")]
    report.check("the log says why", bool(ended) and reason in ended[0].lower(), ended[:1])
    report.check("keeps trying", len(ended) >= 2, len(ended))
    e2e.finish(report, rig)


def stereo_card(rig: SdiRig, report: e2e.Report) -> None:
    """Capture stereo while the program retains its eight-channel output layout."""
    rig.card_env["FAKE_DECKLINK_CHANNELS"] = "2"
    on_air(rig)
    rig.wait_live()
    opened = rig.events("sdi_input_opening")
    report.check("opens only two channels", bool(opened) and opened[-1]["channels"] == 2, opened)
    e2e.finish(report, rig)


def busy_input(rig: SdiRig, report: e2e.Report) -> None:
    """Another program holds the connector, and lets it go later."""
    other = SdiRig(f"{rig.dir.name}_other", rig.in_port + 5)
    other.card_env["FAKE_DECKLINK_DIR"] = str(rig.card_dir)
    with other:
        other.start_engine()
        other.wait_live()
        on_air(rig)
        time.sleep(4)
        ended = [event["reason"] for event in rig.events("ingest_session_ended")]
        report.check("the log says why", bool(ended) and "another program" in ended[0].lower(), ended[:1])
        report.check("the other program is untouched", not other.events("ingest_session_ended"))
        report.check("stays on the slate", rig.status()["liveness"]["contingency_slate_active"])
        other.stop_engine()
        report.check("takes over within 5 s", (back := rig.wait_live()) < 5, f"{back:.2f} s")
    e2e.finish(report, rig)


def many_reopenings(rig: SdiRig, report: e2e.Report) -> None:
    """Capture that dies again and again leaves nothing behind."""
    on_air(rig)
    rig.wait_live()
    sizes = []
    for _ in range(6):
        rig.plug("720p5994 dead")
        wait_slate(rig)
        rig.plug("720p5994 ok")
        rig.wait_live(20)
        time.sleep(1)
        liveness = rig.status()["liveness"]
        sizes.append((liveness["process_open_fds"], liveness["process_rss_bytes"] // 1_000_000))
    report.check("open files stay", sizes[-1][0] <= sizes[1][0] + 1, sizes)
    report.check("memory stays", sizes[-1][1] <= sizes[1][1] + 30, sizes)
    e2e.finish(report, rig)


Scenario = tuple[Callable[[SdiRig, e2e.Report], None], dict[str, object]]
REVERSED: Final[dict] = expected_positions(range(16, 0, -1))

SCENARIOS: Final[dict[str, Scenario]] = {
    "duo_2_sdi_2": (baseline, {"connector": 2}),
    "quad_2_sdi_7": (baseline, {"card": "quad_2", "connector": 7}),
    "8k_pro_sdi_3": (baseline, {"card": "8k_pro", "connector": 3}),
    "single_input_card": (baseline, {"card": "sdi_4k"}),
    "reversed_ids": (baseline, {"connector": 2, "ids": "reversed"}),
    "interlaced": (baseline, {"video": "1080i5994"}),
    "interlaced_10bit": (baseline, {"video": "1080i5994", "cable": "1080i5994 ok 10bit"}),
    "ten_bit": (baseline, {"cable": "720p5994 ok 10bit"}),
    "stereo_card": (stereo_card, {"embedded": 8}),
    "eight_channel_card": (baseline, {"embedded": 8}),
    "reversed_audio": (lambda rig, report: baseline(rig, report, REVERSED), {"reversed_audio": True}),
    "fast_signal_clock": (lambda rig, report: baseline(rig, report, seconds=25), {"ppm": 100}),
    "slow_signal_clock": (lambda rig, report: baseline(rig, report, seconds=25), {"ppm": -100}),
    "short_gaps": (short_gaps, {}),
    "signal_loss": (signal_loss, {}),
    "late_signal": (late_signal, {"cable": "720p5994 none"}),
    "stopped_after_mismatch": (stopped_after_mismatch, {"cable": "1080p5994 ok"}),
    "dead_capture": (dead_capture, {}),
    "neighbour_changes_mode": (neighbour_changes_mode, {}),
    "applies_mode": (applies_mode, {"connector": 2, "fields": "card: duo_2, connector: 2, apply_card_profile: true"}),
    "other_format": (other_format, {"cable": "1080p5994 ok"}),
    "mute_input": (mute_input, {}),
    "busy_input": (busy_input, {}),
    "no_driver": (lambda rig, report: refused_input(rig, report, "driver"), {"has_driver": False}),
    "wrong_profile": (lambda rig, report: refused_input(rig, report, "refusing to apply"),
                      {"fields": "card: 8k_pro, device_number: 0, apply_card_profile: true"}),
    "missing_device": (lambda rig, report: refused_input(rig, report, "device 6"), {"fields": "device_number: 6"}),
    "many_reopenings": (many_reopenings, {}),
}


def run_scenario(index: int, name: str) -> tuple[str, e2e.Report, float]:
    act, options = SCENARIOS[name]
    report = e2e.Report()
    started = time.monotonic()
    try:
        with SdiRig(name, BASE_PORT + index * 20, **options) as rig:
            act(rig, report)
    except (CheckFailed, OSError, subprocess.SubprocessError, KeyError, IndexError, TypeError, ValueError):
        report.check("scenario completed", False, traceback.format_exc(limit=4))
    return name, report, time.monotonic() - started


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--driver", type=Path, required=True)
    parser.add_argument("--jobs", type=int, default=1, help="scenarios at once; each needs about 2 CPU cores")
    parser.add_argument("scenario", nargs="*")
    args = parser.parse_args()
    SdiRig.driver = args.driver.resolve(strict=True)
    selected = args.scenario or list(SCENARIOS)
    unknown = set(selected) - set(SCENARIOS)
    if unknown:
        parser.error(f"unknown scenario {sorted(unknown)}; available: {sorted(SCENARIOS)}")
    with ThreadPoolExecutor(args.jobs) as pool:
        results = list(pool.map(lambda pair: run_scenario(*pair), enumerate(selected)))
    for name, report, seconds in results:
        print(f"{'FAIL' if report.failed else 'PASS'} {name} ({seconds:.0f} s)")
        print("\n".join(report.lines), flush=True)
    return 1 if any(report.failed for _, report, _ in results) else 0


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    sys.exit(main())
