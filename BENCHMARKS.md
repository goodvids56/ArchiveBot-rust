# Benchmarks: Rust rewrite vs the original Ruby/Python

`bench/run.py` runs ArchiveBot's hot paths with the original code (commit
`291b3d4`, the last one before the rewrite, extracted with `git archive`) and
with the Rust code, on the same generated inputs. Each row checks that both
sides computed the same checksum, so every number below compares two
implementations doing the same work with the same results.

## Results

Measured with `bench/run.py --runs 7` on Intel(R) Xeon(R) Processor @ 2.30GHz (4 CPUs); Python 3.13.18, Ruby 3.3.6, rustc 1.97.0 (release build). Times are medians; memory is peak RSS of the whole process.

| Workload | Input | Original | Rust | Speedup | Peak RSS (original → Rust) |
|---|---|---|---|---|---|
| Ignore-pattern matching | 20,000 URLs × 401 patterns | 5.532 s (Python) | 0.382 s | **14.5×** | 21 MiB → 17.5 MiB |
| Dupespotter (process_body + MD5) | 300 HTML pages, 10.7 MB | 0.470 s (Python) | 92.0 ms | **5.1×** | 27 MiB → 36.7 MiB |
| IRC command parsing | 50,000 channel messages | 0.157 s (Ruby) | 27.3 ms | **5.8×** | 27 MiB → 9.4 MiB |
| Job ident generation | 50,000 URLs | 0.914 s (Ruby) | 48.0 ms | **19.1×** | 27 MiB → 5.8 MiB |
| `analyze-logs` (plumbing) | 10 jobs × 100,000 log entries in Redis | 4.075 s (Ruby) | 1.637 s | **2.5×** | 99 MiB → 80.9 MiB |
| `analyze-logs` startup | empty input | 0.101 s (Ruby) | 4.1 ms | **24.7×** | 28 MiB → 6.9 MiB |

The first four rows time the work loop inside each process (inputs already in memory); the `analyze-logs` rows are whole-process wall time, including startup and Redis round trips. Every row checks that the original and the Rust code computed the same result.

Release binaries (no runtime or gems needed): `archivebot` 11.5 MiB, `archivebot-dashboard` 6.6 MiB, `archivebot-cogs` 9.8 MiB, `archivebot-plumbing` 12.2 MiB, `archivebot-pipeline` 9.6 MiB, `archivebot-uploader` 0.6 MiB, `archivebot-viewer` 14.0 MiB, `dupespotter` 8.1 MiB.

## What each row measures

| Row | Original code | Rust code | Where it runs in production |
|---|---|---|---|
| Ignore-pattern matching | `pipeline/archivebot/wpull/ignoracle.py` | `archivebot::ignoracle` | wpull hook, once per discovered URL |
| Dupespotter | `pipeline/archivebot/dupespotter/dupespotter.py` `process_body` | `dupespotter::process_body` | wpull plugin, once per downloaded HTML page |
| IRC command parsing | the 22 handler regexes in `bot/bot.rb` and `bot/command_patterns.rb` | `archivebot_bot::commands::parse` | bot, once per channel message |
| Job ident generation | `lib/job.rb` (`URI#normalize` + UUIDv5 + base 36) | `archivebot::job::ident_for` | bot, once per `!archive` / `!status URL` |
| `analyze-logs` | `plumbing/analyze-logs` (Ruby, redis-rb + hiredis + yajl) | `archivebot-plumbing analyze-logs` | control node, on every job update |

The inputs come from `bench/gen_inputs.py` and are seeded, so every run uses
the same data. They are synthetic but shaped like real traffic:
- **URLs:** WordPress, vBulletin, MediaWiki and calendar URL patterns.
- **Pages:** HTML pages with navigation, tokens, timestamps and comments.
- **IRC traffic:** about 15% commands; the rest is chatter.
- **Ignore patterns:** every set in `db/ignore_patterns` (401 patterns) on every URL.

## Caveats

- **The crawler itself is still wpull (Python).** The hooks it calls for each
  URL and each page are now Rust, so their CPU cost per URL drops by the
  factors above. Crawl speed is mostly limited by the network and by wpull,
  though, so jobs will not finish 15× sooner.
- **Command parsing:** the gain comes from an algorithmic shortcut, not faster
  regexes. Every command pattern is anchored at a leading `!`, so the Rust parser skips
  the regexes for messages that don't start with one. Run through every regex,
  as the original did, Rust (`fancy-regex`) took 0.167 s against Ruby's
  0.150 s, slightly slower than Onigmo on these short anchored patterns.
- **Dupespotter memory:** dupespotter is the one row where Rust uses more
  memory (37 MiB vs 27 MiB). The `regex` crate compiles bounded repetitions
  such as `.{1,40000}?` (Drupal settings) into large automata. Python's
  backtracking engine does not. In exchange, the Rust engine cannot backtrack
  catastrophically on a hostile page.
- **Benchmark fixes:** the benchmarks exposed two slow spots in the Rust port,
  which I fixed before taking these numbers:
  - Dupespotter's literal path removal scanned byte by byte. It now uses
    `memchr::memmem`, which cut that row from 0.245 s to 0.09 s.
  - The command-parsing pre-check described above.
- **`analyze-logs`:** this row is mostly Redis time: fetching 1,000,000 log
  entries and decoding them. Where Rust wins outright is startup, 4 ms
  against 100 ms. That matters because the plumbing tools run over and over
  as job updates arrive.
- **Invalid pattern dropped:** `meetupeverywhere`'s pattern
  `^https?://.*\meetup\.com/login/` is invalid in Python 3.7+. It is left out
  for both sides, because the original prints an error for every URL it is
  tried on, and that would distort the Python timing.
- **Not benchmarked:** the IRC bot, dashboard and viewer under live load. Their
  work is mostly network I/O and Redis/SQLite queries, so a synthetic
  benchmark would mostly measure those.

Other differences that a speed table doesn't show:
- **Deployment:** the Rust side is a set of static binaries. Before, the
  control node needed Ruby 1.9, Bundler and the 154 gems locked in `Gemfile.lock` (test gems included), and the pipeline
  needed Python 3 with seesaw. Only wpull's own Python environment remains.
- **Startup:** Rust tools start in milliseconds.
- **Resource use:** the long-running services use a few MiB of memory each.

## Reproducing

```bash
gem install --user-install uuidtools hiredis yajl-ruby redis:'<5'
```

```bash
python3 bench/run.py --runs 7 --out results.md
```

Workloads whose requirements are missing (Ruby gems, `redis-server`) are
skipped. `--original-rev` picks another original commit to compare against.
