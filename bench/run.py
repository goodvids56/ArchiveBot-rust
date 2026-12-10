#!/usr/bin/env python3
"""Benchmarks the Rust rewrite against the original Ruby/Python ArchiveBot.

    bench/run.py [--original-rev REV] [--runs N] [--redis-port PORT] [--out FILE]

Run from the repository root.  It:

1. extracts the original sources (git archive REV, default 291b3d4, the last
   commit before the rewrite) into a temporary directory,
2. builds the Rust side (cargo build --release),
3. generates deterministic inputs (bench/gen_inputs.py),
4. runs each workload with the original and the Rust code, checks that both
   produce the same checksum, and reports median times and peak memory.

Needs python3 (3.6+) and ruby on PATH.  The ident benchmark needs the
uuidtools gem; the Redis benchmark needs redis-server, redis-cli and the redis
(< 5), hiredis and yajl-ruby gems.  Benchmarks whose requirements are missing
are skipped.
"""

import argparse
import json
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BENCH = os.path.join(ROOT, 'bench')
RELEASE = os.path.join(ROOT, 'target', 'release')


def run(cmd, stdin=None, env=None):
    """Runs cmd under peak-rss; returns (stdout, wall seconds, peak RSS in MiB)."""
    rss_file = os.path.join(tempfile.gettempdir(), 'archivebot-bench-rss-%d' % os.getpid())
    cmd = [os.path.join(RELEASE, 'peak-rss'), rss_file] + list(cmd)
    start = time.perf_counter()
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE if stdin is not None else subprocess.DEVNULL,
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env)
    if stdin is not None:
        p.stdin.write(stdin)
        p.stdin.close()
    out = p.stdout.read()
    err = p.stderr.read()
    p.wait()
    wall = time.perf_counter() - start
    if p.returncode != 0:
        raise RuntimeError('%s failed (%s):\n%s' % (' '.join(cmd), p.returncode, err.decode(errors='replace')))
    with open(rss_file) as f:
        rss = int(f.read()) / 1024
    os.unlink(rss_file)
    return out.decode(), wall, rss


def measure(cmd, runs, stdin=None, env=None, setup=None):
    """Runs cmd `runs` times; returns a dict of medians and the last result."""
    loops, walls, rsss, result = [], [], [], None
    for _ in range(runs):
        if setup:
            setup()
        out, wall, rss = run(cmd, stdin, env)
        walls.append(wall)
        rsss.append(rss)
        line = out.strip().splitlines()[-1] if out.strip() else '{}'
        try:
            d = json.loads(line)
        except ValueError:
            d = {}
        if 'seconds' in d:
            loops.append(d['seconds'])
        result = d.get('result', result)
    return {
        'loop': statistics.median(loops) if loops else None,
        'wall': statistics.median(walls),
        'rss': max(rsss),
        'result': result,
    }


def have(*progs):
    return all(shutil.which(p) for p in progs)


def ruby_has(*gems):
    code = ';'.join('gem %r' % g if isinstance(g, str) else 'gem %r, %r' % g for g in gems)
    return subprocess.call(['ruby', '-e', code], stderr=subprocess.DEVNULL) == 0


def fmt_s(x):
    if x is None:
        return '-'
    return '%.3f s' % x if x >= 0.1 else '%.1f ms' % (x * 1000)


def speedup(a, b):
    return '%.1f×' % (a / b) if a and b else '-'


def populate_logs(port, jobs, entries):
    """Fills Redis with `jobs` jobs of `entries` log entries each."""
    subprocess.check_call(['redis-cli', '-p', str(port), 'flushall'], stdout=subprocess.DEVNULL)
    codes = [200] * 14 + [301, 302, 304, 404, 500, 0]

    def cmd(*args):
        parts = ['*%d\r\n' % len(args)]
        for a in args:
            a = str(a).encode()
            parts.append('$%d\r\n' % len(a))
            parts.append(a.decode() + '\r\n')
        return ''.join(parts)

    buf = []
    for j in range(jobs):
        ident = 'job%d' % j
        buf.append(cmd('HSET', ident, 'log_key', ident + '_log', 'last_analyzed_log_entry', '0'))
        for i in range(entries):
            code = codes[i % len(codes)]
            entry = json.dumps({
                'type': 'download', 'ts': 1418000000 + i, 'url': 'http://example.com/%d/page-%d' % (j, i),
                'response_code': code, 'wget_code': 'RETRFINISHED' if code else 'CONIMPOSSIBLE',
                'is_error': code == 0 or code >= 400, 'is_warning': False,
            })
            buf.append(cmd('ZADD', ident + '_log', i + 1, entry))
    data = ''.join(buf).encode()
    subprocess.run(['redis-cli', '-p', str(port), '--pipe'], input=data, check=True, stdout=subprocess.DEVNULL)


