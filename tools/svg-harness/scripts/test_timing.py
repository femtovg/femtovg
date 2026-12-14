import unittest

import timing


class TimingTests(unittest.TestCase):
    def test_cpu_excludes_startup(self):
        # The whole-run totals are identical, but steady CPU time halves.
        before = dict(frames=3, user_s=1.5, sys_s=.25, cpu={'mean_ms': .25})
        after = dict(before, cpu={'mean_ms': .125})
        _, spread = timing.cpu_change([before], [after])
        self.assertEqual(spread, '-50.0 .. -50.0')

    def test_unavailable_cpu(self):
        sample = dict(cpu={'mean_ms': .25})
        missing = dict(cpu={'mean_ms': 0})
        self.assertEqual(timing.cpu_change([missing], [sample]), ('-', '-'))
        self.assertEqual(timing.cpu_change([sample], [missing]), ('-', '-'))
