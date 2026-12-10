# ArchiveBot's wpull plugin: skips link extraction on duplicate pages, and
# turns off fsync for wpull's URL table.
#
# wpull loads this script with --plugin-script.  Duplicate detection lives in
# the archivebot_wpull extension module (crates/archivebot-wpull).

import argparse
import functools
import sys

from wpull.database.sqltable import SQLiteURLTable
from wpull.document.html import HTMLReader
import wpull.processor.rule

import archivebot_wpull


class NoFsyncSQLTable(SQLiteURLTable):
    @classmethod
    def _apply_pragmas_callback(cls, connection, record):
        super()._apply_pragmas_callback(connection, record)
        connection.execute('PRAGMA synchronous=OFF')


class DupSpottingProcessingRule(wpull.processor.rule.ProcessingRule):
    def __init__(self, *args, **kwargs):
        self.dupe_spotter = kwargs.pop('dupe_spotter', None)
        super().__init__(*args, **kwargs)

    def scrape_document(self, request, response, url_item):
        if self.dupe_spotter is not None:
            dupe_of = self.dupe_spotter.check(
                response.body.content(), response.request.url,
                HTMLReader.is_response(response))
            if dupe_of is not None:
                # Don't extract links from pages we've already seen, to avoid
                # loops that descend a directory endlessly.
                print("  DUPE {}\n      OF {}".format(response.request.url, dupe_of))
                sys.stdout.flush()
                return

        super().scrape_document(request, response, url_item)


arg_parser = argparse.ArgumentParser()
arg_parser.add_argument(
    '--dupes-db',
    metavar='DIR',
    default=':memory:',
    help='save dupes db into DIR instead of memory',
)
args = arg_parser.parse_args(wpull_plugin.plugin_args.split())

dupe_spotter = archivebot_wpull.DupeSpotter(args.dupes_db)

wpull_plugin.factory.class_map['URLTableImplementation'] = NoFsyncSQLTable
wpull_plugin.factory.class_map['ProcessingRule'] = functools.partial(
    DupSpottingProcessingRule, dupe_spotter=dupe_spotter
)
