"""Original Python ignore engine: matches every URL against every ignore set.

    python3 ignore_bench.py ORIGINAL_TREE INPUT_DIR
"""
import hashlib, json, os, sys, time

sys.path.insert(0, os.path.join(sys.argv[1], 'pipeline'))
from archivebot.wpull.ignoracle import Ignoracle, parameterize_record_info

patterns = json.load(open(os.path.join(sys.argv[2], 'patterns.json')))
rows = [l.rstrip('\n').split('\t') for l in open(os.path.join(sys.argv[2], 'urls.tsv'))]

oracle = Ignoracle()
oracle.set_patterns(patterns)
h = hashlib.md5()
ignored = 0
start = time.perf_counter()
for url, top in rows:
    params = parameterize_record_info({'url': url, 'top_url': top, 'level': 1})
    hit = oracle.ignores(url, **params)
    if hit:
        ignored += 1
        h.update(hit.encode())
    h.update(b'\n')
elapsed = time.perf_counter() - start
print(json.dumps({'result': '%d:%s' % (ignored, h.hexdigest()), 'items': len(rows), 'seconds': elapsed}))
