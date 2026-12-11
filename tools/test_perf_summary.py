"""Run with python3 -B -m unittest discover -s tools."""

from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from perf_summary import MISSING, summarize


class PerfSummaryTests(unittest.TestCase):
    def test_present_windows_and_commit_limit_steps(self):
        gap = (
            "times between presents over 150 frames: shortest 0.7 ms, median 33.1, "
            "95th percentile 34.0, 99th 40.0, longest {}; change from one to the next:"
        )
        report = " INFO larp_gpu::host: "
        memory = (
            "memory: this process: not known; the PC: 600 MB free of 32000 MB, "
            "{} MB committed of a limit of {} MB; the card, for this process: 900 MB in use of a budget of 1000 MB"
        )
        rows = summarize([
            "\x1b[2m2026-12-06T17:02:10.012345Z\x1b[0m" + report + gap.format("100.0"),
            "2026-12-06T17:02:15.012345Z" + report + gap.format("1871.4"),
            memory.format(39000, 40000),
            memory.format(39500, 41000),
            memory.format(40000, 41000),
        ])
        self.assertEqual(rows["Windows with gap >100 ms"], "1 of 2 (50.0%)")
        self.assertTrue(rows["Worst present gaps"].startswith("1.87 s"))
        self.assertTrue(rows["Average FPS"].startswith("30.00"))
        self.assertIn("median 25.00", rows["1% low"])
        self.assertEqual(rows["Pagefile growth (commit limit increases)"], "1: +1,000 MB")
        self.assertIn("peak 900/1,000 MB (90.0%)", rows["Card memory / budget"])
        self.assertEqual(rows["Slow calls >=100 ms"], MISSING)

    def test_commit_census_is_a_companion_to_the_existing_memory_sample(self):
        memory = (
            "memory: this process: 25000 MB committed (private), 16000 MB of it in physical memory, peak 25500 MB; "
            "the PC: 600 MB free of 32000 MB, 40000 MB committed of a limit of 41000 MB; "
            "the card, for this process: 900 MB in use of a budget of 1000 MB"
        )
        census = (
            "memory commit census: private commit 25000 MiB, total working set 16000 MiB, private working set unknown; "
            "streaming arena: 8192 MiB reserved, 2048 MiB process-private commit (allocator-accounted), "
            "1024 MiB discarded/reset since the start (cumulative, left committed at discard/reset, not live reclaimable)"
        )
        defaults = "defaults: the memory commit census on (LARP_COMMIT_CENSUS=0)"
        rows = summarize([defaults, memory, census])
        self.assertEqual(rows, summarize([defaults, memory]))
        extended = census + "; shadow snapshots: 174 MiB active, 512 MiB idle (buffer capacity)"
        self.assertEqual(rows, summarize([defaults, memory, extended]))
        self.assertIn("LARP_COMMIT_CENSUS: on", rows["Defaults"])
        self.assertIn("peak 40,000/41,000 MB", rows["System commit / limit"])

    def test_compressed_pipeline_memory(self):
        line = ("2 graphics and mesh host pipelines and 3 compute host pipelines live "
                "(driver bytes not known, 0 tag refusals since the start); the layer keeps "
                "6 shader containers (1.0 MB) and 5 translations (2.0 MB of host code, 1.1 MB stored in RAM)")
        rows = summarize([
            "defaults: retained DXIL packed in RAM on (LARP_DXIL_COMPRESS=0)",
            f"pipeline memory: {line}",
        ])
        self.assertEqual(rows["Pipeline memory"], line)
        self.assertIn("LARP_DXIL_COMPRESS: on", rows["Defaults"])

    def test_shared_creation_list_shaders_default(self):
        rows = summarize(["defaults: queued creation-list shader containers shared on (LARP_SHARE_CREATED_SHADERS=0)"])
        self.assertIn("LARP_SHARE_CREATED_SHADERS: on", rows["Defaults"])

    def test_streamed_creation_list_shader_index_default(self):
        for state in ("on", "off"):
            rows = summarize([f"defaults: the creation-list shader index streamed {state} (LARP_STREAM_SHADER_INDEX=0)"])
            self.assertIn(f"LARP_STREAM_SHADER_INDEX: {state}", rows["Defaults"])

    def test_streamed_full_history_shader_containers_default(self):
        for state in ("on", "off"):
            rows = summarize([f"defaults: full-history shader containers streamed {state} (LARP_STREAM_SHADER_READ=0)"])
            self.assertIn(f"LARP_STREAM_SHADER_READ: {state}", rows["Defaults"])

    def test_current_telemetry(self):
        rows = summarize([
            "defaults: the submission thread on (LARP_SUBMIT_THREAD=0 turns it off), "
            "the heap pass on it off (LARP_HEAP_PASS_SUBMIT=0)",
            "submissions: a slow call: the title's present 100 ms: host calls 70 ms, release_held 30 ms; "
            "the PC: 820 MB free, 42000 MB committed of a limit of 43000 MB; "
            "2 more slow calls since the last line, the longest 130 ms",
            "the card's time by what ran (LARP_CARD_TIMES), per frame over 20 frames: "
            "graphics queue 17.00 ms in 2 kinds, compute queue 2.50 ms in 1 kinds, 0.0 marks not taken (list full); "
            "the heaviest as ms a frame (stretches a frame, the longest stretch in ms): "
            "between lists 4.000 (3.0, 25.000); between lists: a submission not yet sent 3.500 (2.0, 20.000); "
            "dispatches: compute 01234567 (compute queue) 2.500 (1.0, 3.000); the draws of all pipelines",
            "the card's time by what ran (LARP_CARD_TIMES), per frame over 10 frames: "
            "graphics queue 20.00 ms in 2 kinds, compute queue 1.00 ms in 1 kinds, 0.0 marks not taken (list full); "
            "the heaviest as ms a frame (stretches a frame, the longest stretch in ms): "
            "between lists 1.000 (1.0, 2.000); the draws of all pipelines",
            "the layer's memory on the host device, MB: on the card 939; staging for the fed graphics heap: "
            "1 active, 2 idle, 3 high-water arenas, 4 current arena reuses since the start; "
            "by pool: ordinary: 0 empty; render and depth targets: 1 partial; small: 0 full; since the last line:",
            "fed graphics heap: wrote 23.65 MB directly per frame, queued 4.10 MB for copies per frame",
            "DXIL survey: 67 shaders read (pixel 67); shader models: 6.0 67; with the console's XDAT table: 13; "
            "not read: none; GFX10 programs by wave size: none",
            "DXIL survey diagnostics: XDAT entries by kind: 0x01 2; unread program bitcode range: none; "
            "first LLVM magic minus declared start: none; examples: none",
            "pipeline memory: 2 graphics and mesh host pipelines and 3 compute host pipelines live",
            "physical page work since the start: 6 first-view commit attempts (0 refused), 2.0 MB newly committed, "
            "1.50 ms in Windows commit calls; the physical page table held 8 times for 1.80 ms (longest 1.50 ms)",
            "placed texture sizes: ordinary allocation of 128 bytes queried as 256 bytes; "
            "using the device query for all placements",
            "placed texture sizes: small sample agreed at 1024 bytes",
            "heap pass: on the submission thread (LARP_HEAP_PASS_SUBMIT=0 turns it off)",
        ])
        self.assertIn("at least 3 (1 detailed, 2 rate-limited); longest 130 ms", rows["Slow calls >=100 ms"])
        self.assertTrue(rows["Dominant slow-call buckets (logged only)"].startswith("host calls 70 ms"))
        self.assertIn("min free RAM 820 MB", rows["PC commit at slow calls"])
        self.assertEqual(rows["GPU queue time"], "graphics 18.00, compute 2.00 ms/frame")
        self.assertIn("graphics 3.00 ms/frame, longest 25.0 ms", rows["GPU idle gaps between lists"])
        self.assertIn("compute 01234567 (compute queue) 1.67 ms/frame", rows["Card times top work (logged lower bounds)"])
        self.assertIn("LARP_HEAP_PASS_SUBMIT: off", rows["Defaults"])
        self.assertIn("1 agreed, 1 disagreed; ordinary allocation", rows["Placed texture sizes"])
        for label in ("DXIL survey", "DXIL survey diagnostics", "By pool", "Physical page work",
                      "Pipeline memory", "Staging", "Heap pass", "Upload heap"):
            self.assertNotEqual(rows[label], MISSING, label)

    def test_even_number_of_windows_uses_median_of_fps_proxies(self):
        rows = summarize([
            "times between presents over 150 frames: shortest 0.7 ms, median 33.1, "
            f"95th percentile 34.0, 99th {p99:.1f}, longest 150.0;"
            for p99 in (40, 100)
        ])
        self.assertIn("median 17.50, worst 10.00", rows["1% low"])

    def test_dxil_survey_retains_unread_counts_when_no_models_are_known(self):
        report = "7 shaders read (); shader models: ; with the console's XDAT table: 0; not read: bad container 7"
        rows = summarize(["DXIL survey: " + report + "; GFX10 programs by wave size: "])
        self.assertEqual(rows["DXIL survey"], report)

    def test_commit_growth_includes_later_slow_call_snapshot(self):
        rows = summarize([
            "2026-12-06T17:02:20.000000Z INFO larp_gpu::submitzones: submissions: a slow call: "
            "host calls 100 ms: host calls 100 ms; the PC: 800 MB free, 42000 MB committed of a limit of 43000 MB; "
            "0 more slow calls since the last line, the longest 0 ms",
            "2026-12-06T17:02:10.000000Z INFO larp_gpu::host: memory: this process: not known; the PC: "
            "700 MB free of 32000 MB, 40500 MB committed of a limit of 41000 MB; the card, for this process: not known",
        ])
        self.assertEqual(rows["Pagefile growth (commit limit increases)"], "1: +2,000 MB")
        self.assertIn("peak 42,000/43,000 MB", rows["System commit / limit"])

    def test_card_memory_peak_includes_swap_chain_samples(self):
        rows = summarize([
            "memory: this process: not known; the PC: not known; the card, for this process: "
            "900 MB in use of a budget of 1000 MB",
            "2026-12-06T17:02:10.000000Z DEBUG larp_gpu::host: video memory as the system counts it, "
            "right after the swap chain is made: the card's own: budget 1100 MB, in use 1000 MB, 800 MB could still be "
            "reserved, 0 MB reserved; the PC's shared with the card: budget 2000 MB, in use 1900 MB, "
            "500 MB could still be reserved, 0 MB reserved",
        ])
        self.assertIn("peak 1,000/1,100 MB", rows["Card memory / budget"])

    def test_average_fps_counts_single_interval_windows_between_gap_reports(self):
        trace = "2026-12-06T17:02:{:02d}.000000Z INFO larp_gpu::host: "
        gap = (
            "times between presents over 149 frames: shortest 0.7 ms, median 33.1, "
            "95th percentile 34.0, 99th 40.0, longest 80.0;"
        )
        fps = "0.2 fps, 5000.0 ms/frame (0.2 ms preparing: copies 0.0 ms 0.0 MB;"
        rows = summarize([
            trace.format(10) + gap,
            trace.format(10) + fps,
            trace.format(15) + fps,
            trace.format(20) + gap,
            trace.format(20) + fps,
            trace.format(25) + fps,
        ])
        self.assertEqual(rows["Average FPS"], "15.00 between first and last present reports")
        self.assertEqual(rows["Frames reported"], "298 present intervals in 2 windows")

    def test_single_interval_stalls_are_reported_separately_from_window_quantiles(self):
        rows = summarize([
            "30.0 fps, 33.3 ms/frame (0.2 ms preparing: copies 0.0 ms 0.0 MB;",
            "times between presents over 149 frames: shortest 0.7 ms, median 33.1, "
            "95th percentile 34.0, 99th 40.0, longest 80.0;",
            "30.0 fps, 33.3 ms/frame (0.2 ms preparing: copies 0.0 ms 0.0 MB;",
            "0.1 fps, 8000.0 ms/frame (0.2 ms preparing: copies 0.0 ms 0.0 MB;",
        ])
        self.assertEqual(rows["Windows with gap >100 ms"], "0 of 1 (0.0%)")
        self.assertEqual(rows["Single-interval stalls (>100 ms)"], "1 of 1; worst ~8.00 s (from meter ms/frame)")


