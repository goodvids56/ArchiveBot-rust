# ArchiveBot

    <SketchCow> Coders, I have a question.
    <SketchCow> Or, a request, etc.
    <SketchCow> I spent some time with xmc discussing something we could
                do to make things easier around here.
    <SketchCow> What we came up with is a trigger for a bot, which can
                be triggered by people with ops.
    <SketchCow> You tell it a website. It crawls it. WARC. Uploads it to
                archive.org. Boom.
    <SketchCow> I can supply machine as needed.
    <SketchCow> Obviously there's some sanitation issues, and it is root
                all the way down or nothing.
    <SketchCow> I think that would help a lot for smaller sites
    <SketchCow> Sites where it's 100 pages or 1000 pages even, pretty
                simple.
    <SketchCow> And just being able to go "bot, get a sanity dump"

ArchiveBot is an IRC bot that archives websites. Someone with ops in the
channel says `!archive http://example.com/`; a crawler fetches the site with
[wpull](https://github.com/chfoo/wpull), writes WARC files and uploads them,
and from there they go to the Internet Archive.

This is a Rust rewrite of the original Ruby and Python implementation. It
keeps the Redis schema, CouchDB documents, IRC commands, dashboard protocol,
wpull options and job idents the same, so Rust and original components can
run side by side against the same Redis while you migrate.

- User's guide (IRC commands): <http://archivebot.readthedocs.org/en/latest/>, sources in [`doc/`](doc/)
- Control node installation: [`INSTALL.backend`](INSTALL.backend)
- Crawler installation: [`INSTALL.pipeline`](INSTALL.pipeline)
- Performance comparison with the original: [`BENCHMARKS.md`](BENCHMARKS.md)

## How it fits together

```
                 IRC channel
                     │  !archive, !status, !abort, ...
                     ▼
              ┌─────────────┐     pending queue, job hashes,     ┌──────────────────────┐
              │ archivebot  │◀──── settings, log entries ───────▶│        Redis         │
              │ (IRC bot)   │                                    └──────────────────────┘
              └─────────────┘                                      ▲    ▲        ▲
                                                                   │    │        │ updates pubsub
   crawler machines                                                │    │        ▼
   ┌───────────────────────────────────────┐                       │    │  ┌──────────────────────┐
   │ archivebot-pipeline                   │◀──────────────────────┘    │  │ archivebot-plumbing  │
   │  └─ wpull + wpull_hooks.py            │  claims jobs, streams      │  │ analyzer, trimmer,   │
   │       └─ archivebot_wpull (Rust)      │  logs, reads settings      │  │ recorder, firehose   │
   │ archivebot-uploader ── rsync ──▶ staging → Internet Archive        │  └──────────┬───────────┘
   └───────────────────────────────────────┘                            │             │ ZeroMQ
                                                                        │             ▼
   archivebot-cogs: job reaper, ignore-set and user-agent sync    ──────┘  archivebot-dashboard
   to CouchDB, Twitter announcements                                       (web + WebSocket)
```

The **control node** runs the bot, the dashboard, the cogs and the plumbing,
next to Redis and CouchDB. **Crawlers** run anywhere that can reach Redis
(usually over an SSH tunnel). Each runs `archivebot-pipeline` and one
`archivebot-uploader`.

## Repository layout

| Path | Binary | What it does | Replaces |
|---|---|---|---|
| `crates/archivebot` | (library) | Jobs, Redis/CouchDB access, ignore engine, settings, shared config, Ruby/Python compatibility helpers | `lib/`, `pipeline/archivebot/*.py` |
| `crates/archivebot-bot` | `archivebot`, `archivebot-console` | IRC bot and a Redis inspection tool | `bot/` |
| `crates/archivebot-dashboard` | `archivebot-dashboard` | Dashboard web app, feeds and live log WebSocket | `dashboard/*.rb` |
| `crates/archivebot-cogs` | `archivebot-cogs` | Reaper, CouchDB ignore-set/user-agent sync, Twitter | `cogs/` |
| `crates/archivebot-plumbing` | `archivebot-plumbing` | One binary with a subcommand per plumbing script | `plumbing/` |
| `crates/archivebot-pipeline` | `archivebot-pipeline`, `archivebot-uploader` | Crawler pipeline (replaces seesaw) and WARC uploader | `pipeline/pipeline.py`, `pipeline/archivebot/seesaw/`, `uploader/` |
| `crates/archivebot-wpull` | `archivebot_wpull` Python module | wpull hooks and dupespotter, loaded into wpull via PyO3 | `pipeline/archivebot/wpull/` |
| `crates/dupespotter` | `dupespotter` | Duplicate-page detection, plus a CLI to inspect it | `pipeline/archivebot/dupespotter/` |
| `crates/archivebot-viewer` | `archivebot-viewer` | Browser for ArchiveBot WARCs on the Internet Archive | `viewer/` |
| `crates/archivebot-integration` | `archivebot-test-server`, `archivebot-integration-runner` | End-to-end test harness | `test/server.rb`, `test/integration_runner.py` |
| `crates/archivebot-bench` | `bench-*`, `peak-rss` | The Rust side of `bench/run.py` | (new) |
| `pipeline/` | | wpull wrapper and the two hook shims wpull loads | |
| `db/` | | CouchDB design documents, ignore sets and user agents | (unchanged) |
| `config/` | | `shared_config.yml`, example Twitter config | `lib/shared_config.yml`, `cogs/twitter_conf.json` |
| `doc/` | | Sphinx user's guide | (unchanged) |
| `test/` | | Scripts the integration runner starts | |

### What is not Rust, and why

- **wpull**, the crawler, is a separate Python project, pinned at 1.1. It runs
  on Python 3.6 at most: it and its trollius dependency use `async` as a name,
  which Python 3.7 made a keyword. The hooks it calls are Rust. wpull can only load
  hooks from Python files, so `pipeline/wpull_hooks.py` and
  `pipeline/wpull_plugin.py` stay as thin shims. They convert wpull's
  callbacks into calls on the `archivebot_wpull` extension module, and
  nothing more.
- **The dashboard's browser code** (`assets/scripts/dashboard.js`, compiled
  from `Dashboard.hx` with Haxe) runs in the user's browser. It is served
  unchanged, embedded in the `archivebot-dashboard` binary.
