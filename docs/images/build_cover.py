"""Generate the README cover and the social preview. Text becomes outlines because GitHub loads no web fonts.

uv run --with fonttools --with brotli docs/images/build_cover.py <fonts-dir>
"""
import sys
from pathlib import Path

from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen
from fontTools.ttLib import TTFont

FONTS = Path(sys.argv[1])
CONDENSED = TTFont(FONTS / "barlow-condensed-700.woff2")
SANS = TTFont(FONTS / "barlow-500.woff2")

# Ground is the -I patch of the SMPTE test signal; the cables are its color bars.
GROUND, CHASSIS, SLOT, WHITE, SOFT = "#00214c", "#001533", "#0d2f5e", "#ffffff", "#b4c6de"
CABLES = ["#ffffff", "#c9c9c9", "#e0d21a", "#16c8d2", "#1fc83c", "#d43bd4", "#ee3030", "#4d74ff"]

WIDTH, HEIGHT = 1280, 580
ENGINE_LEFT, ENGINE_RIGHT, FIRST_ROW, PITCH = 430, 806, 226, 32
CHANNELS, OUTPUTS = 16, 4
FAN_TOP, FAN_BOTTOM = 178, 490

COPY = {
    "": {
        "title": "broadcast-multiencoder: many inputs, many audio channels, many outputs. Open-source live encoder for Linux, in Rust and GStreamer, made with AI.",
        "tagline": "Open-source live encoder for Linux. Rust and GStreamer. Made with AI.",
        "columns": [("Many inputs", "SRT today, SDI planned"), ("Many audio channels", "Mapped and mixed on air by API"), ("Many outputs", "SRT and RTMP, each independent")],
    },
    ".pt-BR": {
        "title": "broadcast-multiencoder: várias entradas, muitos canais de áudio, várias saídas. Encoder ao vivo de código aberto para Linux, em Rust e GStreamer, feito com IA.",
        "tagline": "Encoder ao vivo de código aberto para Linux. Rust e GStreamer. Feito com IA.",
        "columns": [("Várias entradas", "SRT hoje, SDI planejado"), ("Muitos canais de áudio", "Mapeados e mixados no ar pela API"), ("Várias saídas", "SRT e RTMP, cada uma isolada")],
    },
}


def text(font: TTFont, x: float, y: float, size: float, fill: str, value: str) -> str:
    glyphs, cmap = font.getGlyphSet(), font.getBestCmap()
    scale = size / font["head"].unitsPerEm
    pen = SVGPathPen(glyphs, ntos=lambda n: f"{n:.1f}".rstrip("0").rstrip("."))
    for char in value:
        glyph = glyphs[cmap[ord(char)]]
        glyph.draw(TransformPen(pen, (scale, 0, 0, -scale, x, y)))
        x += glyph.width * scale
    return f'<path fill="{fill}" d="{pen.getCommands()}"/>'


def curve(x1: float, y1: float, x2: float, y2: float) -> str:
    middle = (x1 + x2) / 2
    return f"M{x1} {y1:.1f}C{middle} {y1:.1f} {middle} {y2:.1f} {x2} {y2:.1f}"


def cable(path: str, color: str, width: float, delay: float) -> str:
    return (f'<path d="{path}" stroke="{color}" stroke-width="{width}"/>'
            f'<path class="s" style="animation-delay:-{delay:.2f}s" d="{path}" stroke="{GROUND}" stroke-opacity=".45" stroke-width="{width + .5}"/>')


def outputs(row: int, y: float, color: str) -> str:
    step = (FAN_BOTTOM - FAN_TOP) / (len(CABLES) * OUTPUTS - 1)
    ends = [FAN_TOP + (row * OUTPUTS + i) * step for i in range(OUTPUTS)]
    pairs = [(ends[0] + ends[1]) / 2, (ends[2] + ends[3]) / 2]
    trunk = "".join(cable(curve(ENGINE_RIGHT, y, 1030, pair), color, 3.6, row * .37) for pair in pairs)
    twigs = "".join(f'<path d="{curve(1029, pairs[i // 2], 1230, end)}H{WIDTH}" stroke="{color}" stroke-width="2.6"/>' for i, end in enumerate(ends))
    return trunk + twigs


def meters(row: int, y: float, color: str) -> str:
    bars = ""
    for channel in range(CHANNELS):
        x, seed = ENGINE_LEFT + 22 + channel * 21, (row * 7 + channel * 5) % 13
        level = 7 + seed
        bars += (f'<rect x="{x}" y="{y - 10}" width="13" height="20" fill="{SLOT}"/>'
                 f'<rect class="m" style="animation-delay:-{seed * .21:.2f}s" x="{x}" y="{y + 10 - level}" width="13" height="{level}" fill="{color}"/>')
    return bars


def cover(copy: dict, height: int, animated: bool) -> str:
    rows = [(i, FIRST_ROW + i * PITCH, color) for i, color in enumerate(CABLES)]
    inputs = "".join(cable(f"M0 {y}H{ENGINE_LEFT}", color, 9, i * .53) for i, y, color in rows)
    fans = "".join(outputs(i, y, color) for i, y, color in rows)
    levels = "".join(meters(i, y, color) for i, y, color in rows)
    top, bottom = FIRST_ROW - 24, FIRST_ROW + 7 * PITCH + 24
    columns = "".join(
        text(CONDENSED, x, 524, 34, WHITE, head) + text(SANS, x, 554, 21, SOFT, body)
        for x, (head, body) in zip((54, ENGINE_LEFT, 850), copy["columns"]))
    motion = """<style>
.s{stroke-dasharray:8 52;animation:flow 2.4s linear infinite}
.m{transform-box:fill-box;transform-origin:bottom;animation:level 1.3s ease-in-out infinite alternate}
@keyframes flow{from{stroke-dashoffset:60}to{stroke-dashoffset:0}}
@keyframes level{from{transform:scaleY(.5)}to{transform:scaleY(1)}}
@media (prefers-reduced-motion:reduce){.s,.m{animation:none}}
</style>""" if animated else "<style>.s{display:none}</style>"
    return f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {WIDTH} {height}" role="img" aria-labelledby="t">
<title id="t">{copy["title"]}</title>
{motion}
<rect width="{WIDTH}" height="{height}" fill="{GROUND}"/>
<g transform="translate(0 {(height - HEIGHT) // 2})">
{text(CONDENSED, 50, 106, 112, WHITE, "broadcast-multiencoder")}
{text(SANS, 54, 154, 29, SOFT, copy["tagline"])}
<g fill="none">{inputs}{fans}</g>
<rect x="{ENGINE_LEFT}" y="{top}" width="{ENGINE_RIGHT - ENGINE_LEFT}" height="{bottom - top}" rx="6" fill="{CHASSIS}"/>
{levels}{columns}
</g></svg>
'''


images = Path(__file__).parent
for language, copy in COPY.items():
    (images / f"cover{language}.svg").write_text(cover(copy, HEIGHT, animated=True), encoding="utf-8")
if len(sys.argv) > 2:  # static 1280x640 page, to be rendered into social-preview.png
    Path(sys.argv[2]).write_text(f'<style>body{{margin:0}}svg{{display:block}}</style>{cover(COPY[""], 640, animated=False)}', encoding="utf-8")
