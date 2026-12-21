#!/usr/bin/env python3
"""Run the form-fill job in pairs, one tool after the other, in a random but balanced order."""

from __future__ import annotations

import argparse
import json
import os
import random
import shutil
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

PAIRED_DIR = Path(__file__).resolve().parent
SUITE_DIR = PAIRED_DIR.parent
BENCH_DIR = SUITE_DIR.parent
sys.path.insert(0, str(SUITE_DIR))

from harness.run_suite import redact  # noqa: E402
from harness.serve_fixtures import FixtureServer, fixture_data_url  # noqa: E402
from harness.skyvern_session import SkyvernSession  # noqa: E402

BACKENDS = ("rustwright", "playwright")
FORM = "job_form.html"
DEMO_ENV_KEYS = ("BENCH_WINDOW_ARGS", "BENCH_SKIP_PROBE")


def orders(pairs: int, seed: int) -> list[tuple[str, str]]:
    plan = [BACKENDS if i % 2 == 0 else BACKENDS[::-1] for i in range(pairs)]
    random.Random(seed).shuffle(plan)
    return plan


def job_environment(url: str, **extra: str) -> dict[str, str]:
    # Only the selected mode should set these workload options.
    overrides = (
        "CDP_URL", "CDP_CONNECT_HEADERS", "BENCH_SKIP_UPLOADS", "HEADED", "SKYVERN_CLOUD_API_KEY", *DEMO_ENV_KEYS,
        "SKYVERN_SESSION", "BENCH_WORKLOAD",
    )
    environment = {
        **{name: value for name, value in os.environ.items() if name not in overrides},
        "BENCH_JOB_URL": url,
        "BENCH_FIELD_CONFIG": str(SUITE_DIR / "field_map.offline_copy.json"),
        "BENCH_PROBE_REPS": "0",
        "BENCH_PAUSE_SCALE": "0",
        **extra,
    }
    return environment


def run_job(python: str, environment: dict[str, str], secrets: list[str]) -> dict:
    """One fresh process. ``wall_ms`` runs from process start to process exit."""
    with tempfile.TemporaryDirectory() as out:
        started = time.perf_counter()
        try:
            done = subprocess.run(
                [python, str(SUITE_DIR / "fill_form.py")],
                env={**environment, "OUT_DIR": out}, cwd=SUITE_DIR,
                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=240,
            )
        except subprocess.TimeoutExpired:
            return {"ok": False, "error": "timeout after 240 s"}
        wall_ms = (time.perf_counter() - started) * 1000
        if done.returncode != 0:
            return {"ok": False, "wall_ms": wall_ms, "error": redact(done.stdout[-900:], secrets)}
        timings = json.loads((Path(out) / "timings.json").read_text())
    keep = ("launch_ms", "navigation_ms", "fill_ms", "total_ms", "fields_filled", "library_probe")
    return {"ok": True, "wall_ms": wall_ms, **{key: timings[key] for key in keep}}


def cold(args) -> list[dict]:
    records = []
    with FixtureServer(0) as server:
        url = server.fixture_url(FORM)
        for pair, order in enumerate([BACKENDS, *orders(args.pairs, args.seed)]):
            for position, backend in enumerate(order):
                env = job_environment(url, BACKEND=backend)
                records.append({"pair": pair, "position": position, "backend": backend,
                                "warmup": pair == 0, **run_job(args.python[backend], env, [])})
    return records


def warm(args) -> list[dict]:
    records = []
    with FixtureServer(0) as server:
        workers = {}
        for backend in BACKENDS:
            env = job_environment(server.fixture_url(FORM), BACKEND=backend)
            workers[backend] = subprocess.Popen(
                [args.python[backend], str(PAIRED_DIR / "warm_worker.py")], env=env, cwd=SUITE_DIR,
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
            )
            hello = json.loads(workers[backend].stdout.readline())
            print("warm worker", json.dumps(hello), flush=True)
            records.append({"hello": hello, "backend": backend})
        warmups = [BACKENDS] * 3
        for pair, order in enumerate([*warmups, *orders(args.pairs, args.seed + 1)]):
            for position, backend in enumerate(order):
                worker = workers[backend]
                worker.stdin.write("run\n")
                worker.stdin.flush()
                reply = json.loads(worker.stdout.readline())
                records.append({"pair": pair, "position": position, "backend": backend,
                                "warmup": pair < len(warmups), **reply})
        for worker in workers.values():
            worker.stdin.write("stop\n")
            worker.stdin.flush()
            worker.wait(timeout=30)
    return records


