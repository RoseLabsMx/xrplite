"""Plot a local paired_tip --relative-timings report using only aggregate numbers."""
import argparse
import json
import math
from pathlib import Path

from compare_tip_windows import load


def plot(report):
    stream = report["streams"]
    records = stream["history_series"]
    if not 2 <= len(records) <= 512:
        raise ValueError("expected paired metrics")
    rates = []
    for (t, a, _), (u, b, _) in zip(records, records[1:]):
        if u <= t or b < a:
            raise ValueError("invalid history series")
        rates.append((u, (b-a)*1000/(u-t)))
    low, high = records[0][0], records[-1][0]
    left = 88
    width = 880

    def x(t):
        return left+width*(t-low)/(high-low)

    panels = [("Durable optional fills / s", rates, 10),
              ("Retained ledgers", [(t, n) for t, _, n in records], None),
              ("Signed close arrival delay · ms", stream["relative_ms"], 750),
              ("Fresh local tip · 1 = available", stream["availability"], 1)]
    svg = ['<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1024 820" font-family="sans-serif" fill="#20354b">',
           '<rect width="1024" height="820" fill="#f7fafc"/>',
           '<text x="32" y="38" font-size="23" font-weight="bold">XRPLite · backfill and live synchronization</text>',
           '<text x="32" y="63" font-size="14">Elapsed minutes from first metrics sample. Orange dashes show thresholds. Red marks show missing observations.</text>']
    for i, (label, series, threshold) in enumerate(panels):
        top = 111+i*174
        values = [v for _, v in series if v is not None] + [threshold or 0]
        if not all(math.isfinite(v) for v in values):
            raise ValueError("invalid series")
        floor = min(values) if i == 1 and len(values) == 1 else min(0, min(values))
        if i == 1 and len(values) > 1:
            floor = min(values[:-1])
        ceil = max(floor+1, max(values))

        def y(v):
            return top+118*(ceil-v)/(ceil-floor)

        svg.append(f'<text x="{left}" y="{top-12}" font-size="16" font-weight="bold">{label}</text>')
        for v in [floor, ceil]:
            svg.append(f'<text x="78" y="{y(v)+4:.1f}" font-size="12" text-anchor="end">{v:,.1f}</text>')
            svg.append(f'<path d="M88 {y(v):.1f}h880" stroke="#cbd8e1"/>')
        if threshold is not None:
            svg.append(f'<path d="M88 {y(threshold):.1f}h880" stroke="#d87817" stroke-dasharray="6 4"/>')
        for t, v in series:
            if not low <= t <= high:
                continue
            if v is None:
                svg.append(f'<path d="M{x(t):.1f} {top}v118" stroke="#c34242"/>')
            else:
                svg.append(f'<circle cx="{x(t):.1f}" cy="{y(v):.1f}" r="2" fill="#00796b"/>')
    for j in range(7):
        svg.append(f'<text x="{left+width*j/6:.1f}" y="783" text-anchor="middle">{(high-low)*j/360000:.1f}</text>')
    svg.append("</svg>")

    def windows(seconds):
        results = []
        start = 0
        for i, (t, value, _) in enumerate(records):
            span = t-records[start][0]
            if span >= seconds*1000-1000:
                if span <= seconds*1000+16000:
                    results.append(round((value-records[start][1])*1000/span, 3))
                start = i
        return results

    return "\n".join(svg), dict(worst_sampled_minute=min(windows(60), default=None),
                               five_minute_rates=windows(300))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    drawing, summary = plot(load(args.report))
    with args.output.open("x") as out:
        out.write(drawing)
    print(json.dumps(summary))
