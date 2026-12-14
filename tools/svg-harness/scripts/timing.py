#!/usr/bin/env python3
"""timing.py A B [pairs=14] [frames=200] [framing=hd] FILE...
timing.py instr A B [lo=200] [hi=1200] [repeats=3] [framing=hd] FILE...
timing.py soak A B [LIST] [group=G] [passes=3] [runs=2] [zooms=1,2,4] [framing=z1]

Frame cost of build B against build A. FILE is a path, a corpus key or a unique key substring.

default  Paired runs of `svg-harness time`, alternating A B, B A, ... so drift and background load fall on both
         builds alike. Per pair, B's median over frames 2..N divided by A's (frame 1 compiles pipelines and
         creates atlases, so it is reported apart); the change is the median of those ratios and the spread their
         range. Wall time runs to GPU completion; encode is the CPU's scene walk and flush.
instr    Instructions retired and cycles per frame, as a long run minus a short run so start-up cancels out
         (/usr/bin/time -l on macOS, perf stat on Linux): steadier than time when a change is small.
soak     `svg-harness soak` of every file in LIST (one path per line; default: the selected corpus files) for each
         build, `runs` times each in the order A B B A, summarized: CPU and wall time per frame (p50/p95/p99,
         spread over the runs' passes) and peak memory.

Bold marks a change beyond 3 % whose spread stays on one side of zero, and memory changes of 10 % or more.
"""
import json, math, os, platform, re, statistics, subprocess, sys
from typing import NamedTuple, Optional

import numpy as np

from common import (FRAMINGS, MAJOR_MEMORY_PCT, MAJOR_TIMING_PCT, OUT, bold, build_binary, build_info, cli, die,
                    framing_list, table)
from corpus import resolve, select

MiB = 1024 * 1024


def warn_if_loaded():
    load = os.getloadavg()[0]
    if load > max(1.0, (os.cpu_count() or 4) / 4):
        print(f'warning: load average {load:.1f}; background work biases timings - wait for it or compare with '
              f'`timing.py instr`', file=sys.stderr)


def milliseconds(value):
    ms = float(value)
    if not math.isfinite(ms) or ms < 0:
        raise ValueError(f'invalid duration in milliseconds: {value!r}')
    return ms


class Timing(NamedTuple):
    wall_ms: float
    encode_ms: float
    cpu_ms: float
    first_ms: float

    @classmethod
    def from_json(cls, output):
        data = json.loads(output)
        return cls(data['wall']['median_ms'], data['encode']['median_ms'],
                   data['cpu']['mean_ms'], data['first_ms'])


class Counters(NamedTuple):
    instructions: int
    cycles: Optional[int]


class Comparison(NamedTuple):
    before: float
    after: float
    change_pct: float
    min_pct: float
    max_pct: float


def paired_runs(a, b, count, measure):
    """Alternate execution order and yield (A, B) even when the builds have the same name."""
    if count < 1:
        raise ValueError('expected at least one pair')
    for i in range(count):
        if i % 2:
            right = measure(b, 'B', i)
            left = measure(a, 'A', i)
        else:
            left = measure(a, 'A', i)
            right = measure(b, 'B', i)
        yield left, right


def comparison(pairs) -> Optional[Comparison]:
    samples = np.asarray(pairs, dtype=np.float64)
    if samples.ndim != 2 or samples.shape[1] != 2 or len(samples) == 0:
        raise ValueError('expected one (before, after) row per pair')
    # getrusage can return zero when CPU time is unavailable or below timer resolution.
    # NumPy converts missing cycle counts to NaN.
    if not np.isfinite(samples).all() or (samples <= 0).any():
        return None
    before, after = samples.T
    with np.errstate(divide='raise', invalid='raise', over='raise'):
        changes = 100 * (after / before - 1)
    a, b = np.median(samples, axis=0)
    return Comparison(a, b, np.median(changes), changes.min(), changes.max())


def change_cells(result: Optional[Comparison]):
    if result is None:
        return '-', '-'
    major = abs(result.change_pct) > MAJOR_TIMING_PCT and (result.min_pct > 0 or result.max_pct < 0)
    return bold(f'{result.change_pct:+.1f}', major), f'{result.min_pct:+.1f} .. {result.max_pct:+.1f}'


def comparison_cells(result: Optional[Comparison], scale=1):
    if result is None:
        return '-', '-', '-', '-'
    return f'{result.before / scale:.3f}', f'{result.after / scale:.3f}', *change_cells(result)


def checked_run(cmd, timeout=None):
    return subprocess.run(cmd, capture_output=True, text=True, timeout=timeout, check=True)


def time_command(build, path, framing, frames):
    return [build_binary(build), 'time', *FRAMINGS[framing].args(), '--frames', str(frames), path]