- **CouchDB design documents** in `db/design_docs` are CouchDB's own
  JavaScript views.

## Building

You need Rust 1.89 or newer.

```bash
cargo build --release
```

The binaries end up in `target/release/`. Apart from a C compiler (for
the bundled SQLite), nothing on the system is needed: TLS, SQLite and ZeroMQ
are all compiled in.

The wpull extension is built separately. It uses the stable ABI, so one
build works with every Python from 3.6 up. Build it and put it next to the
shims:

```bash
cargo build --release -p archivebot-wpull --features python
```

```bash
cp target/release/libarchivebot_wpull.so pipeline/archivebot_wpull.abi3.so
```

`maturin build --release -m crates/archivebot-wpull/Cargo.toml` builds the
same thing as a wheel.

See [`INSTALL.pipeline`](INSTALL.pipeline) for the rest of the crawler setup.

## Testing

```bash
cargo test --workspace
```

The unit tests include the original RSpec and Python test cases, ported. They
also include fixtures produced by running the original Ruby and Python code,
so idents, URI normalization, OAuth signatures, feed IDs and pipeline IDs
match the old output byte for byte. During the port, the ignore engine and
dupespotter were also checked differentially against the original Python on
14,070 and 400 generated cases, with no mismatches.

CI (`.github/workflows/ci.yml`) also checks formatting and clippy, builds on
the minimum supported Rust, and loads the built wpull extension in Python. The
end-to-end test is not part of CI. It needs Redis, CouchDB, an IRC server on
127.0.0.1:6667, rsync and wpull on Python 3.6:

```bash
cargo build && target/debug/archivebot-integration-runner test
```

It starts every component through `test/run_*.sh` and asks the bot over IRC to
archive a local test site. It then waits for the job to finish and for its
WARCs to be uploaded. On failure it exits with status 42.

## Performance

Measured on the same inputs as the original code, with matching results. The
method and caveats are in [`BENCHMARKS.md`](BENCHMARKS.md); run
`python3 bench/run.py` to reproduce.

