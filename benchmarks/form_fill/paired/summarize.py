#!/usr/bin/env python3
"""Summarize paired runs: median, middle half, ratio with a 95% interval, and failures."""

from __future__ import annotations

import json
import random
import statistics
import sys
from pathlib import Path

METRICS = {
    "cold": ["wall_ms", "launch_ms", "navigation_ms", "fill_ms", "total_ms"],
    "warm": ["total_ms", "open_ms", "navigation_ms", "fill_ms", "close_ms"],
    "share": ["total_ms", "span_ms", "browser_ms", "commands"],
    "remote": ["wall_ms", "launch_ms", "navigation_ms", "fill_ms", "total_ms"],
    "suite": ["total_ms"],
    "distance": ["wall_ms", "launch_ms", "navigation_ms", "fill_ms", "total_ms", "commands"],
    "demo": ["wall_ms", "launch_ms", "navigation_ms", "fill_ms", "total_ms"],
    "recorded_fast": ["wall_ms", "launch_ms", "navigation_ms", "fill_ms", "total_ms"],
    "recorded": ["wall_ms", "launch_ms", "navigation_ms", "fill_ms", "total_ms", "scripted_pause_ms"],
}


def quartiles(values: list[float]) -> tuple[float, float, float]:
    if len(values) < 2:
        return values[0], values[0], values[0]
    low, middle, high = statistics.quantiles(values, n=4, method="inclusive")
    return low, middle, high


def interval(pairs: list[tuple[float, float]], rounds: int = 5000) -> tuple[float, float]:
    source = random.Random(1)
    ratios = []
    for _ in range(rounds):
        sample = [pairs[source.randrange(len(pairs))] for _ in pairs]
        ratios.append(statistics.median(p for _, p in sample) / statistics.median(r for r, _ in sample))
    ratios.sort()
    return ratios[int(rounds * 0.025)], ratios[int(rounds * 0.975)]


def main() -> None:
    for path in map(Path, sys.argv[1:]):
        data = json.loads(path.read_text())
        rows = [r for r in data["records"] if "pair" in r and not r["warmup"] and not r.get("probe_run")]
        for probe in (r for r in data["records"] if r.get("probe_run")):
            print("probe", probe["backend"], json.dumps(probe.get("library_probe")), probe.get("error", ""))
        failures = {b: sum(1 for r in rows if r["backend"] == b and not r["ok"]) for b in ("rustwright", "playwright")}
        by_pair: dict[int, dict[str, dict]] = {}
        for row in rows:
            if row["ok"]:
                by_pair.setdefault(row["pair"], {})[row["backend"]] = row
        complete = [p for p in by_pair.values() if len(p) == 2]
        print(f"\n## {data['mode']}: {len(complete)} complete pairs; failures {failures}")
        if not complete:
            continue
        print("metric | rustwright median (middle half) | playwright median (middle half) | playwright / rustwright [95%] | rustwright lower in")
        for metric in METRICS[data["mode"]]:
            pairs = [(p["rustwright"][metric], p["playwright"][metric]) for p in complete]
            r, w = quartiles([a for a, _ in pairs]), quartiles([b for _, b in pairs])
            if r[1] == 0:
                continue
            low, high = interval(pairs)
            print(f"{metric} | {r[1]:.1f} ({r[0]:.1f} to {r[2]:.1f}) | {w[1]:.1f} ({w[0]:.1f} to {w[2]:.1f}) | "
                  f"{w[1] / r[1]:.3f} [{low:.3f}, {high:.3f}] | {sum(a < b for a, b in pairs)}/{len(pairs)}")
        if data["mode"] == "share":
            for backend in ("rustwright", "playwright"):
                values = [100 * p[backend]["browser_ms"] / p[backend]["total_ms"] for p in complete]
                print(f"browser share of the job, {backend}: {statistics.median(values):.1f}% "
                      f"(min {min(values):.1f}, max {max(values):.1f})")
        if data["mode"] == "suite":
            for case in complete[0]["rustwright"]["cases"]:
                r = statistics.median(p["rustwright"]["cases"][case] for p in complete)
                w = statistics.median(p["playwright"]["cases"][case] for p in complete)
                print(f"  {case} | {r:.1f} | {w:.1f} | {w / r:.3f}")


if __name__ == "__main__":
    main()
