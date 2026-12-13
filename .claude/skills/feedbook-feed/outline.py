#!/usr/bin/env python3
"""Print the element outline of an HTML file, to find the article container and the junk in it.

Usage: outline.py <file.html> [--root <class-or-id>] [--depth N] [--min-words N]

One line per element: tag#id.classes  [words, links, images]  "first words…"
--root starts at the first element whose class list or id contains the given name
(e.g. --root entry-content). Elements under --min-words (default 0) are hidden, which
with a high value shows just the path down to the main text. scripts, styles, svg and
head are skipped. Standard library only.
"""
import sys
from html.parser import HTMLParser

VOID = {"area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta",
        "param", "source", "track", "wbr"}
SKIP = {"script", "style", "svg", "noscript", "head", "template"}
INLINE = {"a", "em", "strong", "b", "i", "u", "span", "br", "sup", "sub", "code", "small",
          "mark", "abbr", "time", "cite", "q", "s", "wbr"}


class Node:
    def __init__(self, tag, attrs, parent):
        self.tag, self.parent, self.kids, self.text = tag, parent, [], []
        self.id = attrs.get("id") or ""
        self.classes = (attrs.get("class") or "").split()

    def label(self):
        return self.tag + ("#" + self.id if self.id else "") + "".join("." + c for c in self.classes)

    def all_text(self):
        return " ".join(self.text + [k.all_text() for k in self.kids])

    def count(self, tag):
        return sum((k.tag == tag) + k.count(tag) for k in self.kids)


class Tree(HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.root = Node("document", {}, None)
        self.cur = self.root
        self.skip = 0

    def handle_starttag(self, tag, attrs):
        if self.skip or tag in SKIP:
            self.skip += tag not in VOID
            return
        node = Node(tag, dict(attrs), self.cur)
        self.cur.kids.append(node)
        if tag not in VOID:
            self.cur = node

    def handle_startendtag(self, tag, attrs):
        if not self.skip and tag not in SKIP:
            self.cur.kids.append(Node(tag, dict(attrs), self.cur))

    def handle_endtag(self, tag):
        if self.skip:
            self.skip -= 1
            return
        n = self.cur
        while n is not None and n.tag != tag:
            n = n.parent
        if n is not None and n.parent is not None:
            self.cur = n.parent

    def handle_data(self, data):
        if not self.skip and data.strip():
            self.cur.text.append(" ".join(data.split()))


def find(node, name):
    if name in node.classes or node.id == name:
        return node
    for k in node.kids:
        hit = find(k, name)
        if hit:
            return hit
    return None


def show(node, depth, max_depth, min_words, indent=0):
    if node.tag in INLINE:
        return
    text = node.all_text()
    nwords = len(text.split())
    imgs = node.count("img")
    if nwords < min_words:
        return
    preview = " ".join(text.split()[:10])
    print(f"{'  ' * indent}{node.label()}  [{nwords}w {node.count('a')}a {imgs}img]  \"{preview}\"")
    if depth < max_depth:
        for k in node.kids:
            show(k, depth + 1, max_depth, min_words, indent + 1)


def main():
    argv = sys.argv[1:]

    def opt(name, default):
        if name in argv:
            i = argv.index(name)
            v = argv[i + 1]
            del argv[i:i + 2]
            return v
        return default

    root_name = opt("--root", None)
    max_depth = int(opt("--depth", 6))
    min_words = int(opt("--min-words", 0))
    if len(argv) != 1:
        sys.exit(__doc__)
    t = Tree()
    with open(argv[0], encoding="utf-8", errors="replace") as f:
        t.feed(f.read())
    node = t.root
    if root_name:
        node = find(t.root, root_name)
        if node is None:
            sys.exit(f"no element with class or id '{root_name}'")
    show(node, 0, max_depth, min_words)


if __name__ == "__main__":
    main()
