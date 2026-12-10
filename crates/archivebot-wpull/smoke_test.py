"""Loads the built archivebot_wpull module and exercises its API.

    python3 smoke_test.py MODULE_DIR REDIS_URL

MODULE_DIR holds archivebot_wpull.abi3.so.  Run by CI; the module targets
Python's stable ABI from 3.6, so any later Python works too.
"""
import sys

sys.path.insert(0, sys.argv[1])
import archivebot_wpull as m  # noqa: E402

out = m.process_body(b'<html><!-- 1418000000 --><p>hi</p></html>', 'http://example.com/a/b/c/d')
assert isinstance(out, bytes), type(out)
assert out == b'<html><p>hi</p></html>', out

d = m.DupeSpotter()
assert d.check(b'<p>x</p> 1418000001', 'http://example.com/1', True) is None
assert d.check(b'<p>x</p> 1418000002', 'http://example.com/2', True) == 'http://example.com/1'

h = m.Hooks(sys.argv[2], 'smoketestjob', 'smoketestjob_log')
ok, msgs = h.accept_url('http://example.com/x', 1, 'http://example.com/x', 'http://example.com/', True)
assert ok is True, (ok, msgs)
name, msgs, concurrency = h.handle_result('http://example.com/x', 1, 'http://example.com/x',
                                          'http://example.com/', 200, None, 1234)
assert name == 'NORMAL', name
assert h.wait_time() >= 0
print('archivebot_wpull OK on Python', sys.version.split()[0])
