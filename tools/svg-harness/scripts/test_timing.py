import io
import json
import math
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

import numpy as np

import timing


class TimingTests(unittest.TestCase):
    def report(self, mode, **opts):
        with patch('timing.build_info', return_value={'label': 'base'}), redirect_stdout(io.StringIO()) as out:
            mode('base', 'base', opts, [{'key': 'x', 'path': 'x'}])
        return out.getvalue()

    def test_same_build_compares_independent_runs(self):
        samples = [timing.Timing(ms, 1, 2, 3) for ms in (10, 11, 22, 20)]
        with patch('timing.run_time', side_effect=samples):
            report = self.report(timing.paired, pairs=2)
        self.assertIn('| x | 15.000 | 16.500', report)
        self.assertIn('+10.0 .. +10.0', report)

    def test_missing_cycles_preserve_instruction_comparison(self):
        samples = [timing.Counters(n * 10**6, c) for n, c in [(1, 10), (5, 30), (2, None), (8, 40)]]
        with patch('timing.counters', side_effect=samples):
            report = self.report(timing.instr, lo=2, hi=4, repeats=1)
        self.assertIn('2.000 | 3.000', report)
        self.assertIn('+50.0 .. +50.0 | - | - | - | - |', report)

    def test_alternating_order(self):
        calls = []
        list(timing.paired_runs('a', 'b', 2, lambda *args: calls.append(args)))
        self.assertEqual(calls, [('a', 'A', 0), ('b', 'B', 0), ('b', 'B', 1), ('a', 'A', 1)])

    def test_change_is_median_of_paired_ratios(self):
        pairs = [(10, 9), (100, 110), (1, 5)]
        result = timing.comparison(pairs)
        self.assertEqual(result.before, 10)
        self.assertEqual(result.after, 9)
        self.assertAlmostEqual(result.change_pct, 10)
        self.assertEqual(timing.comparison_cells(result), ('10.000', '9.000', '+10.0', '-10.0 .. +400.0'))

    def test_comparison_requires_one_row_per_pair(self):
        pairs = np.array([[1, 4], [2, 6], [3, 3]])
        self.assertEqual(timing.comparison(pairs), timing.Comparison(2, 4, 200, 0, 300))
        self.assertEqual(timing.comparison(pairs[:1]), timing.Comparison(1, 4, 300, 300, 300))
        for invalid in (pairs.T, pairs[:, 0], pairs[:, :1], pairs[:, :, None]):
            with self.subTest(shape=invalid.shape), self.assertRaises(ValueError):
                timing.comparison(invalid)

    def test_square_input_keeps_builds_in_columns(self):
        samples = np.array([[1, 4], [2, 8]])
        self.assertEqual(timing.comparison(samples), timing.Comparison(1.5, 6, 300, 300, 300))

    def test_unusable_measurement_invalidates_the_metric_in_either_arm(self):
        for bad in (None, 0, -1, math.inf, math.nan):
            for pair in ((bad, 1), (1, bad)):
                result = timing.comparison([(1, 2), pair])
                self.assertIsNone(result)
                self.assertEqual(timing.change_cells(result), ('-', '-'))
                self.assertEqual(timing.comparison_cells(result), ('-',) * 4)
        with self.assertRaises(ValueError):
            timing.comparison([])

    def test_cpu_excludes_startup(self):
        output = json.dumps(dict(frames=3, wall=dict(median_ms=1), encode=dict(median_ms=.5),
                                 first_ms=1000, user_s=1.5, sys_s=.25, cpu={'mean_ms': .125}))
        self.assertEqual(timing.Timing.from_json(output).cpu_ms, .125)

    def test_empty_run_rejected_before_measurement(self):
        with self.assertRaises(ValueError):
            list(timing.paired_runs('a', 'b', 0, self.fail))

    @patch('timing.build_binary', return_value='svg-harness')
    @patch('timing.checked_run')
    def test_counters_preserve_missing_cycles(self, run, binary):
        for system, instructions, cycles in [
            ('Darwin', '123 instructions retired', '456 cycles elapsed'),
            ('Linux', '123,,instructions', '456,,cycles'),
        ]:
            with self.subTest(system=system), patch('timing.platform.system', return_value=system):
                run.return_value.stderr = instructions
                self.assertEqual(timing.counters('base', 'x', 'hd', 3), timing.Counters(123, None))
                run.return_value.stderr += '\n' + cycles
                self.assertEqual(timing.counters('base', 'x', 'hd', 3), timing.Counters(123, 456))

    @patch('timing.build_info', return_value={'label': 'base'})
    @patch('timing.build_binary', return_value='svg-harness')
    def test_soak_same_build_keeps_both_runs_and_pairs_passes(self, binary, info):
        samples = iter([10, 11, 22, 20])

        def render(cmd, **kwargs):
            value = next(samples)
            Path(cmd[-1]).write_text('pass,file,zoom,wall_ms,cpu_ms,transient_bytes,maxrss,'
                                     'peak_footprint,peak_graphics,footprint_after,graphics_after,passes,command_buffers\n'
                                     f'0,a,1,{value},{value},0,1024,,,,,1,1\n')
            return subprocess.CompletedProcess(cmd, 0)

        with tempfile.TemporaryDirectory() as out, patch.object(timing, 'OUT', out):
            with patch('timing.subprocess.run', side_effect=render), redirect_stdout(io.StringIO()) as report:
                timing.soak('base', 'base', {'runs': 2}, ['list.txt'])
            self.assertEqual(len(list(Path(out, 'soak').glob('*.csv'))), 4)
        self.assertIn('15.000 | 16.500', report.getvalue())
        self.assertIn('+10.0 .. +10.0', report.getvalue())

    def test_pass_medians_match_by_run_and_pass(self):
        a = [{'pass': (0, 0), 'cpu_ms': 1}, {'pass': (0, 0), 'cpu_ms': 3}, {'pass': (1, 0), 'cpu_ms': 10}]
        b = [{'pass': (1, 0), 'cpu_ms': 5}, {'pass': (0, 0), 'cpu_ms': 4}, {'pass': (0, 0), 'cpu_ms': 8}]
        self.assertEqual(timing.pass_medians(a, b, 'cpu_ms'), [(2, 6), (10, 5)])

    @patch('timing.paired_runs')
    def test_soak_rejects_unpaired_passes(self, runs):
        frame = {'pass': (0, 0), 'cpu_ms': 1, 'wall_ms': 2}
        with tempfile.TemporaryDirectory() as out, patch.object(timing, 'OUT', out):
            for other in ([{**frame, 'pass': (0, 1)}], [frame, frame]):
                runs.return_value = [([frame], other)]
                with self.assertRaisesRegex(ValueError, 'mismatched soak passes'):
                    timing.soak('a', 'b', {'runs': 1}, ['list.txt'])

    def test_soak_memory_uses_the_requested_frames(self):
        rows = [{'footprint_after': str(timing.MiB), 'peak_footprint': str(2 * timing.MiB)},
                {'footprint_after': '', 'peak_footprint': ''}]
        self.assertIsNone(timing.soak_memory(rows, 'footprint_after'))
        self.assertIsNone(timing.soak_memory(rows, 'peak_footprint'))
        self.assertEqual(timing.soak_memory(rows[::-1], 'footprint_after'), 1)
        rows[-1]['peak_footprint'] = str(timing.MiB)
        self.assertEqual(timing.soak_memory(rows, 'peak_footprint'), 2)

    def test_percentiles_match_rust_summary(self):
        odd = dict(timing.soak_percentiles([3, 1, 2], [7, 9, 8]))
        np.testing.assert_array_equal(odd['p50'], [2, 8])
        even = dict(timing.soak_percentiles(range(1, 101), range(200, 100, -1)))
        np.testing.assert_array_equal(even['p50'], [50.5, 150.5])
        np.testing.assert_array_equal(even['p95'], [95, 195])
        np.testing.assert_array_equal(even['p99'], [99, 199])

    def test_cli_preserves_error_before_counter_output(self):
        cmd = [sys.executable, '-c', 'raise SystemExit("invalid SVG" + " " * 500 + "counters")']
        with patch('timing.run', side_effect=lambda: timing.checked_run(cmd)):
            with self.assertRaisesRegex(SystemExit, r'\ninvalid SVG'):
                timing.main()
