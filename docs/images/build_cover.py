"""Generate the README cover, quality chart, and social preview HTML.

Converts text to SVG path outlines because GitHub loads no web fonts.
Reads `barlow-condensed-700.woff2` and `barlow-500.woff2` from `<fonts-dir>`,
writes `cover{,.pt-BR}.svg` and `quality{,.pt-BR}.svg` next to this script,
and optionally writes a static 1280x640 HTML page to `sys.argv[2]`.
Usage: uv run --with fonttools --with brotli docs/images/build_cover.py <fonts-dir> [out.html]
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

# Cover SVG canvas and layout coordinates (SVG user units / pixels).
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

# VMAF of (this project, OBS), from docs/measurements.md.
QUALITY = [
    ("1080p59.94", "6 Mbps", [("H.264", "#e0d21a", 80.2, 80.1), ("H.265", "#16c8d2", 81.2, 81.4), ("AV1", "#1fc83c", 82.2, 82.3)]),
    ("720p59.94", "3 Mbps", [("H.264", "#e0d21a", 70.5, 71.1), ("H.265", "#16c8d2", 71.4, 72.1), ("AV1", "#1fc83c", 72.7, 73.4)]),
    ("1080p59.94", "3 Mbps", [("H.264", "#e0d21a", 67.2, 67.4), ("H.265", "#16c8d2", 72.3, 72.9), ("AV1", "#1fc83c", 73.5, 74.0)]),
    ("720p59.94", "1.5 Mbps", [("H.264", "#e0d21a", 55.6, 55.7), ("H.265", "#16c8d2", 58.5, 59.1), ("AV1", "#1fc83c", 59.8, 61.0)]),
]
# VMAF chart layout dimensions (SVG user units / pixels; score scale 0..100).
QUALITY_HEIGHT, QUALITY_PITCH = 930, 390
BAR_LEFT, BAR_WIDTH, BAR_HEIGHT = 92, 392, 32
# Title strings repeat the VMAF numbers in QUALITY and must be updated alongside it.
QUALITY_COPY = {
    "": {
        "title": "Picture quality in VMAF, Broadcast Multi-Encoder and OBS Studio. 1080p59.94 at 6 Mbps: H.264 80.2 and 80.1, H.265 81.2 and 81.4, AV1 82.2 and 82.3. 720p59.94 at 3 Mbps: H.264 70.5 and 71.1, H.265 71.4 and 72.1, AV1 72.7 and 73.4. 1080p59.94 at 3 Mbps: H.264 67.2 and 67.4, H.265 72.3 and 72.9, AV1 73.5 and 74.0. 720p59.94 at 1.5 Mbps: H.264 55.6 and 55.7, H.265 58.5 and 59.1, AV1 59.8 and 61.0.",
        "heading": "Picture quality, next to OBS",
        "scale": "VMAF score, from 0 to 100. Higher is better. Same graphics card, video, and settings.",
        "verdicts": ("A tie: 0.2 points apart or less", "OBS leads by 0.7 points or less", "Still close to a tie, at half the bitrate", "OBS leads by 1.2 points or less"),
        "decimal": ".",
    },
    ".pt-BR": {
        "title": "Qualidade de imagem em VMAF, Broadcast Multi-Encoder e OBS Studio. 1080p59,94 a 6 Mbps: H.264 80,2 e 80,1, H.265 81,2 e 81,4, AV1 82,2 e 82,3. 720p59,94 a 3 Mbps: H.264 70,5 e 71,1, H.265 71,4 e 72,1, AV1 72,7 e 73,4. 1080p59,94 a 3 Mbps: H.264 67,2 e 67,4, H.265 72,3 e 72,9, AV1 73,5 e 74,0. 720p59,94 a 1,5 Mbps: H.264 55,6 e 55,7, H.265 58,5 e 59,1, AV1 59,8 e 61,0.",
        "heading": "Qualidade de imagem, ao lado do OBS",
        "scale": "Nota VMAF, de 0 a 100. Maior é melhor. Mesma placa de vídeo, mesmo vídeo, mesmos ajustes.",
        "verdicts": ("Empate: no máximo 0,2 ponto de diferença", "OBS no máximo 0,7 ponto à frente", "Ainda quase empatado, com metade da taxa", "OBS no máximo 1,2 ponto à frente"),
        "decimal": ",",
    },
}


def text(font: TTFont, x: float, y: float, size: float, fill: str, value: str) -> str:
    """Render `value` as a single SVG `<path>` of outlined glyphs positioned at baseline `(x, y)`."""
    glyphs, cmap = font.getGlyphSet(), font.getBestCmap()
    scale = size / font["head"].unitsPerEm
    pen = SVGPathPen(glyphs, ntos=lambda n: f"{n:.1f}".rstrip("0").rstrip("."))
    for char in value:
        glyph = glyphs[cmap[ord(char)]]
        glyph.draw(TransformPen(pen, (scale, 0, 0, -scale, x, y)))
        x += glyph.width * scale
    return f'<path fill="{fill}" d="{pen.getCommands()}"/>'


def text_width(font: TTFont, size: float, value: str) -> float:
    """Return the horizontal advance width (SVG units) of `value` rendered at `size`."""
    glyphs, cmap = font.getGlyphSet(), font.getBestCmap()
    return sum(glyphs[cmap[ord(char)]].width for char in value) * size / font["head"].unitsPerEm


def curve(x1: float, y1: float, x2: float, y2: float) -> str:
    """Return a horizontal cubic Bézier SVG path string connecting `(x1, y1)` to `(x2, y2)`."""
    middle = (x1 + x2) / 2
    return f"M{x1} {y1:.1f}C{middle} {y1:.1f} {middle} {y2:.1f} {x2} {y2:.1f}"


def cable(path: str, color: str, width: float, delay: float) -> str:
    """Draw a colored cable `<path>` plus an animated dark pulse overlay (`.s`) for signal flow."""
    return (f'<path d="{path}" stroke="{color}" stroke-width="{width}"/>'
            f'<path class="s" style="animation-delay:-{delay:.2f}s" d="{path}" stroke="{GROUND}" stroke-opacity=".45" stroke-width="{width + .5}"/>')


def outputs(row: int, y: float, color: str) -> str:
    """Draw the fan-out cables from engine row `row` to two paired trunks and four outputs."""
    step = (FAN_BOTTOM - FAN_TOP) / (len(CABLES) * OUTPUTS - 1)
    ends = [FAN_TOP + (row * OUTPUTS + i) * step for i in range(OUTPUTS)]
    pairs = [(ends[0] + ends[1]) / 2, (ends[2] + ends[3]) / 2]
    trunk = "".join(cable(curve(ENGINE_RIGHT, y, 1030, pair), color, 3.6, row * .37) for pair in pairs)
    twigs = "".join(f'<path d="{curve(1029, pairs[i // 2], 1230, end)}H{WIDTH}" stroke="{color}" stroke-width="2.6"/>' for i, end in enumerate(ends))
    return trunk + twigs


def meters(row: int, y: float, color: str) -> str:
    """Draw 16 deterministic faux audio level meter bars across the chassis slot for one row."""
    bars = ""
    for channel in range(CHANNELS):
        x, seed = ENGINE_LEFT + 22 + channel * 21, (row * 7 + channel * 5) % 13
        level = 7 + seed
        bars += (f'<rect x="{x}" y="{y - 10}" width="13" height="20" fill="{SLOT}"/>'
                 f'<rect class="m" style="animation-delay:-{seed * .21:.2f}s" x="{x}" y="{y + 10 - level}" width="13" height="{level}" fill="{color}"/>')
    return bars


def cover(copy: dict, height: int, animated: bool) -> str:
    """Build the full cover SVG document (`height` 580 for README, 640 for social preview)."""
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


def score_bar(x: float, y: float, name: str, color: str, score: float, decimal: str) -> str:
    """Draw one horizontal VMAF bar (0..100 scale) with label placed inside if it fits."""
    end, middle = x + BAR_WIDTH * score / 100, y + BAR_HEIGHT / 2
    flow = f"M{x + 212} {middle}H{end:.1f}" if end > x + 212 else ""
    fits = x + 12 + text_width(SANS, 17, name) < end - 6
    label = text(SANS, x + 12, y + 22, 17, GROUND, name) if fits else text(SANS, end + 10, y + 22, 17, WHITE, name)
    return (f'<rect x="{x}" y="{y}" width="{BAR_WIDTH}" height="{BAR_HEIGHT}" fill="{SLOT}"/>'
            f'<g class="b"><rect x="{x}" y="{y}" width="{end - x:.1f}" height="{BAR_HEIGHT}" fill="{color}"/>'
            f'<path class="s" d="{flow}" stroke="{GROUND}" stroke-opacity=".3" stroke-width="{BAR_HEIGHT}"/></g>'
            f'{label}'
            f'{text(CONDENSED, x + BAR_WIDTH + 14, y + 28, 34, WHITE, f"{score:.1f}".replace(".", decimal))}')


def quality(copy: dict) -> str:
    """Build the full VMAF comparison chart SVG document for one language dictionary."""
    body = ""
    for place, ((raster, bitrate, codecs), verdict) in enumerate(zip(QUALITY, copy["verdicts"])):
        left, top = (54, 680)[place % 2], place // 2 * QUALITY_PITCH
        body += text(CONDENSED, left, top + 188, 34, WHITE, f"{raster}, {bitrate}".replace(".", copy["decimal"]))
        for row, (codec, color, ours, obs) in enumerate(codecs):
            y = top + 212 + row * 88
            body += (text(CONDENSED, left, y + 45, 34, WHITE, codec)
                     + score_bar(left + BAR_LEFT, y, "Broadcast Multi-Encoder", color, ours, copy["decimal"])
                     + score_bar(left + BAR_LEFT, y + BAR_HEIGHT + 4, "OBS Studio", SOFT, obs, copy["decimal"]))
        body += text(SANS, left, top + 500, 21, WHITE, verdict)
    return f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {WIDTH} {QUALITY_HEIGHT}" role="img" aria-labelledby="t">
<title id="t">{copy["title"]}</title>
<style>
.s{{stroke-dasharray:8 52;animation:flow 2.4s linear infinite}}
.b{{transform-box:fill-box;transform-origin:left;animation:grow 1.2s ease-out}}
@keyframes flow{{from{{stroke-dashoffset:60}}to{{stroke-dashoffset:0}}}}
@keyframes grow{{from{{transform:scaleX(0)}}to{{transform:scaleX(1)}}}}
@media (prefers-reduced-motion:reduce){{.s,.b{{animation:none}}}}
</style>
<rect width="{WIDTH}" height="{QUALITY_HEIGHT}" fill="{GROUND}"/>
{text(CONDENSED, 50, 84, 66, WHITE, copy["heading"])}
{text(SANS, 54, 126, 24, SOFT, copy["scale"])}
{body}
</svg>
'''


# CPU cores of one program, (version 0.3.1, this version), from docs/measurements.md. The heaviest bar fills the scale.
DESTINATIONS = (4, 8, 16, 32)
CPU_SAME = [(2.0, 0.5), (3.1, 0.6), (5.6, 0.8), (11.1, 1.3)]
CPU_DIFFERENT = [(2.1, 1.1), (3.1, 1.9), (5.4, 3.3), (10.8, 6.2)]
CPU_HEIGHT, CPU_BAR, CPU_ROW, CPU_SCALE = 640, 30, 96, 380
CPU_COPY = {
    "": {
        "heading": "Less CPU for the same output",
        "scale": "CPU cores used by one program, by number of SRT destinations. Lower is better.",
        "legend": ("Version 0.3.1", "Next version"),
        "panels": ("The same mix on every destination", "A different mix on each destination"),
        "row": "destinations", "decimal": ".",
    },
    ".pt-BR": {
        "heading": "Menos CPU para a mesma transmissão",
        "scale": "Núcleos de CPU usados por um programa, por número de destinos SRT. Menor é melhor.",
        "legend": ("Versão 0.3.1", "Próxima versão"),
        "panels": ("A mesma mixagem em todos os destinos", "Uma mixagem diferente em cada destino"),
        "row": "destinos", "decimal": ",",
    },
}


def cpu(copy: dict) -> str:
    """Build the chart of CPU use before and after, for one language dictionary."""
    new_color, heaviest = CABLES[3], max(before for before, _ in CPU_SAME + CPU_DIFFERENT)
    number = lambda value: f"{value:.1f}".replace(".", copy["decimal"])
    body, spoken = "", []
    for left, heading, rows in zip((54, 680), copy["panels"], (CPU_SAME, CPU_DIFFERENT)):
        body += text(CONDENSED, left, 226, 34, WHITE, heading)
        spoken.append(heading + ": " + ", ".join(
            f"{count} {copy['row']}, {number(before)} / {number(after)}" for count, (before, after) in zip(DESTINATIONS, rows)))
        for row, (count, values) in enumerate(zip(DESTINATIONS, rows)):
            y = 254 + row * CPU_ROW
            body += text(CONDENSED, left, y + 43, 40, WHITE, str(count))
            for bar, (value, color) in enumerate(zip(values, (SOFT, new_color))):
                top, width = y + bar * (CPU_BAR + 2), CPU_SCALE * value / heaviest
                body += (f'<rect x="{left + 60}" y="{top}" width="{width:.1f}" height="{CPU_BAR}" fill="{color}"/>'
                         + text(CONDENSED, left + 60 + width + 10, top + 25, 28, WHITE, number(value)))
    legend, x = "", 54.0
    for name, color in zip(copy["legend"], (SOFT, new_color)):
        legend += f'<rect x="{x:.1f}" y="152" width="20" height="20" fill="{color}"/>' + text(SANS, x + 30, 169, 21, WHITE, name)
        x += 30 + text_width(SANS, 21, name) + 40
    title = f"{copy['scale']} {' / '.join(copy['legend'])}. {'. '.join(spoken)}."
    return f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {WIDTH} {CPU_HEIGHT}" role="img" aria-labelledby="t">
<title id="t">{title}</title>
<rect width="{WIDTH}" height="{CPU_HEIGHT}" fill="{GROUND}"/>
{text(CONDENSED, 50, 84, 66, WHITE, copy["heading"])}
{text(SANS, 54, 126, 24, SOFT, copy["scale"])}
{legend}{body}
</svg>
'''


# The night of the next version, from docs/measurements.md. One line per program, and a cut for each failure caused in the first.
NIGHT_HEIGHT, NIGHT_FAILURES = 560, 116
NIGHT_COPY = {
    "": {
        "title": "One night of the next version: five programs for 9 h 43 min on one card. 116 failures caused in the first program, 116 recovered. 5428 one-minute recordings checked, all good. No input frame lost in the other four programs.",
        "heading": "One night, five programs",
        "scale": "9 h 43 min on one RTX 4070 Ti. Each cut is a failure caused on purpose in the first program.",
        "numbers": [("116 of 116", "failures recovered"), ("5428 of 5428", "one-minute recordings good"), ("0", "input frames lost in the other 4"), ("61%", "of the card's encoder in use")],
    },
    ".pt-BR": {
        "title": "Uma noite da próxima versão: cinco programas por 9 h 43 min em uma placa. 116 falhas provocadas no primeiro programa, 116 recuperadas. 5428 gravações de um minuto conferidas, todas boas. Nenhum quadro de entrada perdido nos outros quatro programas.",
        "heading": "Uma noite, cinco programas",
        "scale": "9 h 43 min em uma RTX 4070 Ti. Cada corte é uma falha provocada de propósito no primeiro programa.",
        "numbers": [("116 de 116", "falhas recuperadas"), ("5428 de 5428", "gravações de um minuto boas"), ("0", "quadros perdidos nos outros 4"), ("61%", "do encoder da placa em uso")],
    },
}


def night(copy: dict) -> str:
    """Build the chart of the long test for one language dictionary."""
    left, right, first_row, pitch = 54, WIDTH - 54, 196, 40
    lines = "".join(f'<rect x="{left}" y="{first_row - 9 + i * pitch}" width="{right - left}" height="18" fill="{color}"/>'
                    for i, color in enumerate(CABLES[3:]))
    step = (right - left) / (NIGHT_FAILURES + 1)
    cuts = "".join(f'<rect x="{left + step * (n + 1) - 2:.1f}" y="{first_row - 10}" width="4" height="20" fill="{GROUND}"/>'
                   for n in range(NIGHT_FAILURES))
    columns = "".join(
        text(CONDENSED, x, 462, 58, WHITE, number) + text(SANS, x, 500, 19, SOFT, label)
        for x, (number, label) in zip((left, 300, 640, 970), copy["numbers"]))
    return f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {WIDTH} {NIGHT_HEIGHT}" role="img" aria-labelledby="t">
<title id="t">{copy["title"]}</title>
<rect width="{WIDTH}" height="{NIGHT_HEIGHT}" fill="{GROUND}"/>
{text(CONDENSED, 50, 84, 66, WHITE, copy["heading"])}
{text(SANS, 54, 126, 24, SOFT, copy["scale"])}
{lines}{cuts}
{columns}
</svg>
'''


images = Path(__file__).parent
for language, copy in COPY.items():
    (images / f"cover{language}.svg").write_text(cover(copy, HEIGHT, animated=True), encoding="utf-8")
for language, copy in QUALITY_COPY.items():
    (images / f"quality{language}.svg").write_text(quality(copy), encoding="utf-8")
for language, copy in CPU_COPY.items():
    (images / f"cpu{language}.svg").write_text(cpu(copy), encoding="utf-8")
for language, copy in NIGHT_COPY.items():
    (images / f"night{language}.svg").write_text(night(copy), encoding="utf-8")
if len(sys.argv) > 2:  # static 1280x640 page, to be rendered into social-preview.png
    Path(sys.argv[2]).write_text(f'<style>body{{margin:0}}svg{{display:block}}</style>{cover(COPY[""], 640, animated=False)}', encoding="utf-8")
