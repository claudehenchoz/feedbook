#!/usr/bin/env python3
"""Describe a downloaded file: is it an RSS/Atom feed, and what do its newest items carry?

Usage: sample_feed.py <downloaded-file> <outdir> [n=3]

If the file is a feed: prints the feed title and, for the newest n items, URL, title,
and how many words of full content are embedded (RSS content:encoded / Atom <content>)
versus the summary. The embedded HTML of each item is written to <outdir>/item-<i>.feed.html.

If the file is HTML: prints the feeds it advertises (<link rel="alternate">), resolved
against --base <url> when given. Standard library only; the input is treated as data.
"""
import re
import sys
import xml.etree.ElementTree as ET
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import urljoin

CONTENT_NS = "{http://purl.org/rss/1.0/modules/content/}encoded"
ATOM = "{http://www.w3.org/2005/Atom}"
FEED_TYPES = ("application/rss+xml", "application/atom+xml", "application/feed+json")


def words(html):
    return len(re.sub(r"<[^>]+>", " ", html or "").split())


class Alternates(HTMLParser):
    def __init__(self):
        super().__init__()
        self.found = []

    def handle_starttag(self, tag, attrs):
        a = dict(attrs)
        if tag == "link" and (a.get("type") or "").lower() in FEED_TYPES and a.get("href"):
            self.found.append((a["href"], a.get("title") or "", a["type"]))


def main():
    argv = sys.argv[1:]
    base = ""
    if "--base" in argv:
        i = argv.index("--base")
        base = argv[i + 1]
        del argv[i:i + 2]
    if len(argv) < 2:
        sys.exit(__doc__)
    src, outdir = Path(argv[0]), Path(argv[1])
    n = int(argv[2]) if len(argv) > 2 else 3
    raw = src.read_bytes()

    try:
        root = ET.fromstring(raw)
    except ET.ParseError:
        root = None
    tag = root.tag.lower() if root is not None else ""

    if root is None or not tag.endswith(("rss", "feed", "rdf")):
        p = Alternates()
        p.feed(raw.decode("utf-8", "replace"))
        print("NOT A FEED (HTML or other). Advertised feeds:")
        for href, title, typ in p.found:
            print(f"  {urljoin(base, href)}   [{typ}] {title}")
        if not p.found:
            print("  none - probe /feed/ /rss /rss.xml /atom.xml /index.xml /feed.xml")
        return

    outdir.mkdir(parents=True, exist_ok=True)
    items = []
    if tag.endswith("feed"):  # Atom
        title = root.findtext(ATOM + "title") or ""
        for e in root.findall(ATOM + "entry"):
            link = next((l.get("href") for l in e.findall(ATOM + "link")
                         if l.get("rel", "alternate") == "alternate"), None)
            c = e.find(ATOM + "content")
            body = ""
            if c is not None:
                body = c.text or "" if c.get("type") != "xhtml" else ET.tostring(c, encoding="unicode")
            items.append((link, e.findtext(ATOM + "title"), body, e.findtext(ATOM + "summary") or ""))
    else:  # RSS / RDF
        title = next((el.text for el in root.iter() if el.tag.endswith("title")), "") or ""
        for it in (el for el in root.iter() if el.tag.endswith("item")):
            get = lambda name: next((c.text or "" for c in it if c.tag.endswith(name) and c.tag != CONTENT_NS), "")
            items.append((get("link"), get("title"), it.findtext(CONTENT_NS) or "", get("description")))

    print(f"FEED: {title.strip()}   ({len(items)} items, showing {min(n, len(items))})")
    full = 0
    for i, (link, ititle, body, summary) in enumerate(items[:n], 1):
        print(f"\n[{i}] {(ititle or '').strip()}\n    {link}")
        print(f"    embedded content: {words(body)} words   summary: {words(summary)} words")
        if body.strip():
            full += 1
            out = outdir / f"item-{i}.feed.html"
            out.write_text(body, encoding="utf-8")
            print(f"    -> {out}")
    print(f"\n{full}/{min(n, len(items))} sampled items embed content. "
          "Compare the word counts with the article pages before trusting feed_content.")


if __name__ == "__main__":
    main()