class PerfCheckTests(unittest.TestCase):
    def run_check(self, baseline, candidate, *options):
        with tempfile.TemporaryDirectory() as directory:
            before = Path(directory) / "before.log"
            after = Path(directory) / "after.log"
            before.write_text(baseline, encoding="utf-8")
            after.write_text(candidate, encoding="utf-8")
            return subprocess.run(
                [sys.executable, "-B", str(Path(__file__).with_name("perf_summary.py")),
                 str(after), "--check", "--baseline", str(before), *options],
                capture_output=True, text=True, check=False,
            )

    @staticmethod
    def log(frames=100, p50=20, p95=25, p99=40):
        return "".join(
            f"2026-12-06T17:02:{second:02d}.000000Z INFO larp_gpu::host: "
            f"times between presents over {frames} frames: shortest 10 ms, median {p50}, "
            f"95th percentile {p95}, 99th {p99}, longest 80;\n"
            for second in (10, 12)
        )

    def test_regressions_fail_above_threshold_but_not_at_threshold(self):
        baseline = self.log()
        boundary = self.run_check(baseline, self.log(frames=95, p50=21))
        self.assertEqual(boundary.returncode, 0, boundary.stderr)
        candidate = self.log(frames=90, p50=22, p95=28, p99=45)
        failed = self.run_check(baseline, candidate)
        self.assertEqual(failed.returncode, 1)
        for metric in ("Average FPS", "Present gap p50", "Present gap p95", "1% low FPS proxy"):
            self.assertIn(metric, failed.stderr)
        allowed = self.run_check(baseline, candidate, "--max-regression-pct", "15")
        self.assertEqual(allowed.returncode, 0, allowed.stderr)
        self.assertIn("| Metric | Baseline | Current |", allowed.stdout)

    def test_candidate_device_error_fails_even_with_no_metric_regression(self):
        baseline = self.log()
        for marker in (
            "DXGI_ERROR_DEVICE_HUNG", "DXGI_ERROR_DEVICE_REMOVED", "DXGI_ERROR_DEVICE_RESET",
            "0x887a0006", "0x887A0005", "0x887a0007",
        ):
            with self.subTest(marker=marker):
                result = self.run_check(baseline, baseline + f"ERROR: {marker}\n")
                self.assertEqual(result.returncode, 1)
                self.assertIn(marker.upper(), result.stderr)

    def test_removal_context_report_fails_without_dxgi_code(self):
        baseline = self.log()
        result = self.run_check(
            baseline,
            baseline + "\x1b[31m2026-12-06T17:02:13.000000Z ERROR larp_gpu::host:\x1b[0m "
            "device removal: the submitting thread was idle; the last 0 things done, newest last:\n",
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("candidate GPU errors: DEVICE REMOVAL:", result.stderr)

    def test_check_does_not_treat_missing_telemetry_as_a_pass(self):
        result = self.run_check(self.log(), "empty capture")
        self.assertEqual(result.returncode, 1)
        self.assertIn("missing from candidate", result.stderr)
        result = self.run_check("empty baseline", self.log())
        self.assertEqual(result.returncode, 1)
        self.assertIn("no comparable performance metrics", result.stderr)

    def test_check_rejects_non_finite_threshold(self):
        result = self.run_check(self.log(), self.log(), "--max-regression-pct", "nan")
        self.assertEqual(result.returncode, 2)
        self.assertIn("must be finite and non-negative", result.stderr)


if __name__ == "__main__":
    unittest.main()