| Workload | Original | Rust | Speedup |
|---|---|---|---|
| Ignore-pattern matching (20,000 URLs × 401 patterns) | 5.53 s (Python) | 0.38 s | 14.5× |
| Dupespotter (300 pages, 10.7 MB) | 0.47 s (Python) | 0.09 s | 5.1× |
| IRC command parsing (50,000 messages) | 0.157 s (Ruby) | 0.027 s | 5.8× |
| Job ident generation (50,000 URLs) | 0.91 s (Ruby) | 0.048 s | 19× |
| `analyze-logs` over 1M log entries in Redis | 4.08 s (Ruby) | 1.64 s | 2.5× |
| `analyze-logs` startup | 101 ms (Ruby) | 4 ms | 25× |

Peak memory is lower everywhere except dupespotter, which uses 37 MiB against
Python's 27 MiB because of how the `regex` crate compiles large bounded
repeats. The crawl itself is still wpull, so the hooks cost less CPU per URL,
but jobs aren't 15× faster.

## Changes from the original

**Kept compatible:**
- the Redis keys and fields
- the CouchDB documents
- the dashboard's WebSocket and JSON formats
- the viewer's SQLite schema
- job idents
- the IRC command syntax and replies
- the wpull command line a job runs with

**Deliberate changes:**
- **Pipeline.** `archivebot-pipeline` replaces seesaw, so there is no seesaw
  web UI. `touch STOP` still stops it gracefully. The pipeline version is now
  `20261210.01`.
- **Cogs.** The Twitter cog uses the v2 API (`POST /2/tweets`); the v1.1
  endpoint it used is gone. `archivebot-cogs --sync` uploads every ignore set
  and user agent at startup, not only the ones that change while it runs.
- **Plumbing.** The scripts are subcommands of `archivebot-plumbing`. The
  `analyzer`, `trimmer` and `recorder` shell pipelines are subcommands as
  well, and `log-firehose --listen` subscribes to updates by itself instead
  of reading `updates-listener` from stdin.
- **Dupespotter.** Its on-disk database uses redb instead of LMDB, so it no
  longer needs a sparse 1 TB file. The database only lives as long as a job.
- **Ignore sets.** They are matched with Python 3.4 regex semantics (what the
  pipelines originally ran), translated to `fancy-regex`. A pattern that won't
  compile is reported once, not on every URL.
- **Python version.** The extension module targets Python 3.6's stable ABI,
  so crawlers need Python 3.6. The original docs said 3.3+, but wpull 1.1
  never ran on 3.7 or later; what changes is that 3.4 and 3.5 are no longer
  supported.

**Bugs fixed along the way:**
- The archive URL generator passed `ident` and the WARC URL to `ArchiveUrl` in
  the wrong order, so records were stored with the fields swapped.
- `record-jobs` read the CouchDB URL from its second argument, but `recorder`
  passes just one. It now uses the first argument or `COUCHDB_URL`.
- `!status URL` now treats a job as finished if either `finished` or
  `finished_at` is set, not only one of the two.
- The bot replies "1 worker", not "1 workers".

## License

Copyright 2013 David Yip; made available under the MIT license. See
[`LICENSE`](LICENSE) for details.

## Acknowledgments

Thanks to Alard (@alard), who added WARC generation and Lua scripting to
GNU Wget. Wget+lua was the first web crawler used by ArchiveBot.

Thanks to Christopher Foo (@chfoo) for wpull, ArchiveBot's current web
crawler.

Thanks to Ivan Kozik (@ivan) for maintaining ignore patterns and
tracking down performance problems at scale.

Other thanks go to the following projects:

* CouchDB <http://couchdb.apache.org/>
* Ember.js <http://emberjs.com/>
* Redis <http://redis.io/>
* Seesaw <https://github.com/ArchiveTeam/seesaw-kit>, which ran the pipeline for years
* Celluloid <http://celluloid.io/> and Cinch <https://github.com/cinchrb/cinch/>, which ran the original control node
* Tokio, axum, the `irc`, `redis`, `regex`, `fancy-regex` and PyO3 crates, which run this one

## Special thanks

Dragonette, Barnaby Bright, Vienna Teng, NONONO.

The memory hole of the Web has gone too far.
Don't look down, never look away; ArchiveBot's like the wind.
