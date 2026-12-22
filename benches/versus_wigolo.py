#!/usr/bin/env python3
"""Is this worth using next to wigolo, the keyless search server people have?

Twenty questions go to both, and what each would put in front of a model is
counted with the same estimator and checked for the answer. wigolo is asked
four ways -- search with pages read, and research, each at its defaults and
capped to rustai's budget -- and the bar is whichever of those answers most.

The questions, the answer patterns and the pass mark were committed before the
first run, so none of them could be chosen to suit the result.

A pattern found is not a question answered: no model is in the loop. wigolo
repeats the question in its reply, which can only help it here.

    python benches/versus_wigolo.py --self-test
    python benches/versus_wigolo.py --only rustai --limit 2
    python benches/versus_wigolo.py --wigolo path/to/wigolo --home /tmp/w --out run.json
"""

import argparse
import datetime
import json
import os
import pathlib
import platform
import queue
import re
import statistics
import subprocess
import threading
import time

import rustai

BUDGET = 2048
SOURCES = 5
FRAME = 60              # what the MCP server's own notice and delimiters cost
MAX_BEHIND = 1          # questions rustai may answer fewer of
MAX_SHARE = 0.5         # of the other's median tokens
TIMEOUT = 180

QUESTIONS = pathlib.Path(__file__).with_name("versus_questions.json")
ARMS = {
    "search": ("search", {"read": 3}),
    "search-capped": ("search", {"read": 3, "max_tokens_out": BUDGET}),
    "research": ("research", {}),
    "research-capped": ("research", {"max_tokens_out": BUDGET}),
}


def answered(text, must):
    return all(re.search(p, text, re.I) for p in must)


def median_tokens(rows):
    return statistics.median([r["tokens"] for r in rows if not r["error"]] or [0])


def score(rows):
    return sum(r["answered"] for r in rows)


def verdict(ours, arms):
    """Whether rustai clears the bar, and the sentence that says so."""
    name, bar = max(arms.items(), key=lambda a: (score(a[1]), -median_tokens(a[1])))
    passed = (score(ours) >= score(bar) - MAX_BEHIND
              and median_tokens(ours) <= median_tokens(bar) * MAX_SHARE)
    return passed, (f"{'PASS' if passed else 'FAIL'} against wigolo {name}: "
                    f"answered {score(ours)} vs {score(bar)}, "
                    f"median tokens {median_tokens(ours):.0f} vs {median_tokens(bar):.0f}")


def providers(case):
    if case["scope"] == "academic":
        return ["arxiv", "openalex", "crossref", "europepmc", "duckduckgo"]
    if case["scope"] == "community":
        return ["stackexchange", "hackernews", "github", "duckduckgo"]
    korean = re.search("[\uac00-\ud7a3]", case["q"])
    return ["duckduckgo", "wikipedia:ko" if korean else "wikipedia:en"]


class Wigolo:
    """Just enough of an MCP client to call a tool over stdio."""

    def __init__(self, command, home):
        # No inherited environment: an API key in it would change what is measured.
        env = {"PATH": os.environ["PATH"], "HOME": home, "WIGOLO_TOOLS": "research",
               "WIGOLO_DATA_DIR": os.path.join(home, ".wigolo")}
        self.log = open(os.path.join(home, "server.log"), "w")
        self.proc = subprocess.Popen([command, "mcp"], env=env, stdin=subprocess.PIPE,
                                     stdout=subprocess.PIPE, stderr=self.log,
                                     text=True, encoding="utf-8")
        self.lines = queue.Queue()
        threading.Thread(target=self._read, daemon=True).start()
        self.id = 0
        self.info = self.request("initialize", {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "bench", "version": "0"}})["serverInfo"]
        self._send({"method": "notifications/initialized"})

    def _read(self):
        for line in self.proc.stdout:
            self.lines.put(line)
        self.lines.put(None)

    def _send(self, message):
        self.proc.stdin.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
        self.proc.stdin.flush()

    def request(self, method, params=None):
        self.id += 1
        self._send({"id": self.id, "method": method, "params": params or {}})
        deadline = time.monotonic() + TIMEOUT
        while True:
            try:
                line = self.lines.get(timeout=max(0, deadline - time.monotonic()))
            except queue.Empty:
                raise RuntimeError(f"no reply to {method} in {TIMEOUT}s") from None
            if line is None:
                raise RuntimeError("wigolo exited; see server.log")
            reply = json.loads(line)
            if reply.get("id") != self.id or "method" in reply:
                continue
            if "error" in reply:
                raise RuntimeError(reply["error"].get("message", "error"))
            return reply["result"]

    def ask(self, arm, case):
        tool, options = ARMS[arm]
        args = {"query" if tool == "search" else "question": case["q"], **options}
        if tool == "search" and case["scope"] == "academic":
            args["category"] = "papers"         # rustai is told the scope too
        result = self.request("tools/call", {"name": tool, "arguments": args})
        text = "\n".join(c.get("text", "") for c in result["content"])
        if result.get("isError"):
            raise RuntimeError(text[:200])
        return text

    def close(self):
        self.proc.stdin.close()
        try:
            self.proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        self.log.close()


