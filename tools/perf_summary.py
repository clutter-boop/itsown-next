#!/usr/bin/env python3
"""Summarize one game.log: python3 tools/perf_summary.py game.log

Compare runs: python3 tools/perf_summary.py game.log --baseline baseline.log
Gate regressions: add --check [--max-regression-pct 5].
Each file should contain one run. All logged windows, including startup
and loading, are included. The log has window quantiles, not frame samples:
window quantiles can be compared, but an exact run-wide 1% low cannot.
Single-interval stalls are reported separately using the meter's ms/frame.
"""

import argparse
from collections import Counter
from datetime import datetime
import math
from pathlib import Path
import re
from statistics import mean, median
import sys


MISSING = "not in log"
ANSI = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]")
TRACE = re.compile(r"^(\S+Z)\s+(?:TRACE|DEBUG|INFO|WARN|ERROR)\s+\S+:\s+(.*)$")
NUMBER = r"([\d.]+)"
PRESENTS = re.compile(
    rf"times between presents over (\d+) frames: shortest {NUMBER} ms, "
    rf"median {NUMBER}, 95th percentile {NUMBER}, 99th {NUMBER}, longest {NUMBER};"
)
FRAME_REPORT = re.compile(rf"^{NUMBER} fps, {NUMBER} ms/frame \({NUMBER} ms preparing: copies ")
DEVICE_ERROR = re.compile(
    r"^device removal:|\b(?:DXGI_ERROR_DEVICE_(?:HUNG|REMOVED|RESET)|0x887A000[567])\b",
    re.IGNORECASE,
)
COMMIT = re.compile(r"(\d+) MB committed of a limit of (\d+) MB")
CARD_MEMORY = re.compile(
    r"(?:the card, for this process: |the card's own memory in use )(\d+)"
    r"(?: MB)? (?:in use )?of a budget of (\d+)"
)
CARD_MEMORY_DEBUG = re.compile(r"^video memory as the system counts it, .+?: the card's own: budget (\d+) MB, in use (\d+) MB,")
SLOW = re.compile(
    r"submissions: a slow call: (.+?) (\d+) ms: (.*?); the PC: (.*?); "
    r"(\d+) more slow calls since the last line, the longest (\d+) ms"
)
CARD_TIMES = re.compile(
    rf"the card's time by what ran \(LARP_CARD_TIMES\), per frame over (\d+) frames: "
    rf"graphics queue {NUMBER} ms in \d+ kinds, compute queue {NUMBER} ms in \d+ kinds"
)
CARD_ENTRY = re.compile(rf"(.+) {NUMBER} \({NUMBER}, {NUMBER}\)")
UPLOAD = re.compile(
    rf"fed graphics heap: wrote {NUMBER} MB directly per frame, queued {NUMBER} MB for copies per frame"
)
FEATURES = {
    "DXIL survey": r"^DXIL survey: (.+?; shader models: [^;]*; with the console's XDAT table: [^;]+; not read: [^;]+)",
    "DXIL survey diagnostics": r"^DXIL survey diagnostics: (.+?); examples:",
    "By pool": r"\bby pool: ((?:[^;]+; ){2}[^;]+)",
    "Physical page work": r"\bphysical page work since the start: ([^;]+; the physical page table held [^;]+)",
    "Pipeline memory": r"^pipeline memory: (\d+ graphics .+)",
}


def memory_summary(samples):
    if not samples:
        return MISSING
    first, last = samples[0], samples[-1]
    used, limit = max(samples, key=lambda sample: sample[0])
    percent = f" ({used / limit:.1%})" if limit else ""
    return (
        f"peak {used:,}/{limit:,} MB{percent}; "
        f"start {first[0]:,}/{first[1]:,} to end {last[0]:,}/{last[1]:,} MB"
    )


def summarize(lines):
    return analyze(lines)[0]