def distance(args) -> list[dict]:
    """The same job with every browser message delayed, as with a browser in another place."""
    return share(args, one_way_delay_s=0.0275, skip_uploads="1", seed_offset=6)


def share(args, one_way_delay_s: float = 0.0, skip_uploads: str = "0", seed_offset: int = 2) -> list[dict]:
    from cdp_tap import BrowserTap

    records = []
    with FixtureServer(0) as server:
        url = server.fixture_url(FORM)
        for pair, order in enumerate([BACKENDS, *orders(args.pairs, args.seed + seed_offset)]):
            for position, backend in enumerate(order):
                with BrowserTap(os.environ["BENCH_CHROMIUM_EXECUTABLE"], one_way_delay_s) as tap:
                    env = job_environment(url, BACKEND=backend, CDP_URL=tap.address, BENCH_SKIP_UPLOADS=skip_uploads)
                    result = run_job(args.python[backend], env, [])
                records.append({"pair": pair, "position": position, "backend": backend,
                                "warmup": pair == 0, **result, **tap.report()})
    return records


def remote(args) -> list[dict]:
    url = fixture_data_url(FORM)

    def one_pair(item: tuple[int, tuple[str, str]]) -> list[dict]:
        pair, order = item
        rows = []
        for position, backend in enumerate(order):
            row = {"pair": pair, "position": position, "backend": backend, "warmup": False}
            try:
                with SkyvernSession() as session:
                    headers = session.cdp_headers
                    secrets = [session.browser_address, *headers.values()]
                    env = job_environment(
                        url, BACKEND=backend, CDP_URL=session.browser_address,
                        CDP_CONNECT_HEADERS=json.dumps(headers), BENCH_SKIP_UPLOADS="1",
                        BENCH_PROBE_REPS="20" if pair < 0 else "0",
                    )
                    row.update(run_job(args.python[backend], env, secrets))
            except Exception as error:
                row.update({"ok": False, "error": redact(f"{type(error).__name__}: {error}", [])})
            row["probe_run"] = pair < 0
            rows.append(row)
        return rows

    plan = [(-1, BACKENDS), (-2, BACKENDS[::-1]), *enumerate(orders(args.pairs, args.seed + 3), start=1)]
    with ThreadPoolExecutor(max_workers=args.concurrency) as pool:
        return [row for rows in pool.map(one_pair, plan) for row in rows]


def suite(args) -> list[dict]:
    """The small tasks of the repository's ``equivalent`` suite, in a warm browser."""
    sys.path.insert(0, str(BENCH_DIR))
    from automation_cases import BENCHMARK_CASES

    def run_suite(backend: str, names: list[str], iterations: int) -> subprocess.CompletedProcess:
        command = [args.python[backend], str(BENCH_DIR / "run_benchmarks.py"), "--impl", backend,
                   "--suite", "equivalent", "--lifecycle", "warm-browser", "--iterations", str(iterations),
                   "--reference-path", tempfile.gettempdir(), "--json",
                   *(part for name in names for part in ("--case", name))]
        return subprocess.run(command, cwd=tempfile.gettempdir(), text=True, capture_output=True, env={
            **{name: value for name, value in os.environ.items() if name not in DEMO_ENV_KEYS},
            "BENCHMARK_CHROMIUM_EXECUTABLE": os.environ["BENCH_CHROMIUM_EXECUTABLE"]})

    # Some cases assert behavior of an older reference release. Time only the cases that pass on both tools.
    names = []
    for name in (case.__name__ for case in BENCHMARK_CASES):
        failed = {b: done.stderr.strip().splitlines()[-1][:200] for b in BACKENDS
                  if (done := run_suite(b, [name], 1)).returncode}
        print("case", name, "FAILS " + json.dumps(failed) if failed else "passes on both", flush=True)
        if not failed:
            names.append(name)
    records = []
    for pair, order in enumerate([BACKENDS, *orders(args.pairs, args.seed + 4)]):
        for position, backend in enumerate(order):
            done = run_suite(backend, names, 5)
            row = {"pair": pair, "position": position, "backend": backend, "warmup": pair == 0}
            if done.returncode:
                row.update({"ok": False, "error": done.stderr[-900:]})
            else:
                result = json.loads(done.stdout)
                row.update({"ok": True, "total_ms": result["total_mean_ms"],
                            "browser_version": result["metadata"]["browser_version"],
                            "cases": {name: value["mean_ms"] for name, value in result["cases"].items()}})
            records.append(row)
            print(pair, backend, row.get("total_ms") or row.get("error"), flush=True)
    return records


