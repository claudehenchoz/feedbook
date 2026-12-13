#!/usr/bin/env python3
"""Summarise the chapters of an EPUB built by feedbook, for checking extraction rules.

Usage: inspect_epub.py <book.epub> [--full] [--edge N]

Per chapter: title, word count, image count, the first and last N words (default 80),
and every link (text -> href). --full prints the whole chapter text instead of the edges.
Chapters that look wrong are marked with "!!". Standard library only.
"""
import sys
import zipfile
from html.parser import HTMLParser

SKIP_FILES = ("nav", "toc", "cover", "title")
BLOCK = {"p", "div", "h1", "h2", "h3", "h4", "h5", "h6", "li", "blockquote", "figure",
         "figcaption", "tr", "br", "hr", "pre", "section", "details", "summary"}
SHORT_WORDS = 120


class Chapter(HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.title = None
        self.text = []
        self.links = []
        self.images = 0
        self._in_title = False
        self._in_body = False
        self._link = None

    def handle_starttag(self, tag, attrs):
        a = dict(attrs)
        if tag == "title":
            self._in_title = True
        elif tag == "body":
            self._in_body = True
        elif tag == "img":
            self.images += 1
        elif tag == "a" and a.get("href"):
            self._link = [a["href"], []]
        if tag in BLOCK:
            self.text.append("\n")

    def handle_startendtag(self, tag, attrs):
        self.handle_starttag(tag, attrs)

    def handle_endtag(self, tag):
        if tag == "title":
            self._in_title = False
        elif tag == "a" and self._link:
            self.links.append((" ".join("".join(self._link[1]).split()), self._link[0]))
            self._link = None
        if tag in BLOCK:
            self.text.append("\n")

    def handle_data(self, data):
        if self._in_title:
            self.title = (self.title or "") + data
        elif self._in_body:
            self.text.append(data)
            if self._link:
                self._link[1].append(data)


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    full = "--full" in sys.argv
    edge = 80
    if "--edge" in sys.argv:
        edge = int(sys.argv[sys.argv.index("--edge") + 1])
        args = [a for a in args if a != str(edge)]
    if len(args) != 1:
        sys.exit(__doc__)

    flagged = 0
    with zipfile.ZipFile(args[0]) as z:
        names = [n for n in z.namelist()
                 if n.lower().endswith((".xhtml", ".html", ".htm"))
                 and not n.rsplit("/", 1)[-1].lower().startswith(SKIP_FILES)]
        if not names:
            sys.exit("no chapter files found in " + args[0])
        for i, name in enumerate(names, 1):
            ch = Chapter()
            ch.feed(z.read(name).decode("utf-8", "replace"))
            lines = [" ".join(l.split()) for l in "".join(ch.text).split("\n")]
            lines = [l for l in lines if l]
            words = " ".join(lines).split()
            notes = []
            if not words:
                notes.append("EMPTY chapter: extraction failed (bad selector, fetch error or paywall)")
            elif len(words) < SHORT_WORDS:
                notes.append(f"very short ({len(words)} words): truncated, teaser, or wrong container?")
            flagged += bool(notes)

            print("=" * 78)
            print(f"[{i}/{len(names)}] {name}")
            print(f"title : {(ch.title or '').strip()}")
            print(f"words : {len(words)}   images: {ch.images}   links: {len(ch.links)}")
            for n in notes:
                print(f"!! {n}")
            if full:
                print("\n".join(lines))
            elif len(words) <= 2 * edge:
                print("--- whole text ---")
                print("\n".join(lines))
            else:
                print(f"--- first {edge} words ---")
                print(" ".join(words[:edge]))
                print(f"--- last {edge} words ---")
                print(" ".join(words[-edge:]))
            if ch.links:
                print("--- links (in order) ---")
                for text, href in ch.links:
                    print(f"  {text[:60] or '(no text)'} -> {href}")
    print("=" * 78)
    print(f"{len(names)} chapters, {flagged} flagged")


if __name__ == "__main__":
    main()
