#!/usr/bin/env python3
"""Generates the benchmark inputs in OUT_DIR (deterministic: seeded).

    gen_inputs.py OUT_DIR PATTERN_DIR

Writes:
  patterns.json  every ignore pattern in PATTERN_DIR (db/ignore_patterns) that
                 Python's re accepts; the original prints an error for every
                 URL a bad pattern is tried on, which would swamp its timing
  urls.tsv     URL <TAB> top_url, for ignore-pattern matching
  pages.jsonl  {"url": ..., "body": base64}, HTML pages for dupespotter
  irc.txt      channel messages, mostly chatter, some bot commands
  idents.txt   job URLs to compute idents for
"""

import base64
import json
import os
import random
import sys

rng = random.Random(20261210)

DOMAINS = [
    'www.example.com', 'blog.example.org', 'forum.example.net',
    'wiki.example.edu', 'shop.example.co.uk', 'news.example.info',
    'example.tumblr.com', 'www.meetup.com', 'twitter.com',
    'www.youtube.com', 'www.reddit.com', 'gallery.example.de',
]

WORDS = ('archive team web crawl site page story news forum thread post '
         'user member gallery photo album calendar event wiki article help '
         'about contact search tag category feed print share login').split()


def word():
    return rng.choice(WORDS)


def path():
    kind = rng.randrange(14)
    n = rng.randrange(1, 9999)
    if kind == 0:
        return '/%d/%02d/%s-%s/?replytocom=%d' % (
            rng.randrange(2005, 2016), rng.randrange(1, 13), word(), word(), n)
    if kind == 1:
        return '/showthread.php?t=%d&page=%d&sid=%032x' % (
            n, rng.randrange(1, 50), rng.getrandbits(128))
    if kind == 2:
        return '/index.php?title=Special:RecentChangesLinked/%s&action=%s' % (
            word().title(), rng.choice(['edit', 'history', 'view', 'raw']))
    if kind == 3:
        return '/calendar/%d-%02d-%02d/' % (
            rng.randrange(1990, 2030), rng.randrange(1, 13), rng.randrange(1, 29))
    if kind == 4:
        return '/images/%s/%d.%s' % (word(), n, rng.choice(['jpg', 'png', 'gif']))
    if kind == 5:
        return '/' + '/'.join(word() for _ in range(rng.randrange(1, 8))) + '/'
    if kind == 6:
        return '/%s/%s/%s/%s/%s/' % ((word(),) * 5)
    if kind == 7:
        return '/tag/%s/page/%d/' % (word(), rng.randrange(1, 200))
    if kind == 8:
        return '/feed/?%s=%d' % (word(), n)
    if kind == 9:
        return '/member.php?u=%d&tab=%s' % (n, word())
    if kind == 10:
        return '/search?q=%s+%s&sort=%s&p=%d' % (word(), word(), word(), n)
    if kind == 11:
        return '/%s.php?%s' % (word(), '&'.join(
            '%s=%d' % (word(), rng.randrange(100)) for _ in range(rng.randrange(1, 6))))
    if kind == 12:
        return '/post/%d/%s-%s' % (n, word(), word())
    return '/%s%%25%s%%2525/%d.html' % (word(), word(), n)


def url(domain=None):
    scheme = rng.choice(['http', 'https'])
    return '%s://%s%s' % (scheme, domain or rng.choice(DOMAINS), path())


def gen_urls(out, count=20000):
    roots = ['http://%s/' % d for d in DOMAINS]
    with open(out, 'w') as f:
        for _ in range(count):
            top = rng.choice(roots)
            same_site = rng.random() < 0.8
            u = url(top.split('/')[2] if same_site else None)
            f.write('%s\t%s\n' % (u, top))


HTML_TEMPLATE = '''<!DOCTYPE html>
<html><head><title>{title}</title>
<meta name="generator" content="{generator}">
<link rel="canonical" href="{url}">
<script type="text/javascript">var sid = "{sid}"; var now = {ts};</script>
<!-- generated at {ts} in {ms} ms, cache key {sid} -->
</head><body class="page-{n}">
<div id="nav">{nav}</div>
<form action="{path}" method="post"><input type="hidden" name="form_token" value="{sid}">
<input type="hidden" name="form_build_id" value="form-{sid}"></form>
<div id="content">{content}</div>
<div id="sidebar">Currently Active Users: {users} ({members} members and {guests} guests)
<p>Page generated in {secs} seconds with {queries} queries</p>
<a href="{path}?share=facebook">Share</a> <a href="{escaped}">Print</a>
<a href="mailto:someone@example.com">&#109;&#97;&#105;&#108;</a></div>
<div id="footer">&copy; {year} {title} - Served by node{node} at {ts}</div>
</body></html>
'''


