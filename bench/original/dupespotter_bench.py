"""Original Python dupespotter: md5(process_body(body, url)) for every page.

    python3 dupespotter_bench.py ORIGINAL_TREE INPUT_DIR
"""
import base64, hashlib, json, os, sys, time

sys.path.insert(0, os.path.join(sys.argv[1], 'pipeline'))
from archivebot.dupespotter.dupespotter import process_body

pages = []
for line in open(os.path.join(sys.argv[2], 'pages.jsonl')):
    d = json.loads(line)
    pages.append((base64.b64decode(d['body']), d['url']))
size = sum(len(b) for b, _ in pages)

h = hashlib.md5()
start = time.perf_counter()
for body, url in pages:
    h.update(hashlib.md5(process_body(body, url)).digest())
elapsed = time.perf_counter() - start
print(json.dumps({'result': h.hexdigest(), 'items': len(pages), 'bytes': size, 'seconds': elapsed}))
