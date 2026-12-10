#!/bin/bash
# Run from the repository root after `cargo build`.
BIN=${ARCHIVEBOT_BIN:-target/debug}

exec $BIN/archivebot -s irc://127.0.0.1:6667 -c "#atbot-test" -n atbot
