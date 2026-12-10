#!/bin/bash
# Run from the repository root after `cargo build`, with wpull installed and
# the archivebot_wpull extension built into pipeline/ (see INSTALL.pipeline).
BIN=${ARCHIVEBOT_BIN:-target/debug}

export REDIS_URL='redis://localhost:6379/0'
export RSYNC_URL='rsync://localhost/tmp/'
export NO_SCREEN=1 FINISHED_WARCS_DIR=/tmp/warc/

mkdir -p /tmp/rsync/
chmod o+rwx /tmp/rsync/
mkdir -p /tmp/warc/

exec $BIN/archivebot-pipeline --pipeline-dir pipeline --concurrent 1 TestUser