def reset_analysis(port, jobs):
    def setup():
        args = ['redis-cli', '-p', str(port)]
        script = []
        for j in range(jobs):
            ident = 'job%d' % j
            script.append('HSET %s last_analyzed_log_entry 0' % ident)
            script.append('HDEL %s r1xx r2xx r3xx r4xx r5xx runk error_count' % ident)
        subprocess.run(args, input='\n'.join(script).encode(), check=True, stdout=subprocess.DEVNULL)
    return setup


def analysis_checksum(port, jobs):
    out = []
    for j in range(jobs):
        v = subprocess.check_output(['redis-cli', '-p', str(port), 'hmget', 'job%d' % j, 'r1xx', 'r2xx',
                                     'r3xx', 'r4xx', 'r5xx', 'runk', 'error_count'])
        out.append(v.decode().split())
    return json.dumps(out)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('--original-rev', default='291b3d4')
    ap.add_argument('--runs', type=int, default=5)
    ap.add_argument('--redis-port', type=int, default=6391)
    ap.add_argument('--no-build', action='store_true')
    ap.add_argument('--out', help='also write the Markdown report here')
    args = ap.parse_args()

    work = tempfile.mkdtemp(prefix='archivebot-bench-')
    orig = os.path.join(work, 'original')
    inputs = os.path.join(work, 'inputs')
    os.makedirs(orig)
    archive = subprocess.Popen(['git', '-C', ROOT, 'archive', args.original_rev], stdout=subprocess.PIPE)
    subprocess.check_call(['tar', '-x', '-C', orig], stdin=archive.stdout)
    archive.wait()

    if not args.no_build:
        subprocess.check_call(['cargo', 'build', '--release', '-q', '-p', 'archivebot-bench',
                               '-p', 'archivebot-plumbing', '-p', 'archivebot-bot', '-p', 'archivebot-dashboard',
                               '-p', 'archivebot-cogs', '-p', 'archivebot-pipeline', '-p', 'archivebot-viewer',
                               '-p', 'dupespotter'], cwd=ROOT)
    subprocess.check_call([sys.executable, os.path.join(BENCH, 'gen_inputs.py'), inputs,
                           os.path.join(orig, 'db', 'ignore_patterns')], stderr=subprocess.DEVNULL)

    py = [sys.executable, '-I']
    rb = ['ruby']
    o = os.path.join(BENCH, 'original')
    rows = []
    workloads = [
        ('Ignore-pattern matching', '20,000 URLs × 401 patterns', 'Python',
         py + [os.path.join(o, 'ignore_bench.py'), orig, inputs], 'bench-ignore', True),
        ('Dupespotter (process_body + MD5)', '300 HTML pages, 10.7 MB', 'Python',
         py + [os.path.join(o, 'dupespotter_bench.py'), orig, inputs], 'bench-dupespotter', True),
        ('IRC command parsing', '50,000 channel messages', 'Ruby',
         rb + [os.path.join(o, 'commands_bench.rb'), orig, inputs], 'bench-commands', True),
        ('Job ident generation', '50,000 URLs', 'Ruby',
         rb + [os.path.join(o, 'ident_bench.rb'), orig, inputs], 'bench-ident', ruby_has('uuidtools')),
    ]
    for name, size, lang, orig_cmd, rust_bin, ok in workloads:
        if not ok:
            print('skipping %s (missing requirements)' % name, file=sys.stderr)
            continue
        print('running %s...' % name, file=sys.stderr)
        a = measure(orig_cmd, args.runs)
        b = measure([os.path.join(RELEASE, rust_bin), inputs], args.runs)
        if a['result'] != b['result']:
            raise SystemExit('%s: results differ: %s vs %s' % (name, a['result'], b['result']))
        rows.append((name, size, lang, a, b))

    redis_rows = []
    if have('redis-server', 'redis-cli') and ruby_has(('redis', '< 5'), 'hiredis', 'yajl-ruby'):
        jobs, entries = 10, 100000
        print('running analyze-logs (%d jobs × %d entries)...' % (jobs, entries), file=sys.stderr)
        server = subprocess.Popen(['redis-server', '--port', str(args.redis_port), '--save', '',
                                   '--appendonly', 'no'], stdout=subprocess.DEVNULL)
        try:
            for _ in range(50):
                if subprocess.call(['redis-cli', '-p', str(args.redis_port), 'ping'],
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) == 0:
                    break
                time.sleep(0.1)
            populate_logs(args.redis_port, jobs, entries)
            env = dict(os.environ, REDIS_URL='redis://127.0.0.1:%d/0' % args.redis_port, UPDATES_CHANNEL='updates')
            idents = ''.join('job%d\n' % j for j in range(jobs)).encode()
            ruby_cmd = ['ruby', '-e', 'gem "redis", "< 5"; require "redis"; Redis.silence_deprecations = true; '
                        'load ARGV.shift', os.path.join(orig, 'plumbing', 'analyze-logs')]
            rust_cmd = [os.path.join(RELEASE, 'archivebot-plumbing'), 'analyze-logs']
            setup = reset_analysis(args.redis_port, jobs)
            a = measure(ruby_cmd, args.runs, idents, env, setup)
            a['result'] = analysis_checksum(args.redis_port, jobs)
            b = measure(rust_cmd, args.runs, idents, env, setup)
            b['result'] = analysis_checksum(args.redis_port, jobs)
            if a['result'] != b['result']:
                raise SystemExit('analyze-logs: results differ:\n%s\n%s' % (a['result'], b['result']))
            redis_rows.append(('`analyze-logs` (plumbing)', '%d jobs × %s log entries in Redis' % (jobs, format(entries, ',')),
                               'Ruby', a, b))
            # Startup: the same tool with nothing to do.
            a = measure(ruby_cmd, args.runs, b'', env)
            b = measure(rust_cmd, args.runs, b'', env)
            redis_rows.append(('`analyze-logs` startup', 'empty input', 'Ruby', a, b))
        finally:
            server.terminate()
            server.wait()
    else:
        print('skipping analyze-logs (needs redis-server and the redis < 5, hiredis, yajl-ruby gems)', file=sys.stderr)

    py_ver = subprocess.check_output([sys.executable, '--version']).decode().split()[1]
    rb_ver = subprocess.check_output(['ruby', '-e', 'print RUBY_VERSION']).decode()
    rs_ver = subprocess.check_output(['rustc', '--version']).decode().split()[1]
    cpu = ''
    try:
        for line in open('/proc/cpuinfo'):
            if line.startswith('model name'):
                cpu = line.split(':', 1)[1].strip()
                break
    except OSError:
        pass

    lines = []
    lines.append('Measured with `bench/run.py --runs %d` on %s (%d CPUs); Python %s, Ruby %s, rustc %s '
                 '(release build). Times are medians; memory is peak RSS of the whole process.'
                 % (args.runs, cpu or 'this machine', os.cpu_count(), py_ver, rb_ver, rs_ver))
    lines.append('')
    lines.append('| Workload | Input | Original | Rust | Speedup | Peak RSS (original → Rust) |')
    lines.append('|---|---|---|---|---|---|')
    for name, size, lang, a, b in rows:
        lines.append('| %s | %s | %s (%s) | %s | **%s** | %.0f MiB → %.1f MiB |' % (
            name, size, fmt_s(a['loop']), lang, fmt_s(b['loop']), speedup(a['loop'], b['loop']), a['rss'], b['rss']))
    for name, size, lang, a, b in redis_rows:
        lines.append('| %s | %s | %s (%s) | %s | **%s** | %.0f MiB → %.1f MiB |' % (
            name, size, fmt_s(a['wall']), lang, fmt_s(b['wall']), speedup(a['wall'], b['wall']), a['rss'], b['rss']))
    lines.append('')
    lines.append('The first four rows time the work loop inside each process (inputs already in memory); '
                 'the `analyze-logs` rows are whole-process wall time, including startup and Redis round trips. '
                 'Every row checks that the original and the Rust code computed the same result.')

    sizes = []
    for b in ['archivebot', 'archivebot-dashboard', 'archivebot-cogs', 'archivebot-plumbing',
              'archivebot-pipeline', 'archivebot-uploader', 'archivebot-viewer', 'dupespotter']:
        p = os.path.join(RELEASE, b)
        if os.path.exists(p):
            sizes.append((b, os.path.getsize(p)))
    if sizes:
        lines.append('')
        lines.append('Release binaries (no runtime or gems needed): ' + ', '.join(
            '`%s` %.1f MiB' % (b, s / 1048576) for b, s in sizes) + '.')

    report = '\n'.join(lines) + '\n'
    print(report)
    if args.out:
        with open(args.out, 'w') as f:
            f.write(report)
    shutil.rmtree(work, ignore_errors=True)


if __name__ == '__main__':
    main()