def analyze(lines):
    dates, present_dates, presents = [], [], []
    has_interval_report = False
    frame_reports = 0
    single_gaps = []
    single_intervals = single_intervals_since_last = 0
    commit, card, slow_commit, slow_free = [], [], [], []
    slow_buckets, card_work = Counter(), Counter()
    slow_lines = slow_suppressed = slow_max = card_frames = 0
    queues = [0.0, 0.0]
    gaps = {"between lists": [], "between lists (compute queue)": []}
    card_clock, upload = [], []
    features, staging, defaults = {}, {}, {}
    texture_checks = Counter()
    metrics, device_errors = {}, set()

    for line in lines:
        msg = ANSI.sub("", line).strip()
        trace = TRACE.fullmatch(msg)
        timestamp = None
        if trace:
            stamp, msg = trace.groups()
            try:
                timestamp = datetime.fromisoformat(stamp[:-1] + "+00:00")
            except ValueError:
                pass
            else:
                dates.append(timestamp)

        device_errors.update(match[0].upper() for match in DEVICE_ERROR.finditer(msg))
        if match := PRESENTS.match(msg):
            frames, *values = match.groups()
            presents.append((int(frames), *map(float, values)))
            present_dates.append(timestamp)
            has_interval_report = True
            single_intervals += single_intervals_since_last
            single_intervals_since_last = 0
        elif match := FRAME_REPORT.match(msg):
            # The meter prints quantiles only for windows with at least two intervals.
            if not has_interval_report:
                if presents:
                    single_intervals_since_last += 1
                # After the first FPS report, a window with no quantiles had one present,
                # so the meter's last frame time estimates the missing present interval.
                if frame_reports:
                    single_gaps.append(float(match[2]))
            frame_reports += 1
            has_interval_report = False
        elif match := SLOW.match(msg):
            _, ms, buckets, pc, more, longest = match.groups()
            if int(ms) >= 100:
                slow_lines += 1
                slow_suppressed += int(more)
                slow_max = max(slow_max, int(ms), int(longest))
                for bucket in buckets.split(", "):
                    if part := re.fullmatch(r"(.+) (\d+) ms", bucket):
                        slow_buckets[part[1]] += int(part[2])
                if reading := COMMIT.search(pc):
                    sample = tuple(map(int, reading.groups()))
                    slow_commit.append(sample)
                    commit.append((timestamp, sample))
                if free := re.match(r"(\d+) MB free", pc):
                    slow_free.append(int(free[1]))
        elif match := CARD_TIMES.match(msg):
            frames = int(match[1])
            card_frames += frames
            for i in range(2):
                queues[i] += float(match[i + 2]) * frames
            entries = msg.partition("longest stretch in ms): ")[2].partition("; the draws of all pipelines")[0]
            for entry in entries.split("; "):
                if match := CARD_ENTRY.fullmatch(entry):
                    name, ms, _, longest = match.groups()
                    if name in gaps:
                        gaps[name].append((frames, float(ms), float(longest)))
                    elif not name.startswith("between lists"):
                        card_work[name] += float(ms) * frames
        elif match := re.match(rf"the card's clock per frame: nothing of ours queued {NUMBER} ms", msg):
            card_clock.append(float(match[1]))
        elif match := UPLOAD.match(msg):
            upload.append(tuple(map(float, match.groups())))
        elif msg.startswith("defaults:"):
            defaults.update((name, state) for state, name in re.findall(r"\b(on|off) \((LARP_\w+)=0\b", msg))
        elif msg.startswith("placed texture sizes:"):
            texture_checks["disagreed" if "queried as" in msg else "agreed"] += 1
            # Keep the fallback warning even if a later sample agrees.
            if "Placed texture sizes" not in features or "queried as" in msg:
                features["Placed texture sizes"] = msg.split(": ", 1)[1]
        elif msg.startswith("heap pass: on the submission thread"):
            features["Heap pass"] = "on the submission thread"

        if msg.startswith("memory: this process:") and (match := COMMIT.search(msg)):
            commit.append((timestamp, tuple(map(int, match.groups()))))
        if match := CARD_MEMORY.search(msg):
            card.append(tuple(map(int, match.groups())))
        elif match := CARD_MEMORY_DEBUG.match(msg):
            budget, used = map(int, match.groups())
            card.append((used, budget))
        for label, pattern in FEATURES.items():
            if match := re.search(pattern, msg):
                features[label] = match[1]
        for name, value in re.findall(r"; staging for ([^:]+): ([^;]+)", msg):
            staging[name] = value

    rows = {}
    frames = sum(window[0] for window in presents)
    rows["Run"] = f"{(max(dates) - min(dates)).total_seconds():,.1f} s of log" if len(dates) > 1 else MISSING
    rows["Frames reported"] = f"{frames:,} present intervals in {len(presents)} windows" if presents else MISSING
    rows["Average FPS"] = MISSING
    if len(present_dates) > 1 and all(present_dates):
        seconds = (present_dates[-1] - present_dates[0]).total_seconds()
        if seconds > 0:
            fps = (frames - presents[0][0] + single_intervals) / seconds
            metrics["Average FPS"] = fps
            rows["Average FPS"] = f"{fps:.2f} between first and last present reports"
    rows["Present gaps (ms)"] = rows["Windows with gap >100 ms"] = rows["Worst present gaps"] = rows["1% low"] = MISSING
    if presents:
        _, shortest, p50, p95, p99, maxima = zip(*presents)
        metrics["Present gap p50 (ms)"] = median(p50)
        metrics["Present gap p95 (ms)"] = median(p95)
        spikes = sum(value > 100 for value in maxima)
        rows["Present gaps (ms)"] = (
            f"min {min(shortest):.1f}; median window p50/p95/p99 "
            f"{median(p50):.1f}/{median(p95):.1f}/{median(p99):.1f}"
        )
        rows["Windows with gap >100 ms"] = f"{spikes} of {len(presents)} ({spikes / len(presents):.1%})"
        worst = ", ".join(f"{ms / 1000:.2f} s" for ms in sorted(maxima, reverse=True)[:3])
        rows["Worst present gaps"] = f"{worst} (largest window maxima)"
        if min(p99) > 0:
            fps_lows = [1000 / gap for gap in p99]
            metrics["1% low FPS proxy"] = median(fps_lows)
            rows["1% low"] = (
                f"exact not in log; FPS proxy (1000/window p99): "
                f"median {median(fps_lows):.2f}, worst {min(fps_lows):.2f}"
            )
    rows["Single-interval stalls (>100 ms)"] = MISSING
    if frame_reports > 1:
        stalls = sum(ms > 100 for ms in single_gaps)
        rows["Single-interval stalls (>100 ms)"] = f"{stalls} of {len(single_gaps)}"
        if single_gaps:
            rows["Single-interval stalls (>100 ms)"] += f"; worst ~{max(single_gaps) / 1000:.2f} s (from meter ms/frame)"
    rows["Slow calls >=100 ms"] = (
        f"at least {slow_lines + slow_suppressed:,} ({slow_lines:,} detailed, {slow_suppressed:,} rate-limited); "
        f"longest {slow_max:,} ms" if slow_lines else MISSING
    )
    rows["Dominant slow-call buckets (logged only)"] = (
        "; ".join(f"{name} {ms:,} ms" for name, ms in slow_buckets.most_common(3)) or MISSING
    )
    rows["PC commit at slow calls"] = memory_summary(slow_commit)
    if slow_free:
        rows["PC commit at slow calls"] += f"; min free RAM {min(slow_free):,} MB"
    if all(timestamp is not None for timestamp, _ in commit):
        commit.sort(key=lambda observation: observation[0])
    commit_samples = [sample for _, sample in commit]
    rows["System commit / limit"] = memory_summary(commit_samples)
    growths = [b - a for (_, a), (_, b) in zip(commit_samples, commit_samples[1:]) if b > a]
    rows["Pagefile growth (commit limit increases)"] = MISSING
    if len(commit) > 1:
        sizes = ", ".join(f"+{mb:,}" for mb in growths)
        rows["Pagefile growth (commit limit increases)"] = f"{len(growths)}" + (f": {sizes} MB" if growths else "")
    rows["Card memory / budget"] = memory_summary(card)
    rows["GPU queue time"] = (
        f"graphics {queues[0] / card_frames:.2f}, compute {queues[1] / card_frames:.2f} ms/frame"
        if card_frames else MISSING
    )
    gap_summary = []
    for queue, entries in zip(("graphics", "compute"), gaps.values()):
        if entries:
            avg = sum(n * ms for n, ms, _ in entries) / sum(n for n, _, _ in entries)
            gap_summary.append(
                f"{queue} {avg:.2f} ms/frame, longest {max(end for _, _, end in entries):.1f} ms "
                f"({len(entries)} reporting windows)"
            )
    rows["GPU idle gaps between lists"] = "; ".join(gap_summary) or MISSING
    rows["Both queues idle (card clock)"] = (
        f"{mean(card_clock):.2f} ms/frame (mean of reported samples)" if card_clock else MISSING
    )
    rows["Card times top work (logged lower bounds)"] = (
        "; ".join(f"{name} {ms / card_frames:.2f} ms/frame" for name, ms in card_work.most_common(3)) or MISSING
    )
    rows["Upload heap"] = MISSING
    if upload:
        direct, copies = zip(*upload)
        rows["Upload heap"] = (
            f"direct {mean(direct):.2f}, queued copies {mean(copies):.2f} MB/frame (mean of reported samples)"
        )
    rows["Defaults"] = ", ".join(f"{name}: {state}" for name, state in defaults.items()) or MISSING
    for label in FEATURES:
        rows[label] = features.get(label, MISSING)
    rows["Placed texture sizes"] = MISSING
    if texture_checks:
        rows["Placed texture sizes"] = (
            f"{texture_checks['agreed']} agreed, {texture_checks['disagreed']} disagreed; "
            f"{features['Placed texture sizes']}"
        )
    rows["Staging"] = "; ".join(f"{name}: {value}" for name, value in staging.items()) or MISSING
    rows["Heap pass"] = features.get("Heap pass", MISSING)
    return rows, metrics, device_errors


