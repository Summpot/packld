"""Render the Winc startup measurements with Python 3.10+ and no dependencies."""

import argparse
import json
import math
from collections import Counter
from pathlib import Path
from statistics import median
from xml.sax.saxutils import escape

RESULTS = Path(__file__).resolve().parent / "results" / "winc-0.1.3.json"
# Each comparison is drawn from one interleaved experiment.
VIEWS = {
    "Defaults": ("native", "012-zstd3", "013-zstd9"),
    "Zstd level 3": ("native", "012-zstd3", "013-zstd3"),
    "misa77 level 1": ("native", "012-misa77", "013-misa77"),
    "Parallel prototype": ("native", "parallel-zstd3", "local-zstd3", "local-zstd9",
                           "parallel-misa77", "local-misa77"),
}
LABELS = {
    "native": "Native MSVC",
    "012-zstd3": "0.1.2 · Zstd 3",
    "013-zstd3": "0.1.3 · Zstd 3",
    "013-zstd9": "0.1.3 · Zstd 9",
    "012-misa77": "0.1.2 · misa77",
    "013-misa77": "0.1.3 · misa77",
    "parallel-zstd3": "Prototype · Zstd 3",
    "parallel-misa77": "Prototype · misa77",
    "local-zstd3": "Local · Zstd 3",
    "local-zstd9": "Local · Zstd 9",
    "local-misa77": "Local · misa77",
}
PHASES = {
    "Launch to first frame": ("total_ms", 25),
    "Launch to entry": ("entry_ms", 10),
    "Entry to first frame": ("render_ms", 20),
}


