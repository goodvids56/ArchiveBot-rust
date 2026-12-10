#!/bin/bash
# Run from the repository root after `cargo build`.
BIN=${ARCHIVEBOT_BIN:-target/debug}

exec $BIN/archivebot-test-server --port 8866