def read_log(path):
    with path.open(encoding="utf-8-sig", errors="replace") as log:
        return analyze(log)


def regressions(baseline, current, device_errors, limit):
    failures = []
    if device_errors:
        failures.append("candidate GPU errors: " + ", ".join(sorted(device_errors)))
    if not baseline:
        failures.append("no comparable performance metrics in baseline")
    for label, before in baseline.items():
        after = current.get(label)
        if after is None:
            failures.append(f"{label}: missing from candidate")
            continue
        delta = (before - after) if label.endswith(("FPS", "FPS proxy")) else (after - before)
        if delta <= 0:
            continue
        pct = 100 * delta / before if before > 0 else math.inf
        if pct > limit and not math.isclose(pct, limit, rel_tol=1e-12):
            failures.append(f"{label}: {before:.4g} -> {after:.4g} ({pct:.2f}% worse)")
    return failures


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("log", type=Path, help="game.log to summarize")
    parser.add_argument("--baseline", type=Path, help="baseline game.log to compare against")
    parser.add_argument("--check", action="store_true", help="fail on regressions relative to --baseline")
    parser.add_argument("--max-regression-pct", type=float, default=5.0,
                        help="allowed worsening per metric in --check mode (default: 5)")
    args = parser.parse_args()
    if args.check and args.baseline is None:
        parser.error("--check requires --baseline")
    if not math.isfinite(args.max_regression_pct) or args.max_regression_pct < 0:
        parser.error("--max-regression-pct must be finite and non-negative")
    try:
        current, metrics, device_errors = read_log(args.log)
        baseline, baseline_metrics, _ = read_log(args.baseline) if args.baseline else (None, {}, set())
    except OSError as error:
        parser.error(str(error))
    if args.check:
        failures = regressions(baseline_metrics, metrics, device_errors, args.max_regression_pct)
        if failures:
            print(f"Performance check failed (limit {args.max_regression_pct:g}%): "
                  + "; ".join(failures), file=sys.stderr)
            return 1
    if baseline is None:
        for label, value in current.items():
            print(f"- **{label}:** {value}")
    else:
        print("| Metric | Baseline | Current |")
        print("| --- | --- | --- |")
        for label, value in current.items():
            before, after = (cell.replace("|", r"\|") for cell in (baseline[label], value))
            print(f"| {label} | {before} | {after} |")
    return 0


if __name__ == "__main__":
    sys.stdout.reconfigure(errors="backslashreplace")
    sys.exit(main())