def validate(data):
    for study, count in [("release", 60), ("parallel", 96)]:
        for sample, group in data[study].items():
            for build, records in group.items():
                positions = Counter(row[0] for row in records)
                if positions != dict.fromkeys(range(1, 7), count // 6):
                    raise ValueError(f"Incomplete or unbalanced data for {sample} / {build}")
            for runs in zip(*group.values(), strict=True):
                if sorted(row[0] for row in runs) != list(range(1, 7)):
                    raise ValueError(f"Duplicate or missing position in {study} / {sample}")


def experiment(data, view):
    study = "parallel" if view == "Parallel prototype" else "release"
    return data[study]


def timings(data, view, phase):
    column = data["columns"].index(PHASES[phase][0])
    for sample, group in experiment(data, view).items():
        for build in VIEWS[view]:
            yield sample, build, [row[column] for row in group[build]]


def paired(a, b):
    """Median of within-round differences and a two-sided 95% sign-test interval."""
    diffs = sorted(x - y for x, y in zip(a, b, strict=True))
    n = len(diffs)
    k = 0
    # Exclude at most 2.5% of the binomial probability in each tail.
    while 40 * sum(math.comb(n, i) for i in range(k + 1)) < 2**n:
        k += 1
    return median(diffs), diffs[k], diffs[-1 - k]


def comparisons(data, view, phase):
    """Compare builds with the earlier driver using the same codec."""
    rows = {(sample, build): series for sample, build, series in timings(data, view, phase)}
    lines = []
    for (sample, build), series in rows.items():
        if view == "Parallel prototype":
            if not build.startswith("local-"):
                continue
            old = "parallel-misa77" if build.endswith("misa77") else "parallel-zstd3"
            label = LABELS[build]
        else:
            if not build.startswith("013-"):
                continue
            old = VIEWS[view][1]
            label = sample
        value, low, high = paired(series, rows[sample, old])
        lines.append(f'<tr><th scope="row">{escape(label)}</th><td>{value:+.2f}</td>'
                     f'<td>[{low:+.2f}, {high:+.2f}]</td></tr>')
    return ("<details><summary>Paired changes in time</summary>"
            "<table><thead><tr><th>Sample or build</th><th>Median change (ms)</th>"
            "<th>95% interval (ms)</th></tr></thead><tbody>" + "".join(lines) + "</tbody></table>"
            "<p>Each round compares the newer build with the earlier one using the same codec. "
            "Negative values mean faster startup. Intervals use the sign test.</p></details>")


def plot(data, view, phase):
    rows = list(timings(data, view, phase))
    n = len(rows[0][2])
    metric, step = PHASES[phase]
    # Use all builds in this experiment to keep the axis fixed when switching codecs.
    column = data["columns"].index(metric)
    extent = [r[column] for g in experiment(data, view).values() for runs in g.values() for r in runs]
    if metric == "total_ms":
        extent.append(200)
    start = max(0, math.floor(min(extent) / step - 0.2) * step)
    stop = math.ceil(max(extent) / step + 0.2) * step
    left, right = 246, 818

    def x(value):
        return round(left + (value - start) * (right - left) / (stop - start), 2)

    bottom = 134 + len(rows) * 42 + len(rows) // len(VIEWS[view]) * 43
    title = f'Winc startup · {phase.lower()}'
    subtitle = f'{data["app"]}   /   {data["platform"]}   /   {data["processor"]}   /   {n} warm launches per build and file'
    svg = [
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1040 {bottom+90}" role="img" aria-labelledby="title desc">',
        f'<title id="title">{title}</title>',
        f'<desc id="desc">{subtitle}. Each dot represents one process. Shorter times are better.</desc>',
        '<style>text{font:15px "Segoe UI",Arial,sans-serif;fill:#213750;font-variant-numeric:tabular-nums}'
        '.heading{font-size:26px;font-weight:650}.label{font-weight:600}.muted{fill:#50657c;font-size:14px}'
        '.budget{fill:#b44327;font-size:14px;font-weight:600}'
        'circle{fill-opacity:.43}circle:hover{fill-opacity:1;r:5px}</style>',
        '<rect width="100%" height="100%" fill="#fff" rx="14"/>',
    ]

    def text(px, py, label, style="", anchor="start"):
        svg.append(f'<text x="{px}" y="{py}" class="{style}" text-anchor="{anchor}">{escape(label)}</text>')

    text(22, 40, title, "heading")
    text(22, 69, subtitle, "muted")
    text(22, 109, "Build", "muted")
    text(218, 109, "EXE (MiB)", "muted", "end")
    text(922, 109, "Median (ms)", "muted", "end")
    text(1017, 109, "P95 (ms)", "muted", "end")
    for tick in range(start, stop + 1, step):
        pos = x(tick)
        svg.append(f'<path d="M{pos} 121V{bottom}" stroke="#e2eaf1"/>')
        text(pos, bottom + 23, str(tick), "muted", "middle")
    if metric == "total_ms":
        pos = x(200)
        text(pos, 109, "200 ms budget", "budget", "middle")
        svg.append(f'<path d="M{pos} 120V{bottom}" stroke="#be4c2d" stroke-width="1.5" stroke-dasharray="5 5"/>')
    top = 134
    for sample, build, values in rows:
        if build == "native":
            text(22, top + 13, sample, "label")
            text(218, top + 13, f'{data["file_bytes"][sample]/2**20:.1f} MiB', "muted", "end")
            top += 43
        color = {"native": "#536682", "012": "#ac601d", "parallel": "#ac601d"}.get(
            build.split("-")[0], "#057965" if build.endswith("misa77") else "#315bd4")
        size = data["builds"][build]["bytes"] / 2**20
        ordered = sorted(values)
        p50, p95 = ordered[n // 2], ordered[math.ceil(n * 0.95) - 1]
        svg.append(f'<g fill="{color}"><rect x="22" y="{top-7}" width="5" height="15" rx="2.5"/>')
        text(36, top + 5, LABELS[build])
        text(218, top + 5, f"{size:.2f}", "muted", "end")
        # Spread nearby points vertically, keeping every measured x-coordinate.
        for i, elapsed in enumerate(values):
            y = top + ((i * 7) % 13 - 6) * 1.8
            svg.append(f'<circle cx="{x(elapsed)}" cy="{y:.1f}" r="3">'
                       f'<title>Round {i+1} · {elapsed:.3f} ms</title></circle>')
        svg.append(f'<path d="M{x(p50)} {top-14}v28" stroke="{color}" stroke-width="3.5" stroke-linecap="round"/>')
        text(922, top + 5, f"{p50:.1f}", "label", "end")
        text(1017, top + 5, f"{p95:.1f}", "label", "end")
        svg.append('</g>')
        top += 42
    text(22, bottom + 62, "Each dot is one process. Vertical marks show medians. The time axis is in milliseconds.", "muted")
    svg.append('</svg>')
    return "\n".join(svg)


def page(data, initial_view, initial_phase):
    selectors = "".join(f'<option value="{i}"{" selected" if name == initial_view else ""}>{name}</option>'
                        for i, name in enumerate(VIEWS))
    buttons = "".join(f'<button type="button" data-phase="{i}" '
                      f'aria-pressed="{str(name == initial_phase).lower()}">{name}</button>'
                      for i, name in enumerate(PHASES))
    templates = []
    for i, view in enumerate(VIEWS):
        for j, phase in enumerate(PHASES):
            chart = plot(data, view, phase)
            details = comparisons(data, view, phase)
            templates.append(f'<template id="chart-{i}-{j}"><section>{chart}</section>{details}</template>')
    return """<!doctype html>
<html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Winc startup · packld 0.1.3</title>
<style>
body{background:#f3f6fa;color:#213750;font:15px/1.6 "Segoe UI",Arial,sans-serif;margin:0}
main{margin:28px auto;padding:0 14px;max-width:1080px}
nav{display:flex;align-items:center;gap:8px;flex-wrap:wrap;margin:0 0 12px}
button,select{font:inherit;background:white;color:inherit;border:1px solid #becee0;border-radius:7px;
  padding:7px 13px;cursor:pointer}
select{margin-left:auto}button[aria-pressed=true]{background:#213d63;color:white;border-color:#213d63}
section{background:white;border:1px solid #dbe4ee;border-radius:14px;overflow:auto}
svg{display:block;width:100%;min-width:800px}p{font-size:14px;color:#475e78;margin:12px 0}
details{margin-top:14px}summary{cursor:pointer;color:#224d85}
table{width:100%;border-collapse:collapse;margin:10px 0;font-size:14px;font-variant-numeric:tabular-nums}
th,td{text-align:right;padding:8px;border-bottom:1px solid #dbe4ee}th:first-child{text-align:left}
@media(max-width:500px){th,td{font-size:12px;padding:5px 3px}}
@media(max-width:850px){select{margin-left:0}main{margin:14px auto}}
@media print{main{margin:0;padding:0}nav{display:none}svg{min-width:0}}
</style>
<main>
<nav aria-label="Timing and comparison">""" + buttons + f'<select aria-label="Comparison">{selectors}</select>' + """
</nav>
<div id="figure" aria-live="polite"></div>
<p id="context"></p>
<p>Each build used identical link inputs and two warmups per file. Launch order was balanced by round.
The entry timestamp follows command-line parsing. First frame means the first presentation with file content.
Winc applies its 200 ms budget to the median launch time.</p>
</main>
""" + "\n".join(templates) + """
<script>
const select = document.querySelector('select'), buttons = document.querySelectorAll('button');
let phase = document.querySelector('button[aria-pressed=true]').dataset.phase;
function show() {
  for (const button of buttons) button.setAttribute('aria-pressed', String(button.dataset.phase === phase));
  const template = document.getElementById('chart-' + select.value + '-' + phase);
  const figure = document.getElementById('figure');
  const expanded = figure.querySelector('details')?.open;
  figure.replaceChildren(template.content.cloneNode(true));
  if (expanded) figure.querySelector('details').open = true;
  document.getElementById('context').textContent = select.value === '3'
    ? 'Separate study on large.rs. Local builds use the new filters. The prototype already used parallel decoding.'
    : 'Release comparison. The default Zstd level changed from 3 in 0.1.2 to 9 in 0.1.3.';
}
for (const button of buttons) button.onclick = () => { phase = button.dataset.phase; show(); };
select.onchange = show;
show();
</script>
</html>"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--view", choices=VIEWS, default=next(iter(VIEWS)))
    parser.add_argument("--phase", choices=PHASES, default=next(iter(PHASES)))
    parser.add_argument("--output", type=Path, default=Path("winc.svg"))
    args = parser.parse_args()
    data = json.loads(RESULTS.read_text(encoding="utf-8"))
    validate(data)
    if args.output.suffix == ".html":
        args.output.write_text(page(data, args.view, args.phase) + "\n", encoding="utf-8", newline="\n")
        return
    chart = plot(data, args.view, args.phase)
    args.output.write_text(chart + "\n", encoding="utf-8", newline="\n")
    for sample, build, values in timings(data, args.view, args.phase):
        if build == "native":
            baseline = values
        delta, low, high = paired(values, baseline)
        print(f"{sample:9} {LABELS[build]:20} median {sorted(values)[len(values)//2]:7.3f} ms"
              f"  paired median vs native {delta:+7.3f} ms  95% CI [{low:+.3f}, {high:+.3f}]")


if __name__ == "__main__":
    main()
