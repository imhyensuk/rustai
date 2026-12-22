#!/usr/bin/env python3
"""Does `slim` pick the paragraph that answers, better than the obvious thing?

`retrieval.py` checks for patterns any correct source would contain, some of
which are in the question. That is too lenient to rank by: it read 96% while
plain BM25 over `chunks()` was beating `slim` by fifty points. This one has a
single right paragraph per question and a baseline beside it.

Questions come from the saved pages themselves, read out of the HTML with the
standard library so the extractor under test does not choose its own targets:

  heading   page title + a section heading; the target is the paragraph below
            it. Favours anything that keeps a heading with its text.
  words     five of the rarest words in a paragraph, and nothing else. No
            heading, no title, so it cannot reward the first kind of tuning.

Each page is mixed with four others, and the score is how often the target
paragraph is in the output. Lexical by construction: neither kind says how
`slim` does on a question phrased in words the page never uses.

    python3 benches/fetch_corpus.py /tmp/rustai-pages
    python3 benches/ranking.py      /tmp/rustai-pages
    python3 benches/ranking.py      /tmp/rustai-pages words   # one kind only

`ceiling` is how often the paragraph survived extraction at all, which is the
most any ranking could score.
"""

import collections
import html
import html.parser
import json
import math
import pathlib
import random
import re
import statistics
import sys
import time

import rustai

PER_PAGE = 10
OTHERS = 4
BUDGETS = (1024, 2048)
HEADINGS = {"h2", "h3", "h4"}
SKIP = {"script", "style", "nav", "aside", "footer", "form", "sup"}


class Blocks(html.parser.HTMLParser):
    """Headings and paragraphs inside the page's own article, in order."""

    def __init__(self, scoped):
        super().__init__()
        self.scoped, self.inside, self.skipping = scoped, 0, 0
        self.tag, self.buffer, self.out = None, [], []

    def handle_starttag(self, tag, attrs):
        self.inside += tag in ("article", "main")
        self.skipping += tag in SKIP
        if tag in HEADINGS or tag == "p":
            self.flush()
            self.tag = tag

    def handle_endtag(self, tag):
        self.skipping -= tag in SKIP and self.skipping > 0
        if tag == self.tag:
            self.flush()
        self.inside -= tag in ("article", "main")

    def handle_data(self, data):
        if self.tag and not self.skipping and (self.inside or not self.scoped):
            self.buffer.append(data)

    def flush(self):
        text = " ".join("".join(self.buffer).split())
        if self.tag and text:
            self.out.append((self.tag, text))
        self.tag, self.buffer = None, []


def squash(text: str) -> str:
    """Letters and digits only, so Markdown syntax cannot hide a match."""
    return re.sub(r"[\W_]+", "", re.sub(r"\]\([^)]*\)", "]", text))


def fingerprint(paragraph: str) -> str:
    return squash(paragraph)[:40]


def questions(pages):
    blocks = []
    for raw in pages:
        parser = Blocks(bool(re.search(r"<(article|main)\b", raw, re.I)))
        parser.feed(raw)
        parser.flush()
        blocks.append(parser.out)
    seen = collections.Counter(
        w for page in blocks for _, t in page for w in set(re.findall(r"\w{4,}", t.lower()))
    )
    out = {"heading": [], "words": []}
    for page, (raw, items) in enumerate(zip(pages, blocks)):
        title = re.search(r"<title[^>]*>(.*?)</title", raw, re.S | re.I)
        title = html.unescape(" ".join(title.group(1).split())) if title else ""
        rng = random.Random(page)
        below = [(f"{title} {a[1]}", b[1]) for a, b in zip(items, items[1:])
                 if a[0] in HEADINGS and b[0] == "p" and len(b[1]) >= 80 and len(a[1]) <= 90]
        prose = []
        for tag, text in items:
            words = sorted(set(re.findall(r"\w{4,}", text.lower())), key=lambda w: (seen[w], w))
            if tag == "p" and len(text) >= 120 and len(words) >= 8:
                prose.append((" ".join(words[:5]), text))
        for kind, found in (("heading", below), ("words", prose)):
            rng.shuffle(found)
            out[kind] += [(page, q, fingerprint(t)) for q, t in found[:PER_PAGE]]
    return out


def bm25_over_chunks(articles):
    """The baseline: textbook BM25 on `chunks()`, taken greedily until full."""
    chunks = [c for a in articles for c in a.chunks(target_tokens=256, overlap_tokens=0)]
    terms = [collections.Counter(rustai.tokenize(c["text"])) for c in chunks]
    sizes = [sum(t.values()) for t in terms]
    mean = sum(sizes) / max(len(sizes), 1)
    df = collections.Counter(w for t in terms for w in t)

    def pick(query, budget):
        words = set(rustai.tokenize(query))
        def score(i):
            norm = 1.2 * (0.25 + 0.75 * sizes[i] / mean)
            return sum(
                math.log(1 + (len(chunks) - df[w] + 0.5) / (df[w] + 0.5))
                * terms[i][w] * 2.2 / (terms[i][w] + norm)
                for w in words if w in terms[i]
            )
        out, used = [], 0
        for i in sorted(range(len(chunks)), key=lambda i: -score(i)):
            if used + chunks[i]["tokens"] <= budget:
                out.append(chunks[i]["text"])
                used += chunks[i]["tokens"]
        return "\n".join(out)

    return pick


def main() -> None:
    directory = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else "/tmp/rustai-pages")
    paths = sorted(directory.glob("*.html"))
    if len(paths) <= OTHERS:
        sys.exit(f"Fetch the corpus first: python3 benches/fetch_corpus.py {directory}")
    pages = [p.read_text(encoding="utf-8", errors="replace") for p in paths]
    urls = json.loads((directory / "urls.json").read_text(encoding="utf-8"))
    articles = [rustai.extract(raw, url=urls.get(p.stem)) for p, raw in zip(paths, pages)]

    pools, baselines = {}, {}
    for page in range(len(pages)):
        others = [i for i in range(len(pages)) if i != page]
        chosen = sorted([page] + random.Random(page).sample(others, OTHERS))
        pools[page] = [articles[i] for i in chosen]
        baselines[page] = bm25_over_chunks(pools[page])

    print(f"{'questions':12}{'n':>5}{'budget':>8}{'slim':>8}{'bm25+chunks':>13}{'ceiling':>9}{'slim ms':>9}")
    wanted = sys.argv[2] if len(sys.argv) > 2 else ""
    kept = [squash(a.text) for a in articles]
    for kind, cases in questions(pages).items():
        if wanted not in kind:
            continue
        ceiling = statistics.mean(target in kept[page] for page, _, target in cases)
        for budget in BUDGETS:
            ours, theirs, took = [], [], []
            for page, query, target in cases:
                start = time.perf_counter()
                context = rustai.slim(query, pools[page], max_tokens=budget)
                took.append((time.perf_counter() - start) * 1000)
                ours.append(target in squash(context.markdown))
                theirs.append(target in squash(baselines[page](query, budget)))
            print(f"{kind:12}{len(cases):>5}{budget:>8}{statistics.mean(ours):>8.0%}"
                  f"{statistics.mean(theirs):>13.0%}{ceiling:>9.0%}{statistics.median(took):>9.1f}", flush=True)


if __name__ == "__main__":
    main()