def run_time(build, path, framing, frames) -> Timing:
    r = checked_run(time_command(build, path, framing, frames), timeout=3600)
    try:
        return Timing.from_json(r.stdout)
    except (ValueError, KeyError, TypeError) as error:
        raise ValueError(f'{build} time {path}: invalid output ({error})') from error


def paired(a, b, opts, paths):
    pairs, frames = int(opts.get('pairs', 14)), int(opts.get('frames', 200))
    framing = framing_list([opts.get('framing', 'hd')])[0]
    warn_if_loaded()
    rows = []
    for f in paths:
        def measure(build, _arm, _i):
            return run_time(build, f['path'], framing, frames)

        runs = list(paired_runs(a, b, pairs, measure))
        first_a, first_b = (statistics.median(t.first_ms for t in side) for side in zip(*runs))
        wall = comparison([(x.wall_ms, y.wall_ms) for x, y in runs])
        encode = comparison([(x.encode_ms, y.encode_ms) for x, y in runs])
        cpu = comparison([(x.cpu_ms, y.cpu_ms) for x, y in runs])
        rows.append((f['key'], *comparison_cells(wall), *comparison_cells(encode), *change_cells(cpu),
                     f'{first_a:.1f} / {first_b:.1f}'))
    la, lb = build_info(a)['label'], build_info(b)['label']
    print(f'## {lb} against {la}: {pairs} pairs of {frames} frames at {framing}\n')
    print(table(['file', f'wall A (ms)', f'wall B (ms)', 'wall change (%)', 'wall spread (%)', 'encode A (ms)',
                 'encode B (ms)', 'encode change (%)', 'encode spread (%)', 'CPU change (%)', 'CPU spread (%)',
                 'first frame A / B (ms)'], rows))
    print(f'\nA = {la}, B = {lb}; medians over frames 2..{frames}, CPU = user + system time per frame.')


def counters(build, path, framing, frames) -> Counters:
    cmd = time_command(build, path, framing, frames)
    if platform.system() == 'Darwin':
        r = checked_run(['/usr/bin/time', '-l', *cmd])
        counts = re.findall(r'(\d+)\s+(instructions retired|cycles elapsed)', r.stderr)
        found = {name.split()[0]: int(value) for value, name in counts}
    else:
        r = checked_run(['perf', 'stat', '-x,', '-e', 'instructions,cycles', '--', *cmd])
        found = {}
        for line in r.stderr.splitlines():
            parts = line.split(',')
            if len(parts) > 2 and parts[0].strip().isdigit():
                found[parts[2].split(':')[0]] = int(parts[0])
    if not found.get('instructions'):
        raise ValueError(f'no instruction counts for {build} on {path}: {r.stderr.strip()[-300:]}')
    return Counters(found['instructions'], found.get('cycles') or None)


def instr(a, b, opts, paths):
    lo, hi, repeats = int(opts.get('lo', 200)), int(opts.get('hi', 1200)), int(opts.get('repeats', 3))
    framing = framing_list([opts.get('framing', 'hd')])[0]
    if lo >= hi:
        raise ValueError('lo must be less than hi')
    rows = []
    for f in paths:
        def measure(build, _arm, _i):
            short = counters(build, f['path'], framing, lo)
            long = counters(build, f['path'], framing, hi)
            cycles = None if short.cycles is None or long.cycles is None else long.cycles - short.cycles
            return Counters(long.instructions - short.instructions, cycles)

        runs = list(paired_runs(a, b, repeats, measure))
        instructions = comparison([(x.instructions, y.instructions) for x, y in runs])
        cycles = comparison([(x.cycles, y.cycles) for x, y in runs])
        scale = (hi - lo) * 1e6
        rows.append((f['key'], *comparison_cells(instructions, scale), *comparison_cells(cycles, scale)))
    la, lb = build_info(a)['label'], build_info(b)['label']
    print(f'## {lb} against {la}: per frame, {hi} frames minus {lo}, {repeats} repeats at {framing}\n')
    print(table(['file', 'instructions A (M)', 'instructions B (M)', 'change (%)', 'spread (%)', 'cycles A (M)',
                 'cycles B (M)', 'cycles change (%)', 'cycles spread (%)'], rows))


def read_soak(path):
    """Soak CSV rows; a file name may hold commas, so the eleven numeric fields are taken from the right."""
    with open(path) as stream:
        lines = stream.read().splitlines()
    if len(lines) < 2:
        raise ValueError(f'{path}: no soak frames')
    header = lines[0].split(',')
    rows = []
    for line in lines[1:]:
        parts = line.split(',')
        rows.append(dict(zip(header, [parts[0], ','.join(parts[1:-11])] + parts[-11:])))
    return rows


def soak_percentiles(before, after):
    """Match Rust's median and nearest-rank upper percentiles for each build."""
    samples = np.stack((before, after), axis=1)
    p50 = np.median(samples, axis=0)
    p95, p99 = np.percentile(samples, [95, 99], axis=0, method='inverted_cdf')
    return ('p50', p50), ('p95', p95), ('p99', p99)


