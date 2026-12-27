#!/usr/bin/env python3
"""Draw the README's performance charts from the tables in docs/performance.md.

Run it after changing those tables. It writes the charts to resources/charts,
side by side for a computer's screen and below each other for a phone's, both
for a light and a dark page. --check only reads files.
"""

import argparse
import re
import sys
from html import escape
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PAGE = ROOT / "docs/performance.md"
OUTPUT = ROOT / "resources/charts"

# Title, what the numbers are, and the start of the table's first and of the
# value's column heading in docs/performance.md. A percentage behind the value
# goes into the chart too.
CHARTS = [
    ("Private memory", "MB, with a newsletter open", "Memory", "Private"),
    ("Start until the mail list shows", "Milliseconds", "Time", "Start to mail list"),
    ("Click until the whole message shows", "Milliseconds", "Time", "Click to whole message"),
    ("Processor time at rest", "Milliseconds per second", "At rest", "Processor time"),
]

# The page's text colors on GitHub, the app's accent and a neutral gray.
COLORS = {
    "light": dict(text="#1f2328", muted="#59636e", ours="#0969da", others="#b6bec7", line="#d1d9e0"),
    "dark": dict(text="#f0f6fc", muted="#9198a1", ours="#5ca3ff", others="#545d68", line="#3d444d"),
}
FONT = "-apple-system, BlinkMacSystemFont, 'Segoe UI', 'Noto Sans', Helvetica, Arial, sans-serif"

CHART_WIDTH = 400
NAME_WIDTH = 100
VALUE_WIDTH = 44
PERCENTAGE_WIDTH = 62
HEADER = 48
ROW = 25
BAR = 15
GAP = 32


def cells(line):
    return [cell.strip() for cell in line.strip().strip("|").split("|")]


def table(first_heading):
    """The rows of the table whose first heading starts like this, by heading."""
    lines = PAGE.read_text(encoding="utf-8").splitlines()
    start = next(i for i, line in enumerate(lines) if line.startswith(f"| {first_heading}"))
    rows = []
    for line in lines[start + 2 :]:
        if not line.startswith("|"):
            break
        rows.append(dict(zip(cells(lines[start]), cells(line))))
    return rows


def bars(first_heading, heading):
    """Each app's name without its version, its value and percentage, the lowest first.

    The value of a range over two runs is their mean.
    """
    found = []
    for row in table(first_heading):
        name = re.sub(r"\s\d.*$", "", next(iter(row.values())).strip("*"))
        cell = next(cell for key, cell in row.items() if key.startswith(heading))
        value, _, percentage = cell.strip("*)").partition(" (")
        numbers = [float(number) for number in value.split(" – ")]
        found.append((name, sum(numbers) / len(numbers), percentage))
    return sorted(found, key=lambda bar: bar[1])


def shown(number):
    return f"{number:.0f}" if number >= 20 else f"{number:.1f}" if number >= 1 else f"{number:.2f}"


def chart(x, y, title, unit, rows):
    """The SVG elements of one chart, with its top left corner at x and y."""
    parts = [
        f'<text class="title" x="{x}" y="{y + 14}">{escape(title)}</text>',
        f'<text class="muted small" x="{x}" y="{y + 32}">{escape(unit)}</text>',
    ]
    left = x + NAME_WIDTH
    longest = CHART_WIDTH - NAME_WIDTH - VALUE_WIDTH - PERCENTAGE_WIDTH
    top = y + HEADER
    for index, (name, number, percentage) in enumerate(rows):
        middle = top + index * ROW + ROW / 2
        baseline = f"{middle + 4.5:g}"
        name_class, bar_class, value_class = (
            ("ours", "bar-ours", "ours") if name == "Flectar Mail" else ("muted", "bar", "value")
        )
        length = max(2, round(number / rows[-1][1] * longest, 1))
        end = min(3, length / 2)
        straight = f"{length - end:g}"
        down = f"a{end:g} {end:g} 0 0 1 {end:g} {end:g}v{BAR - 2 * end:g}a{end:g} {end:g} 0 0 1 -{end:g} {end:g}"
        parts += [
            f'<text class="{name_class}" text-anchor="end" x="{left - 9}" y="{baseline}">{escape(name)}</text>',
            f'<path class="{bar_class}" d="M{left} {middle - BAR / 2:g}h{straight}{down}h-{straight}z"/>',
            f'<text class="{value_class}" x="{left + length + 7:g}" y="{baseline}">{shown(number)}</text>',
        ]
        if percentage:
            parts.append(
                f'<text class="muted small" text-anchor="end" x="{x + CHART_WIDTH}" y="{baseline}">{percentage}</text>'
            )
    parts.append(f'<path class="line" d="M{left - 0.5} {top}V{top + len(rows) * ROW}"/>')
    return parts


def picture(columns, colors):
    """The charts in this many columns, as an SVG."""
    charts = [(title, unit, bars(first, heading)) for title, unit, first, heading in CHARTS]
    height = HEADER + ROW * max(len(rows) for _, _, rows in charts)
    lines = -(-len(charts) // columns)
    width = columns * CHART_WIDTH + (columns - 1) * GAP
    total = lines * height + (lines - 1) * GAP + 4
    parts = []
    for index, (title, unit, rows) in enumerate(charts):
        line, column = divmod(index, columns)
        parts += chart(column * (CHART_WIDTH + GAP), line * (height + GAP), title, unit, rows)
    style = (
        f"text{{font:13px {FONT};fill:{colors['text']}}}"
        f".title{{font-size:15px;font-weight:600}}.small{{font-size:12px}}"
        f"text.muted{{fill:{colors['muted']}}}.ours{{font-weight:600}}"
        f".bar{{fill:{colors['others']}}}.bar-ours{{fill:{colors['ours']}}}.line{{stroke:{colors['line']}}}"
    )
    size = f'width="{width}" height="{total}" viewBox="0 0 {width} {total}"'
    return "\n".join(
        [f'<svg xmlns="http://www.w3.org/2000/svg" {size}>', f"<style>{style}</style>", *parts, "</svg>", ""]
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--check", action="store_true", help="Read-only check that the charts match the tables")
    args = parser.parse_args()

    pictures = {
        OUTPUT / f"{name}-{theme}.svg": picture(columns, colors)
        for theme, colors in COLORS.items()
        for name, columns in (("performance", 2), ("performance-narrow", 1))
    }
    if args.check:
        old = [
            str(path.relative_to(ROOT))
            for path, svg in pictures.items()
            if not path.exists() or path.read_text(encoding="utf-8") != svg
        ]
        if old:
            sys.exit(f"Out of date with docs/performance.md, run scripts/{Path(__file__).name}: {', '.join(old)}")
        return
    OUTPUT.mkdir(parents=True, exist_ok=True)
    for path, svg in pictures.items():
        path.write_text(svg, encoding="utf-8")


if __name__ == "__main__":
    main()
