#!/bin/bash
# Run from the repository root after `cargo build`.
BIN=${ARCHIVEBOT_BIN:-target/debug}

export REDIS_URL=redis://localhost:6379/0
export FIREHOSE_SOCKET_URL=tcp://127.0.0.1:12345
$BIN/archivebot-plumbing firehose-client | $BIN/archivebot-dashboard
