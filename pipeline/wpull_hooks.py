# ArchiveBot's wpull hooks.
#
# wpull loads this script with --python-script.  The logic lives in the
# archivebot_wpull extension module (crates/archivebot-wpull); this file only
# adapts wpull's callback API to it.

import logging
import sys

import archivebot_wpull

logger = logging.getLogger('archivebot.pipeline.wpull_hooks')

hooks = archivebot_wpull.Hooks.from_env()


def print_log(*lines):
    for line in lines:
        print(line)
        logger.info(line)
    sys.stdout.flush()


def record_args(record_info):
    return (record_info.get('level'), record_info.get('url'),
            record_info.get('top_url'))


def to_action(result):
    name, messages, concurrency = result
    for message in messages:
        if message.startswith('Ignore '):
            logger.info(message)
        else:
            print_log(message)
    if concurrency is not None:
        wpull_hook.factory.get('Engine').set_concurrent(concurrency)
    return getattr(wpull_hook.actions, name)


def accept_url(url_info, record_info, verdict, reasons):
    accept, messages = hooks.accept_url(url_info['url'],
                                        *record_args(record_info), verdict)
    for message in messages:
        logger.info(message)
    return accept


def queued_url(url_info):
    hooks.queued_url()


def dequeued_url(url_info, record_info):
    hooks.dequeued_url()


def handle_result(url_info, record_info, error_info=None, http_info=None):
    content_size = None
    statcode = 0

    if http_info:
        if http_info.get('body'):
            content_size = http_info['body']['content_size']
        if 'status_code' in http_info:
            statcode = http_info['status_code']        # HTTP
        elif 'response_code' in http_info:
            statcode = http_info['response_code']      # FTP

    error = error_info['error'] if error_info else None

    return to_action(hooks.handle_result(
        url_info['url'], *record_args(record_info), statcode, error,
        content_size))


def handle_response(url_info, record_info, http_info):
    return handle_result(url_info, record_info, http_info=http_info)


def handle_error(url_info, record_info, error_info):
    return handle_result(url_info, record_info, error_info=error_info)


def handle_pre_response(url_info, url_record, response_info):
    fields = [(str(k), str(v)) for k, v in response_info.get('fields', [])]
    return to_action(hooks.handle_pre_response(
        url_info['url'], response_info.get('version'), fields))


def wait_time(seconds):
    return hooks.wait_time()


def finish_statistics(start_time, end_time, num_urls, bytes_downloaded):
    print_log(hooks.finish_statistics(bytes_downloaded))


def exit_status(exit_code):
    return hooks.exit_status(exit_code)


assert 2 in wpull_hook.callbacks.AVAILABLE_VERSIONS

wpull_hook.callbacks.version = 2
wpull_hook.callbacks.accept_url = accept_url
wpull_hook.callbacks.queued_url = queued_url
wpull_hook.callbacks.dequeued_url = dequeued_url
wpull_hook.callbacks.handle_pre_response = handle_pre_response
wpull_hook.callbacks.handle_response = handle_response
wpull_hook.callbacks.handle_error = handle_error
wpull_hook.callbacks.finish_statistics = finish_statistics
wpull_hook.callbacks.exit_status = exit_status
wpull_hook.callbacks.wait_time = wait_time