def soak_memory(rows, name) -> Optional[float]:
    """Peak over all frames or the final frame's footprint, in MiB."""
    if name == 'footprint_after':
        rows = rows[-1:]
    if any(row.get(name) in (None, '') for row in rows):
        return None
    unit = 1024 if name == 'maxrss' and platform.system() != 'Darwin' else 1
    return max(int(row[name]) for row in rows) * unit / MiB


def pass_medians(before, after, name):
    def grouped(rows):
        by_pass = {}
        for row in rows:
            by_pass.setdefault(row['pass'], []).append(row[name])
        return by_pass

    a, b = grouped(before), grouped(after)
    if a.keys() != b.keys() or any(len(a[key]) != len(b[key]) for key in a):
        raise ValueError('mismatched soak passes')
    return [(np.median(a[key]), np.median(b[key])) for key in a]


def soak(a, b, opts, rest):
    framing = framing_list([opts.get('framing', 'z1')])[0]
    os.makedirs(os.path.join(OUT, 'soak'), exist_ok=True)
    if rest:
        listing = rest[0]
    else:
        listing = os.path.join(OUT, 'soak', 'list.txt')
        open(listing, 'w').write(''.join(f['path'] + '\n' for f in select(opts)))
    args = FRAMINGS[framing].args()
    i = args.index('--zoom')
    del args[i:i + 2]
    warn_if_loaded()
    # Runs in the order A B B A ...: drift and background load fall on both builds alike.
    runs = int(opts.get('runs', 2))

    def measure(build, arm, i):
        out = os.path.join(OUT, 'soak', f'{build}.{arm}.{i}.csv')
        checked_run([build_binary(build), 'soak', *args, '--passes', opts.get('passes', '3'), '--zooms',
                     opts.get('zooms', '1,2,4'), listing, out])
        frames = read_soak(out)
        for row in frames:
            row['pass'] = (i, row['pass'])
            row['cpu_ms'] = milliseconds(row['cpu_ms'])
            row['wall_ms'] = milliseconds(row['wall_ms'])
        return frames

    before, after = [], []
    for left, right in paired_runs(a, b, runs, measure):
        before.extend(left)
        after.extend(right)

    rows = []
    for name, label in (('cpu_ms', 'CPU'), ('wall_ms', 'wall')):
        medians = pass_medians(before, after, name)
        percentiles = soak_percentiles([r[name] for r in before], [r[name] for r in after])
        for ql, (va, vb) in percentiles:
            if ql == 'p50':
                cell, spread = change_cells(comparison(medians))
            else:
                cell, spread = f'{100 * (vb / va - 1):+.1f}' if va and vb else '-', '-'
            rows.append((f'{label} per frame {ql} (ms)', f'{va:.3f}', f'{vb:.3f}', cell, spread))
    for name, label in (('peak_footprint', 'peak footprint'), ('peak_graphics', 'peak graphics memory'),
                        ('maxrss', 'resident high-water mark'), ('footprint_after', 'held after the last frame')):
        xa, xb = soak_memory(before, name), soak_memory(after, name)
        if xa is None or xb is None:
            continue
        change = '-'
        if xa > 0:
            ch = 100 * (xb / xa - 1)
            change = bold(f'{ch:+.1f}', abs(ch) >= MAJOR_MEMORY_PCT)
        rows.append((f'{label} (MiB)', f'{xa:.1f}', f'{xb:.1f}', change, '-'))
    la, lb = build_info(a)['label'], build_info(b)['label']
    print(f'## Soak: {len(before)} frames per build over {runs} runs ({listing}), {la} -> {lb}\n')
    print(table(['measure', 'A', 'B', 'change (%)', 'spread over runs and passes (%)'], rows))


def run():
    argv = sys.argv[1:]
    mode = argv[0] if argv and argv[0] in ('instr', 'soak') else 'paired'
    if mode != 'paired':
        argv = argv[1:]
    options = {'paired': ('pairs', 'frames', 'framing'), 'instr': ('lo', 'hi', 'repeats', 'framing'),
               'soak': ('passes', 'runs', 'zooms', 'framing', 'group', 'keys')}[mode]
    pos, opts, _ = cli(__doc__, (2, 3) if mode == 'soak' else (3, None), options, argv=argv)
    a, b, rest = pos[0], pos[1], pos[2:]
    build_binary(a), build_binary(b)
    if mode == 'soak':
        soak(a, b, opts, rest)
    else:
        (paired if mode == 'paired' else instr)(a, b, opts, [resolve(p) for p in rest])


def main():
    try:
        run()
    except subprocess.CalledProcessError as error:
        die(f'{error}\n{error.stderr.strip()}')
    except (ValueError, OSError, subprocess.TimeoutExpired, FloatingPointError) as error:
        die(str(error))


if __name__ == '__main__':
    main()