def gen_pages(out, count=300):
    from urllib.parse import quote, quote_plus
    with open(out, 'w') as f:
        for i in range(count):
            u = url()
            p = '/' + u.split('/', 3)[3]
            nav = ''.join('<a href="%s">%s</a>\n' % (url(u.split('/')[2]), word())
                          for _ in range(rng.randrange(20, 120)))
            content = ''.join('<p>%s</p>\n' % ' '.join(word() for _ in range(rng.randrange(20, 200)))
                              for _ in range(rng.randrange(10, 80)))
            body = HTML_TEMPLATE.format(
                title=' '.join(word().title() for _ in range(4)),
                generator=rng.choice(['WordPress 4.1', 'Drupal 7', 'vBulletin 4.2', 'MediaWiki 1.24']),
                url=u, path=p, escaped=quote_plus(p) + '&amp;print=1', sid='%032x' % rng.getrandbits(128),
                ts=rng.randrange(1400000000, 1430000000), ms=rng.randrange(1, 999), n=i,
                nav=nav, content=content, users=rng.randrange(1, 500),
                members=rng.randrange(1, 100), guests=rng.randrange(1, 400),
                secs='%.4f' % rng.random(), queries=rng.randrange(5, 90),
                year=rng.randrange(2000, 2016), node=rng.randrange(1, 20))
            body += '<!-- %s -->' % quote(u)
            f.write(json.dumps({'url': u, 'body': base64.b64encode(body.encode()).decode()}) + '\n')


COMMANDS = [
    lambda: '!a %s' % url(),
    lambda: '!archive %s --ignore-sets=blogs,forums --igsets=global' % url(),
    lambda: '!ao %s' % url(),
    lambda: '!a < %s' % url(),
    lambda: '!status',
    lambda: '!status %s' % ident(),
    lambda: '!status %s' % url(),
    lambda: '!ig %s %s' % (ident(), r'^https?://www\.example\.com/calendar/'),
    lambda: '!unig %s %s' % (ident(), r'\?replytocom='),
    lambda: '!igset %s blogs,forums' % ident(),
    lambda: '!d %s 250 375' % ident(),
    lambda: '!con %s 4' % ident(),
    lambda: '!abort %s' % ident(),
    lambda: '!pending',
    lambda: '!explain %s requested by a user' % ident(),
    lambda: '!whereis %s' % ident(),
]


def ident():
    return ''.join(rng.choice('0123456789abcdefghijklmnopqrstuvwxyz') for _ in range(25))


def gen_irc(out, count=50000):
    with open(out, 'w') as f:
        for _ in range(count):
            if rng.random() < 0.15:
                f.write(rng.choice(COMMANDS)() + '\n')
            else:
                f.write(' '.join(word() for _ in range(rng.randrange(1, 25))) + '\n')


def gen_idents(out, count=50000):
    with open(out, 'w') as f:
        for _ in range(count):
            u = url()
            if rng.random() < 0.3:
                u = u.replace('http', 'HTTP', 1)
            if rng.random() < 0.2:
                host = u.split('/')[2]
                u = u.replace(host, host.upper() + ':' + ('443' if u.lower().startswith('https') else '80'), 1)
            if rng.random() < 0.2:
                u += '#' + word()
            f.write(u + '\n')


def gen_patterns(out, pattern_dir):
    import glob
    import re
    patterns = []
    for f in sorted(glob.glob(os.path.join(pattern_dir, '*.json'))):
        for p in json.load(open(f))['patterns']:
            try:
                re.compile(p.replace('{primary_url}', '').replace('{primary_netloc}', ''))
            except re.error:
                print('skipping invalid pattern %s' % p, file=sys.stderr)
                continue
            patterns.append(p)
    with open(out, 'w') as f:
        json.dump(patterns, f)


def main():
    out = sys.argv[1]
    os.makedirs(out, exist_ok=True)
    gen_patterns(os.path.join(out, 'patterns.json'), sys.argv[2])
    gen_urls(os.path.join(out, 'urls.tsv'))
    gen_pages(os.path.join(out, 'pages.jsonl'))
    gen_irc(os.path.join(out, 'irc.txt'))
    gen_idents(os.path.join(out, 'idents.txt'))


if __name__ == '__main__':
    main()
