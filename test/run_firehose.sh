#!/bin/bash
# Run from the repository root after `cargo build`.
BIN=${ARCHIVEBOT_BIN:-target/debug}

export REDIS_URL=redis://localhost:6379/0
export UPDATES_CHANNEL=updates
export FIREHOSE_SOCKET_URL=tcp://127.0.0.1:12345
exec $BIN/archivebot-plumbing log-firehose --listen