def ask_rustai(case):
    client = rustai.Client(providers=providers(case), max_tokens=BUDGET)
    return client.research(case["q"], max_sources=SOURCES).markdown


def measure(case, ask, extra=0):
    start = time.monotonic()
    text, error = "", None
    try:
        text = ask(case)
        if not text.strip():
            error = "nothing returned"
    except Exception as e:                      # noqa: BLE001 -- a failure is a result
        error = str(e) or type(e).__name__
    return {"id": case["id"], "tokens": rustai.count_tokens(text) + extra if text else 0,
            "answered": answered(text, case["must"]), "error": error,
            "seconds": round(time.monotonic() - start, 1), "text": text}


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("--only", choices=["rustai"])
    ap.add_argument("--limit", type=int)
    ap.add_argument("--questions", type=pathlib.Path, default=QUESTIONS)
    ap.add_argument("--wigolo", help="path to the wigolo executable")
    ap.add_argument("--home", help="an empty directory for wigolo to live in")
    ap.add_argument("--out", help="write every row, with the text returned, as JSON")
    args = ap.parse_args()
    if args.self_test:
        return self_test()
    if not args.only and not (args.wigolo and args.home):
        ap.error("--wigolo and --home are needed unless --only rustai")

    cases = json.loads(args.questions.read_text(encoding="utf-8"))[:args.limit]
    wigolo = None if args.only else Wigolo(args.wigolo, args.home)
    rows = {"rustai": [], **({} if args.only else {arm: [] for arm in ARMS})}
    for i, case in enumerate(cases):
        # Turn about, so neither side always meets a search engine second.
        order = list(rows) if i % 2 else list(rows)[::-1]
        for arm in order:
            row = (measure(case, ask_rustai, FRAME) if arm == "rustai"
                   else measure(case, lambda c, arm=arm: wigolo.ask(arm, c)))
            rows[arm].append(row)
            print(f"{case['id']:<16}{arm:<17}{row['tokens']:>7} tokens  "
                  f"{'yes' if row['answered'] else 'no ':<4}{row['seconds']:>6}s  "
                  f"{row['error'] or ''}", flush=True)

    print(f"\n{'':<17}{'answered':>9}{'median tokens':>15}{'median s':>10}{'errors':>8}")
    for arm, got in rows.items():
        print(f"{arm:<17}{score(got):>6}/{len(got)}{median_tokens(got):>15.0f}"
              f"{statistics.median(r['seconds'] for r in got):>10.1f}"
              f"{sum(bool(r['error']) for r in got):>8}")
    report = {"date": datetime.date.today().isoformat(), "machine": platform.platform(),
              "rustai": rustai.__version__, "rows": rows}
    if wigolo:
        report["wigolo"] = wigolo.info
        tools = wigolo.request("tools/list")["tools"]
        report["wigolo_tool_tokens"] = {
            t["name"]: rustai.count_tokens(json.dumps(t, ensure_ascii=False)) for t in tools}
        print(f"\nwigolo tool list: {sum(report['wigolo_tool_tokens'].values())} tokens")
        wigolo.close()
        report["passed"], report["verdict"] = verdict(
            rows["rustai"], {k: v for k, v in rows.items() if k != "rustai"})
        print(report["verdict"])
    if args.out:
        pathlib.Path(args.out).write_text(
            json.dumps(report, ensure_ascii=False, indent=1), encoding="utf-8")


def self_test():
    def row(tokens, ok, error=None):
        return {"id": "x", "tokens": tokens, "answered": ok, "seconds": 1, "error": error}

    assert answered("K1 saturates tf", ["k1", "tf"]) and not answered("k1", ["k1", "tf"])
    ours = [row(1000, True)] * 19 + [row(1000, False)]
    # One question behind, at exactly half the tokens: the edge of passing.
    assert verdict(ours, {"a": [row(2000, True)] * 20})[0]
    assert not verdict(ours, {"a": [row(1999, True)] * 20})[0]
    two_behind = [row(1, True)] * 18 + [row(1, False)] * 2
    assert not verdict(two_behind, {"a": [row(9, True)] * 20})[0]
    # The bar is whichever arm answers most, and the leaner one on a tie.
    assert not verdict(ours, {"a": [row(9000, True)] * 20, "b": [row(1500, True)] * 20})[0]
    assert verdict(ours, {"a": [row(9000, True)] * 20, "b": [row(100, False)] * 20})[0]
    # A failed call is a question not answered, and says nothing about size.
    failed = [row(0, False, "timed out")]
    assert median_tokens([row(10, True), row(30, True)] + failed) == 20
    # The specialist indexes are mostly English and answer nothing in Korean.
    for scope in ("web", "academic", "community"):
        assert "duckduckgo" in providers({"scope": scope, "q": "질문"}), scope
    print("self-test passed")


if __name__ == "__main__":
    main()