def recorded_fast(args) -> list[dict]:
    """Visible browser and screen recording, without the scripted pauses."""
    return recorded(args, pause_scale="0", folder="recordings_fast", seed_offset=7)


def demo(args) -> list[dict]:
    """Recording for the demo GIF: both tools get the same window size, and no probe button is drawn."""
    return recorded(
        args, pause_scale="0", folder="recordings_demo", seed_offset=8,
        BENCH_WINDOW_ARGS="--window-size=500,680 --window-position=10,10", BENCH_SKIP_PROBE="1",
    )


def recorded(
    args, pause_scale: str = "1", folder: str = "recordings", seed_offset: int = 5, **extra: str,
) -> list[dict]:
    """The demo protocol: visible browser, scripted pauses, screen recording, memory samples."""
    records = []
    root = args.output.parent / folder
    root.mkdir(parents=True, exist_ok=True)
    with FixtureServer(0) as server:
        url = server.fixture_url(FORM)
        for pair, order in enumerate([BACKENDS, *orders(args.pairs, args.seed + seed_offset)]):
            for position, backend in enumerate(order):
                run_dir = root / f"{pair:02d}-{backend}"
                env = job_environment(
                    url, BACKEND=backend, BENCH_PAUSE_SCALE=pause_scale, BENCH_OUTPUT_ROOT=str(root), **extra,
                )
                done = subprocess.run(
                    [args.python[backend], str(SUITE_DIR / "harness/measure.py"), "--backend", backend,
                     "--output", str(run_dir), "--record"], env=env, cwd=SUITE_DIR,
                )
                row = {"pair": pair, "position": position, "backend": backend, "warmup": pair == 0}
                if done.returncode:
                    log = run_dir / "run.log"
                    row.update({"ok": False, "error": log.read_text(errors="replace")[-900:] if log.is_file() else ""})
                else:
                    timings = json.loads((run_dir / "timings.json").read_text())
                    row.update({"ok": True, "wall_ms": float((run_dir / "wall_time.txt").read_text()) * 1000,
                                **{key: timings[key] for key in ("launch_ms", "navigation_ms", "fill_ms", "total_ms",
                                                                 "scripted_pause_ms", "fields_filled")}})
                if pair != 1:
                    shutil.rmtree(run_dir / "screenshots", ignore_errors=True)
                records.append(row)
    return records


MODES = {"cold": cold, "warm": warm, "share": share, "remote": remote, "suite": suite,
         "recorded": recorded, "recorded_fast": recorded_fast, "demo": demo, "distance": distance}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=MODES)
    parser.add_argument("--pairs", type=int, default=40)
    parser.add_argument("--seed", type=int, default=20261217)
    parser.add_argument("--concurrency", type=int, default=3)
    parser.add_argument("--python-rustwright", required=True)
    parser.add_argument("--python-playwright", required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    args.python = {"rustwright": args.python_rustwright, "playwright": args.python_playwright}
    args.output = args.output.resolve()
    args.output.parent.mkdir(parents=True, exist_ok=True)
    records = MODES[args.mode](args)
    args.output.write_text(json.dumps({"mode": args.mode, "seed": args.seed, "records": records}, indent=1) + "\n")
    failed = [record for record in records if record.get("ok") is False]
    for record in failed[:6]:
        print("FAILED", record["backend"], record["pair"], record.get("error", "")[-700:], flush=True)
    print(f"{args.mode}: {len(records)} records, {len(failed)} failed", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
